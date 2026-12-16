//! Huron TIFF layout interpretation.

use std::collections::HashMap;

use crate::core::types::*;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::TiffParseError;
use crate::properties::Properties;

use super::common::{
    add_tiff_resolution_properties, tiled_ifd_descriptor, ResolutionStyle, SingleSceneTiffLayout,
};
use super::ifd::{insert_stripped_associated, is_tiled, regular_pyramid, supported_compression};
use super::metadata::key_value_entries;
use super::{DatasetLayout, TiffLayoutInterpreter};

pub(crate) struct HuronInterpreter;

impl TiffLayoutInterpreter for HuronInterpreter {
    fn vendor_name(&self) -> &'static str {
        "huron"
    }

    fn detect(&self, container: &TiffContainer) -> bool {
        let Some(&first_ifd) = container.top_ifds().first() else {
            return false;
        };
        is_tiled(container, first_ifd)
            && container
                .get_string(first_ifd, tags::MAKE)
                .is_ok_and(|make| make.starts_with("Huron"))
    }

    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError> {
        let first_ifd = *container
            .top_ifds()
            .first()
            .ok_or_else(|| TiffParseError::Structure("Huron slide has no IFDs".into()))?;
        let description = container
            .get_string(first_ifd, tags::IMAGE_DESCRIPTION)
            .map_err(|_| TiffParseError::Structure("Huron ImageDescription is missing".into()))?;

        let mut tiled = Vec::new();
        let mut associated_images = HashMap::new();
        let mut associated_sources = HashMap::new();
        for (index, &ifd_id) in container.top_ifds().iter().enumerate() {
            if let Ok(depth) = container.get_u32(ifd_id, tags::IMAGE_DEPTH) {
                if depth != 1 {
                    return Err(TiffParseError::Structure(format!(
                        "Huron IFD {ifd_id} has unsupported ImageDepth={depth}"
                    )));
                }
            }
            // Every IFD must be decodable, whether or not it is exposed.
            let compression = supported_compression("Huron", container, ifd_id)?;
            if is_tiled(container, ifd_id) {
                tiled.push(tiled_ifd_descriptor(container, ifd_id, compression)?);
                continue;
            }

            let name = if index == 1 {
                Some("thumbnail")
            } else {
                match container.get_u32(ifd_id, tags::SUBFILE_TYPE).ok() {
                    Some(1) => Some("label"),
                    Some(9) => Some("macro"),
                    _ => None,
                }
            };
            if let Some(name) = name {
                insert_stripped_associated(
                    "Huron",
                    container,
                    ifd_id,
                    name,
                    &mut associated_images,
                    &mut associated_sources,
                )?;
            }
        }
        if tiled.is_empty() {
            return Err(TiffParseError::Structure(
                "Huron slide contains no tiled pyramid levels".into(),
            ));
        }

        let (levels, tile_sources) =
            regular_pyramid("Huron", &tiled, |ifd| ifd.jpeg_tables.clone())?;

        let mut properties = parse_properties(description);
        add_tiff_resolution_properties(
            container,
            first_ifd,
            &mut properties,
            ResolutionStyle::INCH_FULL_PRECISION,
        );
        SingleSceneTiffLayout {
            lowest_resolution_ifd: tiled.last().unwrap().ifd_id,
            property_ifd: first_ifd,
            identity_extra_strings: &[],
            axes: AxesShape::default(),
            levels,
            associated_images,
            properties,
            tile_sources,
            associated_sources,
            source_icc_ifds: tiled.iter().map(|ifd| ifd.ifd_id),
        }
        .finish(container)
    }
}

fn parse_properties(description: &str) -> Properties {
    let mut properties = Properties::new();
    properties.insert("openslide.vendor", "huron");
    for (key, value) in key_value_entries(description.lines()) {
        properties.insert(format!("huron.{key}"), value);
    }
    properties
}

#[cfg(test)]
#[path = "huron/tests.rs"]
mod tests;
