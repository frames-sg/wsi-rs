//! Maps Ventana BIF IFDs to levels placed by the stitched tile layout in
//! their `EncodeInfo` XML.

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
    associated_source, compression_or_none, jpeg_tables, nonzero_dimensions, saturating_dimensions,
};
use super::{DatasetLayout, TiffLayoutInterpreter, TileSource, TileSourceKey};

pub(crate) struct VentanaInterpreter;

mod geometry;
mod layout;
mod metadata;
mod stitching;

use geometry::{ventana_level0_dimensions, ventana_tilemap_layout, VentanaStoredLevel};
use metadata::{find_encode_info_xml, find_xmp_string, has_iscan_xmp, parse_iscan_properties};
use stitching::{parse_level0_xml, BifInfo};

#[cfg(test)]
#[path = "ventana/tests.rs"]
mod tests;
