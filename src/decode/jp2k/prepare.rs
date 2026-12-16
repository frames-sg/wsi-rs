use j2k::DecodeRequest;
use j2k_core::{BackendRequest, Downscale, PixelFormat, Rect};

use super::cpu::decoded_region_dimensions;
use super::output::sample_buffer_from_rgb8_bytes;
use crate::core::types::CpuTile;
use crate::decode::jp2k::{codec_error, Jp2kColorSpace, Jp2kDecodeJob};
use crate::decode::jp2k_backend::effective_output_colorspace;
use crate::decode::jp2k_codestream::{
    codestream_header_from_view, validate_pixel_contract, Jp2kCodestreamInfo,
};
use crate::error::WsiError;

#[derive(Debug, Clone, Copy)]
pub(super) struct PreparedJp2kJob<'a> {
    pub(super) input: &'a [u8],
    pub(super) decoded_width: u32,
    pub(super) decoded_height: u32,
    pub(super) expected_width: u32,
    pub(super) expected_height: u32,
    pub(super) output_colorspace: Jp2kColorSpace,
    pub(super) row_bytes: usize,
    pub(super) output_len: usize,
    pub(super) backend: BackendRequest,
    /// The pixels to decode: the full image, or a region at a reduction for
    /// device batches. `decoded_*` is this request's output size.
    #[cfg_attr(not(feature = "metal"), allow(dead_code))]
    pub(super) request: DecodeRequest,
}

impl PreparedJp2kJob<'_> {
    /// The job's CPU tile from its decoded RGB8 `pixels`: cropped to the
    /// expected size and converted to RGB when the components are YCbCr.
    pub(super) fn cpu_tile(&self, pixels: Vec<u8>) -> Result<CpuTile, WsiError> {
        sample_buffer_from_rgb8_bytes(
            pixels,
            self.decoded_width,
            self.decoded_height,
            self.expected_width,
            self.expected_height,
            self.output_colorspace,
        )
    }
}

/// The device downscale for `reduction` wavelet reductions. Device decoders
/// reduce by at most three levels.
#[cfg_attr(not(feature = "metal"), allow(dead_code))]
pub(crate) fn device_downscale(reduction: u8) -> Option<Downscale> {
    match reduction {
        0 => Some(Downscale::None),
        1 => Some(Downscale::Half),
        2 => Some(Downscale::Quarter),
        3 => Some(Downscale::Eighth),
        _ => None,
    }
}

/// A device job for `region` of `data`, in full-resolution coordinates, at
/// `reduction` wavelet reductions. As on the CPU region path, only the
/// region's output is bounded.
#[cfg_attr(not(feature = "metal"), allow(dead_code))]
pub(super) fn prepare_jp2k_region_job<'a>(
    data: &'a [u8],
    grid: &j2k::J2kReferenceGrid,
    region: Rect,
    reduction: u8,
    backend: BackendRequest,
) -> Result<PreparedJp2kJob<'a>, WsiError> {
    crate::core::execution_telemetry::record(
        crate::core::execution_telemetry::Event::Jp2kPreparations,
        1,
    );
    let scale = device_downscale(reduction).ok_or_else(|| WsiError::Unsupported {
        reason: format!("JP2K device decode reduces at most 3 levels, not {reduction}"),
    })?;
    let (width, height) = decoded_region_dimensions(grid, region, reduction)?;
    let row_bytes = width as usize * PixelFormat::Rgb8.bytes_per_pixel();
    let whole = region.x == 0 && region.y == 0 && (region.w, region.h) == grid.image_size;
    let request = match (whole, scale) {
        (true, Downscale::None) => DecodeRequest::Full,
        (true, scale) => DecodeRequest::Reduced { scale },
        (false, Downscale::None) => DecodeRequest::Region { roi: region },
        (false, scale) => DecodeRequest::RegionReduced { roi: region, scale },
    };
    Ok(PreparedJp2kJob {
        input: data,
        decoded_width: width,
        decoded_height: height,
        expected_width: width,
        expected_height: height,
        output_colorspace: Jp2kColorSpace::Rgb,
        row_bytes,
        output_len: row_bytes * height as usize,
        backend,
        request,
    })
}

pub(super) fn prepare_jp2k_job<'a>(
    job: &'a Jp2kDecodeJob<'_>,
) -> Result<PreparedJp2kJob<'a>, WsiError> {
    prepare_jp2k_input(
        job.data.as_ref(),
        job.expected_width,
        job.expected_height,
        job.color_space(),
        job.backend,
    )
}

pub(super) fn prepare_jp2k_input(
    data: &[u8],
    expected_width: u32,
    expected_height: u32,
    colorspace: Jp2kColorSpace,
    backend: BackendRequest,
) -> Result<PreparedJp2kJob<'_>, WsiError> {
    prepare_jp2k_input_and_view(data, expected_width, expected_height, colorspace, backend)
        .map(|(job, _)| job)
}

pub(super) fn prepare_jp2k_input_and_view(
    data: &[u8],
    expected_width: u32,
    expected_height: u32,
    colorspace: Jp2kColorSpace,
    backend: BackendRequest,
) -> Result<(PreparedJp2kJob<'_>, j2k::J2kView<'_>), WsiError> {
    crate::core::execution_telemetry::record(
        crate::core::execution_telemetry::Event::Jp2kPreparations,
        1,
    );
    if data.is_empty() {
        return Err(WsiError::Jp2k("empty JP2K data".into()));
    }
    let view = j2k::J2kView::parse(data).map_err(codec_error)?;
    let header = codestream_header_from_view(&view)?;
    validate_jp2k_geometry(&header, expected_width, expected_height)?;
    let row_bytes = (header.image_width as usize)
        .checked_mul(PixelFormat::Rgb8.bytes_per_pixel())
        .ok_or_else(|| WsiError::Jp2k("j2k JP2K row byte count overflow".into()))?;
    let output_len = row_bytes
        .checked_mul(header.image_height as usize)
        .ok_or_else(|| WsiError::Jp2k("j2k JP2K output size overflow".into()))?;
    Ok((
        PreparedJp2kJob {
            input: data,
            decoded_width: header.image_width,
            decoded_height: header.image_height,
            expected_width,
            expected_height,
            output_colorspace: effective_output_colorspace(&header, colorspace),
            row_bytes,
            output_len,
            backend,
            request: DecodeRequest::Full,
        },
        view,
    ))
}

fn validate_jp2k_geometry(
    header: &Jp2kCodestreamInfo,
    expected_width: u32,
    expected_height: u32,
) -> Result<(), WsiError> {
    validate_pixel_contract(header)?;
    if header.image_width < expected_width || header.image_height < expected_height {
        return Err(WsiError::Jp2k(format!(
            "dimension mismatch: expected at least {}x{}, got {}x{}",
            expected_width, expected_height, header.image_width, header.image_height
        )));
    }

    Ok(())
}
