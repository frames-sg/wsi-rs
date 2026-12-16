//! Generic TIFF layout interpreter.
//!
//! Fallback interpreter for tiled TIFFs, and for strip-only TIFFs whose
//! largest image is 8-bit grayscale or RGB, that are not claimed by a
//! vendor-specific interpreter. Registered last in the interpreter chain so it
//! only fires when all specific vendors decline.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::core::limits::MAX_DECODED_IMAGE_BYTES;
use crate::core::types::*;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};
use crate::properties::Properties;

// `generic/tests.rs` checks the compression tag mapping through this module.
#[cfg(test)]
use super::common::compression_from_tag;
use super::common::{
    add_tiff_resolution_properties, level_area, regular_tiff_level, tiled_ifd_descriptor,
    ResolutionStyle, SingleSceneTiffLayout, TiledIfdDescriptor,
};
use super::ifd::{
    compression_or_none, is_tiled, jpeg_tables, lenient_stripped_source, nonzero_dimensions,
    regular_pyramid, saturating_dimensions, strip_tables,
};
use super::{DatasetLayout, TiffLayoutInterpreter, TileSource, TileSourceKey};

// ── Interpreter ──────────────────────────────────────────────────────

pub(crate) struct GenericTiffInterpreter;

mod layout;
mod support;

use support::{is_supported_stripped_ifd, primary_stripped_ifd, rows_per_strip};

#[cfg(test)]
#[path = "generic/tests.rs"]
mod tests;
