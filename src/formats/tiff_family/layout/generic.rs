//! Fallback interpreter for TIFFs that no vendor interpreter claims. It must be
//! registered last.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::core::limits::MAX_DECODED_IMAGE_BYTES;
use crate::core::types::*;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};
use crate::formats::tiff_family::raw_sample_layout;
use crate::properties::Properties;

use super::common::{
    add_tiff_resolution_properties, level_area, regular_tiff_level, ResolutionStyle,
    SingleSceneTiffLayout, TiledIfdDescriptor,
};
use super::ifd::{
    compression_or_none, is_tiled, jpeg_tables, lenient_stripped_source, nonzero_dimensions,
    regular_pyramid, saturating_dimensions, strip_tables, tiled_ifd_descriptor,
};
use super::{DatasetLayout, TiffLayoutInterpreter, TileSource, TileSourceKey};

pub(crate) struct GenericTiffInterpreter;

mod layout;
mod support;

use support::supported_stripped_level;

#[cfg(test)]
#[path = "generic/tests.rs"]
mod tests;
