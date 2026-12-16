//! Aperio SVS layout interpreter.
//!
//! Classifies IFDs from an Aperio SVS TiffContainer into pyramid levels
//! (tiled IFDs) and associated images (stripped IFDs). Produces a
//! DatasetLayout with TileSource descriptors for each plane.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::core::types::*;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};
use crate::properties::Properties;

use super::common::{
    associated_channels, level_area, tiled_ifd_descriptor, SingleSceneTiffLayout,
    TiledIfdDescriptor,
};
use super::ifd::{
    compression_or_none, is_tiled, jpeg_tables, lenient_stripped_source, nonzero_dimensions,
    regular_pyramid, saturating_dimensions,
};
use super::metadata::{key_value_entries, label_or_macro};
use super::{DatasetLayout, TiffLayoutInterpreter, TileSource};

// ── AperioInterpreter ────────────────────────────────────────────

pub(crate) struct AperioInterpreter;

impl TiffLayoutInterpreter for AperioInterpreter {
    fn vendor_name(&self) -> &'static str {
        "aperio"
    }

    fn detect(&self, container: &TiffContainer) -> bool {
        let first_id = match container.top_ifds().first() {
            Some(&id) => id,
            None => return false,
        };

        // First top-level IFD must have TILE_WIDTH tag
        if !is_tiled(container, first_id) {
            return false;
        }

        // ImageDescription must start with "Aperio"
        match container.get_string(first_id, tags::IMAGE_DESCRIPTION) {
            Ok(desc) => desc.starts_with("Aperio"),
            Err(_) => false,
        }
    }

    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError> {
        let mut tiled_ifds: Vec<TiledIfdDescriptor> = Vec::new();
        // Top-level index and id of each stripped IFD.
        let mut stripped_ifds: Vec<(usize, IfdId)> = Vec::new();

        // Phase 1: Classify each top-level IFD as tiled (pyramid) or stripped (associated)
        for (idx, &ifd_id) in container.top_ifds().iter().enumerate() {
            if is_tiled(container, ifd_id) {
                let compression = compression_or_none(container, ifd_id);
                tiled_ifds.push(tiled_ifd_descriptor(container, ifd_id, compression)?);
            } else {
                stripped_ifds.push((idx, ifd_id));
            }
        }

        if tiled_ifds.is_empty() {
            return Err(TiffParseError::Structure(
                "No tiled pyramid levels found in Aperio SVS".into(),
            ));
        }

        // Phase 2: Sort tiled IFDs by area descending (largest = level 0)
        tiled_ifds.sort_by_key(|ifd| Reverse(level_area(ifd.width, ifd.height)));

        // Some Aperio slides store different JPEG tables per pyramid level; a
        // JPEG image without its own decodes with level 0's.
        let base_jpeg_tables = &tiled_ifds[0].jpeg_tables;
        let (levels, tile_sources) = regular_pyramid("Aperio", &tiled_ifds, |ifd| {
            (ifd.compression == Compression::Jpeg)
                .then(|| ifd.jpeg_tables.clone().or_else(|| base_jpeg_tables.clone()))
                .flatten()
        })?;

        // Phase 3: Classify stripped IFDs as associated images
        let mut associated_images: HashMap<String, AssociatedImage> = HashMap::new();
        let mut associated_sources: HashMap<String, TileSource> = HashMap::new();
        let main_ifd = tiled_ifds[0].ifd_id;
        let main_icc_name = aperio_ifd_property(container, main_ifd, "ICC Profile");
        let main_icc = container
            .get_bytes(main_ifd, tags::ICC_PROFILE)
            .ok()
            .map(<[u8]>::to_vec)
            .unwrap_or_default();

        for (ifd_index, ifd_id) in stripped_ifds {
            let Some(dimensions) = nonzero_dimensions(container, ifd_id) else {
                continue;
            };

            let name = if ifd_index == 1 {
                "thumbnail".to_string()
            } else {
                match container.get_u32(ifd_id, tags::SUBFILE_TYPE).ok() {
                    Some(1) => Some("label"),
                    Some(9) => Some("macro"),
                    _ => None,
                }
                .or_else(|| {
                    // Older slides often identify associated images only in
                    // ImageDescription; newer slides use TIFF SubfileType.
                    container
                        .get_string(ifd_id, tags::IMAGE_DESCRIPTION)
                        .ok()
                        .and_then(label_or_macro)
                })
                .map_or_else(|| format!("image_{ifd_index}"), str::to_owned)
            };

            let channels = associated_channels(container, ifd_id);
            let icc_profile = if name == "thumbnail"
                && main_icc_name.is_some()
                && main_icc_name == aperio_ifd_property(container, ifd_id, "ICC Profile")
            {
                main_icc.clone()
            } else {
                Vec::new()
            };
            let compression = compression_or_none(container, ifd_id);
            let tables = (compression == Compression::Jpeg)
                .then(|| jpeg_tables(container, ifd_id).or_else(|| base_jpeg_tables.clone()))
                .flatten();

            associated_images.insert(
                name.clone(),
                AssociatedImage {
                    dimensions: saturating_dimensions(dimensions),
                    sample_type: SampleType::Uint8,
                    channels,
                    icc_profile,
                },
            );
            associated_sources.insert(
                name,
                lenient_stripped_source(container, ifd_id, compression, tables),
            );
        }

        // Phase 4: Parse properties from ImageDescription
        let property_ifd = *container
            .top_ifds()
            .first()
            .ok_or_else(|| TiffParseError::Structure("No IFDs in Aperio container".into()))?;
        let properties = self.parse_properties(container, property_ifd);

        // Phase 5: Compute dataset ID
        SingleSceneTiffLayout {
            lowest_resolution_ifd: tiled_ifds.last().unwrap().ifd_id,
            property_ifd,
            identity_extra_strings: &[],
            axes: AxesShape::default(),
            levels,
            associated_images,
            properties,
            tile_sources,
            associated_sources,
            source_icc_ifds: tiled_ifds.iter().map(|ifd| ifd.ifd_id),
        }
        .finish(container)
    }
}

/// Trimmed `key = value` fields of an Aperio ImageDescription, which follow
/// its leading "Aperio Image Library ..." segment. Fields with an empty key
/// or value are skipped.
fn aperio_fields(description: &str) -> impl Iterator<Item = (&str, &str)> {
    key_value_entries(description.split('|').skip(1)).filter(|(_, value)| !value.is_empty())
}

fn aperio_ifd_property(container: &TiffContainer, ifd_id: IfdId, key: &str) -> Option<String> {
    let description = container.get_string(ifd_id, tags::IMAGE_DESCRIPTION).ok()?;
    aperio_fields(description)
        .find(|&(candidate, _)| candidate == key)
        .map(|(_, value)| value.to_owned())
}

impl AperioInterpreter {
    /// Parse the first IFD's pipe-delimited ImageDescription into properties.
    ///
    /// Format: `"Aperio Image Library ...|Key1 = Value1|Key2 = Value2|..."`
    ///
    /// Segments after the first are split on `=` and stored as `aperio.{key}`.
    /// Standard compatibility properties are mapped from the Aperio-specific keys.
    fn parse_properties(&self, container: &TiffContainer, first_ifd: IfdId) -> Properties {
        let mut properties = Properties::new();
        properties.insert("openslide.vendor", "aperio");

        // Parse pipe-delimited ImageDescription
        if let Ok(desc) = container.get_string(first_ifd, tags::IMAGE_DESCRIPTION) {
            // Store raw description as openslide.comment
            properties.insert("openslide.comment", desc.to_string());

            for (key, value) in aperio_fields(desc) {
                properties.insert(format!("aperio.{key}"), value);
            }
        }

        // Map standard compatibility properties from Aperio keys.
        if let Some(mag) = properties.get("aperio.AppMag").map(|s| s.to_string()) {
            properties.insert("openslide.objective-power", mag);
        }
        if let Some(mpp) = properties.get("aperio.MPP").map(|s| s.to_string()) {
            properties.insert("openslide.mpp-x", mpp.clone());
            properties.insert("openslide.mpp-y", mpp);
        }

        properties
    }
}

#[cfg(test)]
#[path = "aperio/tests/mod.rs"]
mod tests;
