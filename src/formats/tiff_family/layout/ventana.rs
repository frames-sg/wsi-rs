//! Ventana BIF layout interpreter.
//!
//! Detects Ventana BIF files by checking for `<iScan` in the XMP tag (700)
//! of any top-level IFD. Builds an irregular tile grid from the embedded
//! XML tile layout metadata (`SlideStitchInfo` / `ImageInfo` / `TileJointInfo`).

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::core::types::*;
use crate::decode::xml;
use crate::formats::geometry::irregular_extra_tiles;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};
use crate::properties::Properties;

use super::common::{level_area, SingleSceneTiffLayout};
use super::ifd::{
    compression_or_none, jpeg_tables, lenient_stripped_source, nonzero_dimensions,
    saturating_dimensions, tiled_source,
};
use super::{DatasetLayout, TiffLayoutInterpreter, TileSource, TileSourceKey};

// ── VentanaInterpreter ──────────────────────────────────────────────

pub(crate) struct VentanaInterpreter;

mod geometry;
mod layout;
mod metadata;
mod stitching;

use geometry::{
    ventana_exact_tile_dimensions, ventana_level0_dimensions, ventana_public_level_dimensions,
    ventana_tilemap_layout, VentanaStoredLevel,
};
use metadata::{find_encode_info_xml, find_xmp_string, has_iscan_xmp, parse_iscan_properties};
use stitching::{parse_level0_xml, BifInfo};

#[cfg(test)]
#[path = "ventana/tests.rs"]
mod tests;
