//! Lossless JPEG cropping in the coefficient domain, as `jpegtran -crop` does.
//!
//! Quantized coefficients and quant tables never change. Pixels of unsubsampled
//! components match the source exactly. Subsampled chroma can differ along the
//! crop's edges because fancy upsampling reads neighbouring blocks.
//!
//! j2k-jpeg crops one stored JPEG. JPEGs stacked into one image are assembled
//! here from its windowed coefficient extraction. When a single-JPEG crop is not
//! available, the whole JPEG is returned with the tile located in it, as for
//! JPEG 2000 and JPEG XR raw tiles cut from a larger image.

mod blocks;
mod source;
mod stack;

pub(crate) use blocks::{
    assemble_baseline_dct_image, compare_dct_coding_profile, dct_mcu_dimensions, DctProfileMismatch,
};

use j2k_jpeg::transcode::{lossless_crop, LosslessCropError, LosslessCropOptions};
use j2k_jpeg::{JpegEncodeError, JpegError, SofKind};

use super::dct_reemit::{encode_baseline_dct_image_with_markers, DctFrameMarkers};
use super::frame::JpegFrameInfo;
use crate::core::limits::ensure_within;
use crate::core::types::{
    Compression, EncodedTilePhotometricInterpretation, PixelRect, RawCompressedTile,
};
use crate::error::WsiError;
use source::SourceFrame;
use stack::{CropWindow, SourceStack, TouchedPart, WindowBlocks};

const COEFFICIENT_RESOURCE: &str = "lossless JPEG crop DCT coefficients";
const OUTPUT_RESOURCE: &str = "lossless JPEG crop output";
/// JPEG's limit on the 8x8 blocks of one MCU (T.81 B.2.3).
const MAX_BLOCKS_PER_MCU: u32 = 10;

#[derive(Debug, Clone)]
pub(crate) struct LosslessJpeg {
    /// Standalone JPEG: a baseline crop, or the source unchanged, which may
    /// be progressive.
    pub(crate) data: Vec<u8>,
    /// Dimensions encoded in its SOF.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The requested (x, y, width, height) within `data`, offset from its origin when
    /// a crop starts at an earlier MCU boundary or the whole source is returned.
    pub(crate) tile_region: (u32, u32, u32, u32),
    pub(crate) info: JpegFrameInfo,
}

impl LosslessJpeg {
    /// `tile_region`, which must cover a `tile` of (width, height).
    pub(crate) fn checked_tile_region(&self, tile: (u32, u32)) -> Result<PixelRect, WsiError> {
        let (x, y, width, height) = self.tile_region;
        if (width, height) != tile {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "JPEG crop covers {width}x{height}, not the {}x{} tile; the stored JPEG is smaller than its container declares",
                    tile.0, tile.1
                ),
            });
        }
        Ok(PixelRect::new(x, y, width, height))
    }

    /// The result must cover a `tile` of (width, height). Color signalling is read
    /// back as whole-image passthrough reads it, so a crop and its source report the
    /// same photometric interpretation.
    pub(crate) fn into_raw_tile(self, tile: (u32, u32)) -> Result<RawCompressedTile, WsiError> {
        let tile_region = self.checked_tile_region(tile)?;
        let raw = super::standalone_raw_jpeg_tile(self.data)?;
        Ok(RawCompressedTile::builder(Compression::Jpeg)
            .dimensions(self.width, self.height)
            .bits_allocated(raw.bits_allocated())
            .samples_per_pixel(raw.samples_per_pixel())
            .photometric_interpretation(raw.photometric_interpretation())
            .tile_region_unless_whole(tile_region)
            .data(raw.into_data())
            .build()?)
    }
}

/// Worst-case entropy-coded bytes of one 8x8 block under the standard Huffman
/// tables a crop writes. An 11-bit DC difference with a code of up to 11 bits and
/// 63 10-bit AC coefficients with codes of up to 16 bits make 1660 bits, doubled
/// for 0xFF byte stuffing.
const MAX_CROP_BLOCK_BYTES: u64 = 416;
/// Quantization and Huffman tables, frame and scan headers of a crop.
const CROP_HEADER_BYTES: u64 = 1024;
/// Reserved coefficient bytes per source block. j2k-jpeg extracts one
/// quantized `i16` plane (128 bytes a block) and, for progressive and
/// multi-scan sources, accumulates a whole-image `i32` plane (256 more);
/// the rest covers its restart index and result metadata.
const MAX_EXTRACTED_BLOCK_BYTES: u64 = 2 * 64 * 2 + 64 * 4;
const WINDOW_BLOCK_BYTES: u64 = 64 * 2;

/// Upper bound on the 8x8 blocks covering `width` x `height` pixels for any
/// accepted sampling: at most three blocks per 64 pixels, with up to one
/// 32-pixel MCU of origin snap and one of edge padding on each axis.
fn max_blocks(width: u32, height: u32) -> u64 {
    let side = |pixels: u32| (u64::from(pixels) + 62).div_ceil(8);
    side(width).saturating_mul(side(height)).saturating_mul(3)
}

/// Worst-case crop size. `source_len` bounds the JFIF and Adobe segments copied
/// from the source.
pub(crate) fn lossless_crop_output_bound(source_len: u64, width: u32, height: u32) -> u64 {
    source_len
        .saturating_add(CROP_HEADER_BYTES)
        .saturating_add(max_blocks(width, height).saturating_mul(MAX_CROP_BLOCK_BYTES))
}

/// Upper bound on the coefficient working set for a source of at most `source`
/// (width, height), extracted whole, plus the `crop` window. Admission reserves
/// it before the source is read, so it must never be below the peak from
/// [`j2k_jpeg::transcode::estimate_dct_windows`], which gates the crop.
pub(crate) fn lossless_crop_coefficient_bound(source: (u32, u32), crop: (u32, u32)) -> u64 {
    max_blocks(source.0, source.1)
        .saturating_mul(MAX_EXTRACTED_BLOCK_BYTES)
        .saturating_add(max_blocks(crop.0, crop.1).saturating_mul(WINDOW_BLOCK_BYTES))
}

/// The source bytes, up to as many again for the JFIF/Adobe segments copied out
/// of them, and the worst-case output.
fn lossless_crop_set_aside(source_len: u64, crop: (u32, u32)) -> u64 {
    source_len
        .saturating_mul(2)
        .saturating_add(lossless_crop_output_bound(source_len, crop.0, crop.1))
}

/// Coefficient budget left from `reservation` after [`lossless_crop_set_aside`].
pub(crate) fn lossless_crop_coefficient_budget(
    reservation: u64,
    source_len: u64,
    crop: (u32, u32),
) -> u64 {
    reservation.saturating_sub(lossless_crop_set_aside(source_len, crop))
}

/// Reservation whose [`lossless_crop_coefficient_budget`] is the
/// [`lossless_crop_coefficient_bound`] of `source` and `crop`.
pub(crate) fn lossless_crop_reservation(
    source_len: u64,
    source: (u32, u32),
    crop: (u32, u32),
) -> u64 {
    lossless_crop_set_aside(source_len, crop)
        .saturating_add(lossless_crop_coefficient_bound(source, crop))
}

/// [`lossless_crop_or_whole_jpeg`] as a raw tile. `working_set` is the admission
/// reservation for `data`, the coefficients and the output together.
pub(crate) fn lossless_crop_raw_tile(
    data: Vec<u8>,
    rect: PixelRect,
    working_set: u64,
    max_output_bytes: u64,
) -> Result<RawCompressedTile, WsiError> {
    let tile = (rect.width, rect.height);
    let budget = lossless_crop_coefficient_budget(working_set, data.len() as u64, tile);
    lossless_crop_or_whole_jpeg(
        data,
        (rect.x, rect.y, rect.width, rect.height),
        budget,
        max_output_bytes,
    )?
    .into_raw_tile(tile)
}

#[derive(Debug)]
pub(super) enum CropFailure {
    /// The stream is intact as far as it was read, but the crop needs more storage
    /// than admitted or j2k-jpeg does not cut its coding. A single JPEG that raw
    /// passthrough can describe is returned whole instead.
    Unavailable(WsiError),
    /// The request or the stream is invalid. Nothing stands in for the crop.
    Invalid(WsiError),
}

impl CropFailure {
    pub(super) fn into_error(self) -> WsiError {
        match self {
            Self::Unavailable(err) | Self::Invalid(err) => err,
        }
    }

    pub(super) fn from_decode(err: JpegError) -> Self {
        match err {
            // j2k-jpeg decides this from the headers, before any entropy decoding.
            JpegError::MemoryCapExceeded { requested, cap } => {
                Self::Unavailable(WsiError::ResourceLimit {
                    resource: COEFFICIENT_RESOURCE,
                    requested: requested as u64,
                    limit: cap as u64,
                })
            }
            JpegError::NotImplemented { .. }
            | JpegError::UnsupportedSof { .. }
            | JpegError::UnsupportedPredictor { .. }
            | JpegError::UnsupportedBitDepth { .. }
            | JpegError::UnsupportedComponentCount { .. }
            | JpegError::UnsupportedColorSpace { .. }
            | JpegError::ZeroDimension { .. }
            | JpegError::DimensionOverflow { .. } => Self::Unavailable(WsiError::Unsupported {
                reason: format!("lossless JPEG crop does not cut this JPEG: {err}"),
            }),
            JpegError::RectOutOfBounds {
                rect,
                width,
                height,
            } => Self::Invalid(
                clamp_rect((rect.x, rect.y, rect.w, rect.h), (width, height))
                    .err()
                    .unwrap_or_else(|| WsiError::Unsupported {
                        reason: format!("lossless JPEG crop rectangle is invalid: {err}"),
                    }),
            ),
            // `JpegError` is non-exhaustive, so a variant added later is an error too,
            // never a silent whole-JPEG answer.
            err => Self::Invalid(WsiError::Jpeg(format!(
                "lossless JPEG crop could not read its source: {err}"
            ))),
        }
    }
}

impl From<LosslessCropError> for CropFailure {
    fn from(err: LosslessCropError) -> Self {
        match err {
            LosslessCropError::Decode(err) => Self::from_decode(err),
            // Baseline JPEG cannot hold 16-bit quantization values or magnitudes beyond
            // the baseline Huffman categories.
            LosslessCropError::Encode(JpegEncodeError::InvalidDctImage { reason }) => {
                Self::Unavailable(WsiError::Unsupported {
                    reason: format!(
                        "lossless JPEG crop cannot re-emit its source as baseline JPEG: {reason}"
                    ),
                })
            }
            LosslessCropError::Encode(JpegEncodeError::MemoryCapExceeded { requested, cap }) => {
                Self::Unavailable(WsiError::ResourceLimit {
                    resource: OUTPUT_RESOURCE,
                    requested: requested as u64,
                    limit: cap as u64,
                })
            }
            LosslessCropError::Encode(err) => Self::Invalid(WsiError::Jpeg(format!(
                "lossless JPEG crop re-emission failed: {err}"
            ))),
        }
    }
}

/// j2k-jpeg parses a multi-component header with more blocks per MCU than JPEG
/// allows, so without this check such a stream could be handed on whole when its
/// crop is unavailable.
fn check_blocks_per_mcu(sampling: &[(u8, u8)]) -> Result<(), WsiError> {
    let blocks: u32 = sampling
        .iter()
        .map(|&(h, v)| u32::from(h) * u32::from(v))
        .sum();
    if sampling.len() > 1 && blocks > MAX_BLOCKS_PER_MCU {
        return Err(WsiError::Jpeg(format!(
            "lossless JPEG crop requires at most {MAX_BLOCKS_PER_MCU} blocks per MCU, got {blocks}"
        )));
    }
    Ok(())
}

/// Crop `rect = (x, y, w, h)` out of one standalone JPEG without changing
/// quantized coefficients, or return the JPEG unchanged when the crop is not
/// available.
///
/// The crop starts at the MCU-grid corner at or above-left of (x, y) and ends at
/// the requested far edges clamped to the source. `tile_region` locates the
/// request. Sources are baseline or progressive Huffman JPEGs with 1 or 3 8-bit
/// components. The output is baseline sequential, keeps the source's JFIF/Adobe
/// markers, component IDs and quant tables, and has no restart interval.
///
/// `max_coefficient_bytes` bounds the working set j2k-jpeg estimates from the
/// headers. That is the window's blocks for a single-scan baseline source and the
/// whole image for a progressive or multi-scan one. Over budget, nothing is
/// entropy-decoded.
///
/// `standalone` is returned whole when the crop is over budget, when j2k-jpeg
/// cannot cut it, such as with quantization values baseline JPEG cannot hold, or when
/// the crop exceeds `max_output_bytes` and `standalone` does not. A crop uses the
/// standard Huffman tables, so it can outgrow a source with optimized ones. Other
/// coding processes stay unsupported. A malformed header is always an error, and
/// corrupt entropy data is an error once it is decoded.
pub(crate) fn lossless_crop_or_whole_jpeg(
    standalone: Vec<u8>,
    rect: (u32, u32, u32, u32),
    max_coefficient_bytes: u64,
    max_output_bytes: u64,
) -> Result<LosslessJpeg, WsiError> {
    check_nonzero_rect(rect)?;
    let (x, y, w, h) = rect;
    let mut options = LosslessCropOptions::default();
    options.max_working_bytes = usize::try_from(max_coefficient_bytes).unwrap_or(usize::MAX);
    let unavailable = match lossless_crop(&standalone, j2k_jpeg::Rect { x, y, w, h }, options) {
        Ok(crop)
            if crop.data.len() as u64 <= max_output_bytes
                || standalone.len() as u64 > max_output_bytes =>
        {
            let source = whole_jpeg_info(&standalone)?.ok_or_else(|| {
                WsiError::Jpeg("lossless JPEG crop could not describe its source".into())
            })?;
            return Ok(LosslessJpeg {
                data: crop.data,
                width: crop.width,
                height: crop.height,
                tile_region: (crop.region.x, crop.region.y, crop.region.w, crop.region.h),
                info: JpegFrameInfo {
                    width: crop.width,
                    height: crop.height,
                    ..source
                },
            });
        }
        Ok(crop) => WsiError::ResourceLimit {
            resource: OUTPUT_RESOURCE,
            requested: crop.data.len() as u64,
            limit: max_output_bytes,
        },
        Err(err) => match CropFailure::from(err) {
            CropFailure::Unavailable(err) => err,
            CropFailure::Invalid(err) => return Err(err),
        },
    };
    let info = whole_jpeg_info(&standalone)?.ok_or(unavailable)?;
    let (x_end, y_end) = clamp_rect(rect, (info.width, info.height))?;
    Ok(LosslessJpeg {
        data: standalone,
        width: info.width,
        height: info.height,
        tile_region: (x, y, x_end - x, y_end - y),
        info,
    })
}

/// `Some` only for 8-bit gray or 3-component baseline or progressive Huffman
/// JPEGs. A header that j2k-jpeg parses but that breaks the JPEG standard is an
/// error, so it is never handed on whole.
fn whole_jpeg_info(standalone: &[u8]) -> Result<Option<JpegFrameInfo>, WsiError> {
    let Ok(header) = j2k_jpeg::Decoder::inspect(standalone) else {
        return Ok(None);
    };
    let photometric_interpretation = match header.color_space {
        j2k_jpeg::ColorSpace::Grayscale => EncodedTilePhotometricInterpretation::Monochrome2,
        j2k_jpeg::ColorSpace::Rgb => EncodedTilePhotometricInterpretation::Rgb,
        j2k_jpeg::ColorSpace::YCbCr => EncodedTilePhotometricInterpretation::YbrFull422,
        _ => return Ok(None),
    };
    let (width, height) = header.dimensions;
    if !matches!(header.sof_kind, SofKind::Baseline8 | SofKind::Progressive8)
        || !matches!(header.sampling.len(), 1 | 3)
        || width == 0
        || height == 0
    {
        return Ok(None);
    }
    check_blocks_per_mcu(header.sampling.components())?;
    Ok(Some(JpegFrameInfo {
        width,
        height,
        bits_allocated: 8,
        samples_per_pixel: header.sampling.len() as u16,
        photometric_interpretation,
    }))
}

/// [`lossless_crop_or_whole_jpeg`]'s crop for standalone JPEGs stacked top to
/// bottom, such as TIFF strips.
///
/// All parts must share width, components, sampling factors and color signalling,
/// and the parts the crop touches must share quant tables. Every part but the last
/// must be a whole number of MCU rows tall. Touched parts are entropy-decoded one
/// at a time, so `max_coefficient_bytes` bounds the cropped window's blocks plus
/// the largest working set of one touched part. No single stored JPEG holds the
/// stack, so exceeding it returns [`WsiError::ResourceLimit`] before any entropy
/// decoding.
pub(crate) fn lossless_crop_jpeg_stack(
    parts: &[&[u8]],
    rect: (u32, u32, u32, u32),
    max_coefficient_bytes: u64,
) -> Result<LosslessJpeg, WsiError> {
    check_nonzero_rect(rect)?;
    let stack = SourceStack::parse(parts)?;
    let window = CropWindow::new(rect, &stack)?;
    let touched = stack.touched_parts(&window)?;
    let requested = stack.coefficient_bytes(&window, &touched);
    ensure_within(COEFFICIENT_RESOURCE, requested, max_coefficient_bytes)?;
    crop_window(&stack, &window, &touched)
}

fn check_nonzero_rect((_, _, width, height): (u32, u32, u32, u32)) -> Result<(), WsiError> {
    if width == 0 || height == 0 {
        return Err(WsiError::Unsupported {
            reason: format!(
                "lossless JPEG crop requires a nonzero rectangle, got {width}x{height}"
            ),
        });
    }
    Ok(())
}

/// Returns the far edges (x_end, y_end) clamped to the image.
fn clamp_rect(
    (x, y, w, h): (u32, u32, u32, u32),
    (width, height): (u32, u32),
) -> Result<(u32, u32), WsiError> {
    if x >= width || y >= height {
        return Err(WsiError::Unsupported {
            reason: format!(
                "lossless JPEG crop origin ({x}, {y}) lies outside the {width}x{height} image"
            ),
        });
    }
    let (Some(x_end), Some(y_end)) = (x.checked_add(w), y.checked_add(h)) else {
        return Err(WsiError::Unsupported {
            reason: format!("lossless JPEG crop rectangle {w}x{h} at ({x}, {y}) overflows u32"),
        });
    };
    Ok((x_end.min(width), y_end.min(height)))
}

fn crop_window(
    stack: &SourceStack<'_>,
    window: &CropWindow,
    touched: &[TouchedPart],
) -> Result<LosslessJpeg, WsiError> {
    let WindowBlocks { profile, blocks } = stack.window_blocks(window, touched)?;
    let image = assemble_baseline_dct_image(&profile, window.width, window.height, blocks)?;
    let reference = &stack.parts[0];
    let markers = DctFrameMarkers {
        app_segments: SourceFrame::color_app_segments(reference.data)?,
        component_ids: reference.frame.sof.component_ids.clone(),
    };
    let data = encode_baseline_dct_image_with_markers(&image, &markers)?;
    let info = whole_jpeg_info(&data)?
        .ok_or_else(|| WsiError::Jpeg("lossless JPEG crop could not describe its output".into()))?;
    Ok(LosslessJpeg {
        data,
        width: window.width,
        height: window.height,
        tile_region: window.tile_region,
        info,
    })
}
