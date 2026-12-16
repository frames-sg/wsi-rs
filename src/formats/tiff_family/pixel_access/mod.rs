//! Layer 3: pixel access through TiffPixelReader and decode helpers.
//!
//! TiffPixelReader implements SlideReader by dispatching tile reads to focused
//! helper modules based on the `TileSource` variant.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

use j2k_core::BackendRequest;
use j2k_jpeg::transcode::{
    extract_dct_windows, DctExtractOptions, JpegDctCodingMode, JpegDctImage, McuRect,
};
use j2k_jpeg::{
    ColorTransform as J2kColorTransform, DecodeOptions as J2kDecodeOptions,
    DecodeRequest as J2kJpegDecodeRequest, Decoder as J2kJpegDecoder, Downscale as J2kDownscale,
    JpegView as J2kJpegView, PixelFormat as J2kPixelFormat,
};
use j2k_tilecodec::{
    DeflateCodec, DeflatePool, LzwCodec, LzwPool, NoPool, PackBitsCodec, TileDecompress, ZstdCodec,
    ZstdPool,
};
use rayon::prelude::*;

use crate::core::cache::{CacheKey, CacheKeyKind, WeightedLru};
use crate::core::limits::{
    checked_product_to_usize, read_file_bounded, MAX_COMPRESSED_INPUT_BYTES,
    MAX_DECODED_IMAGE_BYTES,
};
use crate::core::registry::{
    composite_region_from_source, crop_rgb_interleaved_u8_buffer, read_display_tile_from_source,
    SlideReader, DEFAULT_MAX_REGION_PIXELS,
};
use crate::core::types::*;
use crate::decode::jp2k::{decode_batch_jp2k, Jp2kDecodeJob};
use crate::decode::jpeg::dct_reemit::encode_baseline_dct_image;
use crate::decode::jpeg::{
    decode_batch_jpeg, decode_jpeg_rgb_downscaled_with_size_override,
    decode_jpeg_rgb_with_size_override, JpegDecodeJob,
};
use crate::error::WsiError;
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::IfdId;
use crate::formats::tiff_family::layout::{DatasetLayout, TileSource, TileSourceKey};

mod associated;
mod caches;
mod decode_batch;
mod dispatch;
mod image_ops;
mod jpeg_frame;
mod jpegxr;
mod managed;
mod ndpi_batch;
mod ndpi_core;
mod ndpi_retile;
mod ndpi_tiles;
mod reader;
mod stripped_level;
mod subtiles;
mod synthetic;
mod tiled_ifd;

mod locations;
mod lossless_raw;

use caches::*;
use decode_batch::*;
use image_ops::*;
use jpeg_frame::*;
use ndpi_retile::*;
pub(crate) use reader::TiffPixelReader;

impl TiffPixelReader {
    fn ndpi_whole_level_geometry(
        &self,
        scene: SceneId,
        series: SeriesId,
        level: LevelIdx,
        col: i64,
        row: i64,
        invalid_layout_reason: &'static str,
    ) -> Result<(u64, u64, u32, u32), WsiError> {
        let (_, _, level_ref) = self.layout.dataset.level(scene, series, level)?;
        let TileLayout::WholeLevel {
            virtual_tile_width,
            virtual_tile_height,
            ..
        } = level_ref.tile_layout
        else {
            return Err(WsiError::TileRead {
                col,
                row,
                level: level.get(),
                reason: invalid_layout_reason.into(),
            });
        };
        Ok((
            level_ref.dimensions.0,
            level_ref.dimensions.1,
            virtual_tile_width,
            virtual_tile_height,
        ))
    }
}

#[cfg(test)]
mod tests;
