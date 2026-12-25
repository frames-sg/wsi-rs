pub(crate) mod dct_reemit;
pub(crate) mod frame;
mod input;
pub(crate) mod lossless;

#[cfg(test)]
mod tests;

use input::{
    checked_jpeg_rgb_len, decode_jpeg_rgb16_with_color_transform,
    decode_jpeg_rgb_with_color_transform_and_patch, effective_jpeg_color_transform,
    prepare_jpeg_input, validate_jpeg_size_override,
};
pub(crate) use input::{
    decode_jpeg_rgb_downscaled_with_size_override, decode_jpeg_rgb_region,
    decode_jpeg_rgb_with_color_transform, decode_jpeg_view, jpeg_dimensions, set_sof_dimensions,
    slide_jpeg_decode_options,
};

use std::borrow::Cow;

use crate::core::types::{
    ColorSpace, Compression, CpuTile, CpuTileData, CpuTileLayout,
    EncodedTilePhotometricInterpretation, RawCompressedTile,
};
use crate::error::WsiError;
pub(crate) use j2k_jpeg::is_sof_marker;
use j2k_jpeg::{
    decode_prepared_jpeg_tiles_rgb8, ColorSpace as J2kColorSpace,
    ColorTransform as J2kColorTransform, Decoder as J2kJpegDecoder, JpegView as J2kJpegView,
    PreparedJpeg, PreparedJpegTileJob,
};
use rayon::prelude::*;

/// Maximum total bytes allowed for a single JPEG decode allocation.
/// Set to 512 MB to cover large NDPI full-decode levels while preventing
/// OOM from crafted JPEG headers with extreme dimensions.
const MAX_JPEG_DECODE_BYTES: u64 = crate::core::limits::MAX_DECODED_IMAGE_BYTES;
const JPEG_MAX_DIMENSION: u16 = 65500;

/// Interleaved RGB samples: `u8` for 8-bit JPEG, `u16` for 12-bit JPEG.
pub(crate) struct DecodedJpegRgb<T = u8> {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<T>,
}

pub(crate) fn standalone_raw_jpeg_tile(data: Vec<u8>) -> Result<RawCompressedTile, WsiError> {
    if !data.starts_with(&[0xFF, 0xD8]) || !data.ends_with(&[0xFF, 0xD9]) {
        return Err(WsiError::Unsupported {
            reason: "raw JPEG passthrough requires a standalone SOI/EOI-delimited image".into(),
        });
    }

    let info = J2kJpegDecoder::inspect(&data).map_err(|err| WsiError::Unsupported {
        reason: format!("raw JPEG passthrough could not inspect the image: {err}"),
    })?;
    if info.bit_depth != 8 {
        return Err(WsiError::Unsupported {
            reason: format!(
                "raw JPEG passthrough requires 8-bit samples, got {}-bit",
                info.bit_depth
            ),
        });
    }

    let (samples_per_pixel, photometric_interpretation) = match info.color_space {
        J2kColorSpace::Grayscale if info.sampling.len() == 1 => {
            (1, EncodedTilePhotometricInterpretation::Monochrome2)
        }
        J2kColorSpace::Rgb if info.sampling.len() == 3 => {
            (3, EncodedTilePhotometricInterpretation::Rgb)
        }
        J2kColorSpace::YCbCr if info.sampling.len() == 3 => {
            (3, EncodedTilePhotometricInterpretation::YbrFull422)
        }
        color_space => {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "raw JPEG passthrough supports 8-bit Gray, RGB, or YCbCr images, got {:?} with {} components",
                    color_space,
                    info.sampling.len()
                ),
            });
        }
    };

    Ok(RawCompressedTile::builder(Compression::Jpeg)
        .dimensions(info.dimensions.0, info.dimensions.1)
        .bits_allocated(u16::from(info.bit_depth))
        .samples_per_pixel(samples_per_pixel)
        .photometric_interpretation(photometric_interpretation)
        .data(data)
        .build()?)
}

#[derive(Debug)]
pub(crate) struct JpegDecodeJob<'a> {
    pub data: Cow<'a, [u8]>,
    pub tables: Option<Cow<'a, [u8]>>,
    pub expected_width: u32,
    pub expected_height: u32,
    pub color_transform: J2kColorTransform,
    pub force_dimensions: bool,
}

impl<'a> JpegDecodeJob<'a> {
    /// A self-contained JPEG decoded at the size its SOF declares.
    pub(crate) fn standalone(data: &'a [u8]) -> Self {
        Self::with_expected(data, 0, 0)
    }

    /// A self-contained JPEG expected to be `width` x `height`. A zero size in its
    /// SOF is repaired to match.
    pub(crate) fn with_expected(data: &'a [u8], width: u32, height: u32) -> Self {
        Self {
            data: Cow::Borrowed(data),
            tables: None,
            expected_width: width,
            expected_height: height,
            color_transform: J2kColorTransform::Auto,
            force_dimensions: false,
        }
    }
}

/// Decode a self-contained JPEG, such as an associated image, to RGB.
pub(crate) fn decode_standalone_jpeg(data: &[u8]) -> Result<CpuTile, WsiError> {
    decode_one_jpeg_job(&JpegDecodeJob::standalone(data))
}

struct PreparedBatchJpeg<'a> {
    input: Cow<'a, [u8]>,
    output_width: u32,
    output_height: u32,
    output_len: usize,
    effective_color_transform: J2kColorTransform,
}

pub(crate) fn decode_jpeg_rgb_with_size_override(
    data: &[u8],
    tables: Option<&[u8]>,
    image_width: u32,
    image_height: u32,
    color_transform: J2kColorTransform,
) -> Result<DecodedJpegRgb, WsiError> {
    validate_jpeg_size_override(image_width, image_height)?;
    decode_jpeg_rgb_with_color_transform_and_patch(
        data,
        tables,
        image_width,
        image_height,
        true,
        color_transform,
    )
}

pub(crate) fn decode_batch_jpeg<'a>(jobs: &[JpegDecodeJob<'a>]) -> Vec<Result<CpuTile, WsiError>> {
    if jobs.len() > 1 {
        if let Some(results) = try_decode_batch_jpeg_with_j2k(jobs) {
            return results;
        }
    }
    if jobs.len() <= 1 {
        return jobs.iter().map(decode_one_jpeg_job).collect();
    }
    jobs.par_iter().map(decode_one_jpeg_job).collect()
}

/// Each job keeps its own color interpretation and codec failure, so one batch
/// can mix RGB, YCbCr, and grayscale tiles.
fn try_decode_batch_jpeg_with_j2k<'a>(
    jobs: &[JpegDecodeJob<'a>],
) -> Option<Vec<Result<CpuTile, WsiError>>> {
    let prepared = jobs
        .iter()
        .map(prepare_j2k_batch_jpeg_job)
        .collect::<Option<Vec<_>>>()?;
    let mut outputs = prepared
        .iter()
        .map(|job| vec![0u8; job.output_len])
        .collect::<Vec<_>>();
    let mut batch_jobs = prepared
        .iter()
        .zip(outputs.iter_mut())
        .map(|(job, output)| PreparedJpegTileJob {
            input: PreparedJpeg::Borrowed(job.input.as_ref()),
            out: output.as_mut_slice(),
            stride: job.output_width as usize * 3,
            options: slide_jpeg_decode_options(job.effective_color_transform),
        })
        .collect::<Vec<_>>();
    let results = decode_prepared_jpeg_tiles_rgb8(&mut batch_jobs).ok()?;
    drop(batch_jobs);

    Some(
        prepared
            .into_iter()
            .zip(outputs)
            .zip(results)
            .map(|((job, pixels), result)| {
                let decoded = result.map_err(|source| WsiError::Codec {
                    codec: "jpeg",
                    source: Box::new(source),
                })?;
                input::log_recovered_jpeg_warnings(decoded.recovered, &decoded.warnings);
                if decoded.dimensions != (job.output_width, job.output_height)
                    || (decoded.decoded.w, decoded.decoded.h)
                        != (job.output_width, job.output_height)
                {
                    return Err(WsiError::Jpeg(format!(
                        "prepared JPEG batch decoded {}x{} of a {}x{} image",
                        decoded.decoded.w,
                        decoded.decoded.h,
                        decoded.dimensions.0,
                        decoded.dimensions.1
                    )));
                }
                CpuTile::from_u8_interleaved(
                    job.output_width,
                    job.output_height,
                    3,
                    ColorSpace::Rgb,
                    pixels,
                )
            })
            .collect(),
    )
}

fn prepare_j2k_batch_jpeg_job<'j, 'a>(job: &'j JpegDecodeJob<'a>) -> Option<PreparedBatchJpeg<'j>> {
    if job.expected_width == 0 || job.expected_height == 0 {
        return None;
    }
    if job.force_dimensions
        && (job.expected_width > u16::MAX as u32 || job.expected_height > u16::MAX as u32)
    {
        return None;
    }

    let input = prepare_jpeg_input(
        job.data.as_ref(),
        job.tables.as_deref(),
        job.expected_width,
        job.expected_height,
        job.force_dimensions,
    )
    .ok()?;
    let info = J2kJpegView::parse(input.as_ref()).ok()?;
    let encoded_dimensions = info.info().dimensions;
    if encoded_dimensions != (job.expected_width, job.expected_height) {
        return None;
    }
    let effective_color_transform = effective_jpeg_color_transform(
        info.info().sampling.len(),
        info.info().color_space,
        job.color_transform,
    );
    let output_len = checked_jpeg_rgb_len(job.expected_width, job.expected_height).ok()?;

    Some(PreparedBatchJpeg {
        input,
        output_width: job.expected_width,
        output_height: job.expected_height,
        output_len,
        effective_color_transform,
    })
}

/// Decode 12-bit JPEGs to RGB `u16` samples in 0..=4095, with grayscale
/// projected to R=G=B. Only full-size decodes without SOF dimension overrides
/// are supported.
pub(crate) fn decode_batch_jpeg_rgb16<'a>(
    jobs: &[JpegDecodeJob<'a>],
) -> Vec<Result<CpuTile, WsiError>> {
    if jobs.len() <= 1 {
        return jobs.iter().map(decode_one_jpeg_job_rgb16).collect();
    }
    jobs.par_iter().map(decode_one_jpeg_job_rgb16).collect()
}

fn decode_one_jpeg_job_rgb16(job: &JpegDecodeJob<'_>) -> Result<CpuTile, WsiError> {
    if job.force_dimensions {
        return Err(WsiError::Unsupported {
            reason: "12-bit JPEG decode supports only full-size frames without dimension overrides"
                .into(),
        });
    }
    let decoded = decode_jpeg_rgb16_with_color_transform(
        job.data.as_ref(),
        job.tables.as_deref(),
        job.expected_width,
        job.expected_height,
        job.color_transform,
    )
    .map_err(|err| WsiError::Codec {
        codec: "jpeg",
        source: Box::new(err),
    })?;
    CpuTile::new(
        decoded.width,
        decoded.height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        CpuTileData::u16(decoded.pixels),
    )
}

pub(super) fn decode_one_jpeg_job(job: &JpegDecodeJob<'_>) -> Result<CpuTile, WsiError> {
    let decoded = if job.force_dimensions {
        decode_jpeg_rgb_with_size_override(
            job.data.as_ref(),
            job.tables.as_deref(),
            job.expected_width,
            job.expected_height,
            job.color_transform,
        )
    } else {
        decode_jpeg_rgb_with_color_transform(
            job.data.as_ref(),
            job.tables.as_deref(),
            job.expected_width,
            job.expected_height,
            job.color_transform,
        )
    }
    .map_err(|err| WsiError::Codec {
        codec: "jpeg",
        source: Box::new(err),
    })?;

    CpuTile::from_u8_interleaved(
        decoded.width,
        decoded.height,
        3,
        ColorSpace::Rgb,
        decoded.pixels,
    )
}
