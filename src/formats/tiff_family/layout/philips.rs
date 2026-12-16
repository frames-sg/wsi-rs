//! Philips TIFF layout interpreter.
//!
//! Classifies IFDs from a Philips TiffContainer into pyramid levels
//! and associated images (label, macro). Produces a DatasetLayout
//! with TileSource descriptors for each plane.
//!
//! Philips TIFF files pad ImageWidth/ImageLength to tile boundaries.
//! The compatibility model exposes the public pyramid as an exact power-of-two downsample
//! chain from the base level, even when deeper TIFF IFD dimensions drift from
//! that logical pyramid. The XML metadata is still used for properties such as
//! MPP, but not for public level dimensions.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::core::types::*;
use crate::decode::xml;
use crate::error::WsiError;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};
use crate::properties::Properties;

use super::common::{level_area, regular_tiff_level, SingleSceneTiffLayout, TiledIfdDescriptor};
use super::ifd::{
    compression_or_none, is_tiled, jpeg_tables, lenient_stripped_source, nonzero_dimensions,
    saturating_dimensions,
};
use super::metadata::{base64_text, label_or_macro};
use super::{DatasetLayout, TiffLayoutInterpreter, TileSource, TileSourceKey};

// ── PhilipsInterpreter ──────────────────────────────────────────────

pub(crate) struct PhilipsInterpreter;

impl TiffLayoutInterpreter for PhilipsInterpreter {
    fn vendor_name(&self) -> &'static str {
        "philips"
    }

    fn detect(&self, container: &TiffContainer) -> bool {
        let first_ifd = match container.top_ifds().first() {
            Some(&id) => id,
            None => return false,
        };

        // Check Software tag starts with "Philips"
        let software_ok = container
            .get_string(first_ifd, tags::SOFTWARE)
            .map(|s| s.starts_with("Philips"))
            .unwrap_or(false);

        if !software_ok {
            return false;
        }

        // Check ImageDescription contains Philips XML markers
        let desc_ok = container
            .get_string(first_ifd, tags::IMAGE_DESCRIPTION)
            .map(|s| s.contains("<DataObject") && s.contains("DPUfsImport"))
            .unwrap_or(false);

        desc_ok
    }

    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError> {
        let mut tiled_ifds: Vec<TiledIfdDescriptor> = Vec::new();
        let mut associated_images: HashMap<String, AssociatedImage> = HashMap::new();
        let mut associated_sources: HashMap<String, TileSource> = HashMap::new();

        // Phase 1: Classify each top-level IFD as tiled (pyramid) or stripped (associated).
        for &ifd_id in container.top_ifds() {
            let Some((width, height)) = nonzero_dimensions(container, ifd_id) else {
                continue;
            };

            if is_tiled(container, ifd_id) {
                tiled_ifds.push(TiledIfdDescriptor {
                    ifd_id,
                    width,
                    height,
                    tile_width: container.get_u32(ifd_id, tags::TILE_WIDTH).unwrap_or(256),
                    tile_height: container.get_u32(ifd_id, tags::TILE_LENGTH).unwrap_or(256),
                    compression: compression_or_none(container, ifd_id),
                    jpeg_tables: jpeg_tables(container, ifd_id),
                });
            } else if let Some(name) = classify_associated(container, ifd_id) {
                // Stripped IFD whose ImageDescription names an associated image.
                let compression = compression_or_none(container, ifd_id);
                let tables = (compression == Compression::Jpeg)
                    .then(|| jpeg_tables(container, ifd_id))
                    .flatten();
                associated_images.insert(
                    name.to_owned(),
                    AssociatedImage::new(
                        saturating_dimensions((width, height)),
                        SampleType::Uint8,
                        3,
                    ),
                );
                associated_sources.insert(
                    name.to_owned(),
                    lenient_stripped_source(container, ifd_id, compression, tables),
                );
            }
        }

        if tiled_ifds.is_empty() {
            return Err(TiffParseError::Structure(
                "No tiled pyramid levels found in Philips TIFF".into(),
            ));
        }

        // Sort tiled IFDs by area descending (largest = level 0).
        tiled_ifds.sort_by_key(|ifd| Reverse(level_area(ifd.width, ifd.height)));

        // Phase 2: Build the public power-of-two pyramid.
        let base_dims = (tiled_ifds[0].width, tiled_ifds[0].height);
        let mut levels = Vec::new();
        let mut tile_sources = HashMap::new();

        for (level_idx, info) in tiled_ifds.iter().enumerate() {
            let level_idx = level_idx as u32;
            let downsample = 1u64.checked_shl(level_idx).ok_or_else(|| {
                TiffParseError::Structure(format!(
                    "Philips: level {level_idx} downsample overflows"
                ))
            })?;
            let corrected_dims = philips_public_level_dimensions(base_dims, level_idx);

            // Tiles across/down computed from the *padded* TIFF dimensions
            // (the real tile grid extent).
            let padded_level = regular_tiff_level(
                "Philips",
                info.width,
                info.height,
                info.tile_width,
                info.tile_height,
                downsample as f64,
            )?;
            levels.push(Level {
                dimensions: corrected_dims,
                ..padded_level
            });

            let key = TileSourceKey::plane0(level_idx);
            tile_sources.insert(
                key,
                TileSource::TiledIfd {
                    ifd_id: info.ifd_id,
                    jpeg_tables: info.jpeg_tables.clone(),
                    compression: info.compression,
                },
            );
        }

        // Phase 3: Parse properties from XML.
        let property_ifd = *container
            .top_ifds()
            .first()
            .ok_or_else(|| TiffParseError::Structure("No IFDs in Philips TIFF container".into()))?;
        let properties = parse_properties(container, property_ifd);

        // Phase 4: Compute dataset ID.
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

fn philips_public_level_dimensions(base_dims: (u64, u64), level_idx: u32) -> (u64, u64) {
    let factor = 1u64 << level_idx;
    ((base_dims.0 / factor).max(1), (base_dims.1 / factor).max(1))
}

// ── Internal types ──────────────────────────────────────────────────

// ── Helpers ─────────────────────────────────────────────────────────

/// Classify a stripped IFD as "label", "macro", or None.
/// Checks ImageDescription for case-insensitive match.
fn classify_associated(container: &TiffContainer, ifd_id: IfdId) -> Option<&'static str> {
    label_or_macro(
        container
            .get_string(ifd_id, tags::IMAGE_DESCRIPTION)
            .unwrap_or(""),
    )
}

/// DICOM_PIXEL_SPACING of the base level, in millimeters: the first
/// PixelDataRepresentation's, or without that sequence the smallest spacing
/// anywhere in the XML.
fn base_pixel_spacing(root: &xml::XmlNode) -> Option<f64> {
    if let Some(spacings) = extract_representation_spacings(root) {
        return spacings.first().copied();
    }
    let mut spacings = Vec::new();
    collect_pixel_spacings(root, &mut spacings);
    spacings.into_iter().min_by(f64::total_cmp)
}

/// The first readable DICOM_PIXEL_SPACING of each PixelDataRepresentation in
/// the representation sequence, in sequence order.
fn extract_representation_spacings(node: &xml::XmlNode) -> Option<Vec<f64>> {
    let sequence = find_representation_sequence(node)?;
    let spacings = sequence
        .children
        .iter()
        .filter(|child| {
            child.tag == "DataObject" && child.attr("ObjectType") == Some("PixelDataRepresentation")
        })
        .filter_map(|representation| {
            representation
                .children
                .iter()
                .filter(|attribute| {
                    attribute.tag == "Attribute"
                        && attribute.attr("Name") == Some("DICOM_PIXEL_SPACING")
                })
                .find_map(|attribute| parse_spacing(attribute.text.as_deref()?))
        })
        .collect::<Vec<_>>();

    (!spacings.is_empty()).then_some(spacings)
}

/// Every `Attribute` element of the tree that has a `Name`, with that name,
/// in document order.
fn named_attributes(root: &xml::XmlNode) -> impl Iterator<Item = (&str, &xml::XmlNode)> {
    let mut pending = vec![root];
    std::iter::from_fn(move || {
        let node = pending.pop()?;
        pending.extend(node.children.iter().rev());
        Some(node)
    })
    .filter(|node| node.tag == "Attribute")
    .filter_map(|node| Some((node.attr("Name")?, node)))
}

/// Text of every DICOM_PIXEL_SPACING attribute of the tree, in document order.
fn pixel_spacing_texts(root: &xml::XmlNode) -> impl Iterator<Item = &str> {
    named_attributes(root)
        .filter(|&(name, _)| name == "DICOM_PIXEL_SPACING")
        .filter_map(|(_, attribute)| attribute.text.as_deref())
}

fn find_representation_sequence(node: &xml::XmlNode) -> Option<&xml::XmlNode> {
    named_attributes(node)
        .find(|&(name, _)| name == "PIIM_PIXEL_DATA_REPRESENTATION_SEQUENCE")
        .map(|(_, sequence)| sequence)
}

/// Collect every readable DICOM_PIXEL_SPACING value of the tree.
fn collect_pixel_spacings(node: &xml::XmlNode, out: &mut Vec<f64>) {
    out.extend(pixel_spacing_texts(node).filter_map(parse_spacing));
}

/// Parse a pixel spacing string and return the row/column spacing pair.
///
/// DICOM stores Pixel Spacing as row spacing first, then column spacing.
/// Compatibility metadata maps these to mpp-y and mpp-x respectively.
fn parse_spacing_pair(text: &str) -> Option<(f64, f64)> {
    let mut values = text
        .split_whitespace()
        .map(|value| value.trim_matches(|ch| matches!(ch, '"' | '\'' | ',')))
        .filter(|value| !value.is_empty())
        .filter_map(|value| value.parse::<f64>().ok())
        .filter(|value| *value > 0.0 && value.is_finite());

    let row_spacing = values.next()?;
    let column_spacing = values.next().unwrap_or(row_spacing);
    Some((row_spacing, column_spacing))
}

/// Parse a pixel spacing string like "0.000243 0.000243" and return the first value.
fn parse_spacing(text: &str) -> Option<f64> {
    parse_spacing_pair(text).map(|(row_spacing, _)| row_spacing)
}

fn resolve_mpp_pair(raw_spacing: Option<&str>, base_spacing: Option<f64>) -> Option<(f64, f64)> {
    if let Some(raw_spacing) = raw_spacing {
        if let Some((row_spacing, column_spacing)) = parse_spacing_pair(raw_spacing) {
            return Some((column_spacing * 1000.0, row_spacing * 1000.0));
        }
    }

    base_spacing.map(|spacing| {
        let mpp = spacing * 1000.0;
        (mpp, mpp)
    })
}

fn find_first_pixel_spacing(node: &xml::XmlNode) -> Option<&str> {
    pixel_spacing_texts(node).find(|text| !text.trim().is_empty())
}

fn parse_philips_xml(description: &str) -> Result<xml::XmlNode, WsiError> {
    // Philips metadata may encode the quotes surrounding decimal strings as
    // predefined XML entities. The shared XML tree intentionally leaves text
    // references opaque, so normalize only this known vendor representation.
    if description.contains("&quot;") {
        xml::parse_xml(&description.replace("&quot;", "\""))
    } else {
        xml::parse_xml(description)
    }
}

/// Parse properties from the first IFD's XML metadata and Software tag.
fn parse_properties(container: &TiffContainer, first_ifd: IfdId) -> Properties {
    let mut properties = Properties::new();
    properties.insert("openslide.vendor", "philips");

    // ImageDescription -> openslide.comment
    if let Ok(desc) = container.get_string(first_ifd, tags::IMAGE_DESCRIPTION) {
        properties.insert("openslide.comment", desc.to_string());

        // Walk XML for Name/Value property pairs.
        if let Ok(root) = parse_philips_xml(desc) {
            let raw_mpp_spacing = find_first_pixel_spacing(&root);
            collect_xml_properties(&root, &mut properties);
            // MPP from DICOM_PIXEL_SPACING (multiply mm by 1000 -> micrometers).
            if let Some((mpp_x, mpp_y)) =
                resolve_mpp_pair(raw_mpp_spacing, base_pixel_spacing(&root))
            {
                properties.insert("openslide.mpp-x", mpp_x.to_string());
                properties.insert("openslide.mpp-y", mpp_y.to_string());
            }
        }
    }

    // Software tag.
    if let Ok(sw) = container.get_string(first_ifd, tags::SOFTWARE) {
        properties.insert("philips.Software", sw.to_string());
    }

    if let Some(value) = properties
        .get("philips.PIM_DP_UFS_BARCODE")
        .and_then(base64_text)
    {
        let value = value.trim_end_matches('\0');
        if !value.is_empty() {
            properties.insert("openslide.barcode", value);
        }
    }

    properties
}

/// Walk DataObject tree extracting Attribute Name/text pairs as `philips.{Name}`.
fn collect_xml_properties(node: &xml::XmlNode, props: &mut Properties) {
    for (name, attribute) in named_attributes(node) {
        let text = attribute.text.as_deref().map_or("", str::trim);
        if !text.is_empty() {
            props.insert(format!("philips.{name}"), text);
        }
    }
}

#[cfg(test)]
#[path = "philips/tests.rs"]
mod tests;
