use j2k::DecodeRequest;
use j2k_core::{BackendRequest as J2kBackendRequest, PixelFormat as J2kPixelFormat};
use j2k_metal::{J2kDecoder as J2kMetalJp2kDecoder, MetalDecodeRequest};

use super::prepare::PreparedJp2kJob;
use super::{codec_error, Jp2kColorSpace};
use crate::error::WsiError;
use crate::output::metal::Rgb8Group;

pub(super) fn decode_prepared_jp2k_metal(
    job: &PreparedJp2kJob<'_>,
    sessions: &crate::output::metal::MetalBackendSessions,
) -> Result<crate::output::metal::MetalDeviceTile, WsiError> {
    let mut decoder = J2kMetalJp2kDecoder::new(job.input).map_err(codec_error)?;
    crate::core::execution_telemetry::record(
        crate::core::execution_telemetry::Event::MetalSingleDecodes,
        1,
    );
    let surface = decoder
        .decode_request_to_device_with_session(metal_request(job.request)?, sessions.j2k())
        .map_err(|err| WsiError::Jp2k(format!("strict JP2K Metal decode failed: {err}")))?;
    #[cfg(feature = "route-telemetry")]
    crate::core::execution_telemetry::record_metal_pools(sessions);
    let mut tile = cropped_metal_jp2k_tile(surface, job, sessions, &mut Rgb8Group::default())?;
    if job.output_colorspace == Jp2kColorSpace::YCbCr {
        let converter = sessions.ycbcr_to_rgb8_converter()?;
        tile = tile.ycbcr8_to_rgb8(&converter)?;
    }
    sessions.retain_readback_queue(tile)
}

fn metal_request(request: DecodeRequest) -> Result<MetalDecodeRequest, WsiError> {
    let (fmt, backend) = (J2kPixelFormat::Rgb8, J2kBackendRequest::Metal);
    Ok(match request {
        DecodeRequest::Full => MetalDecodeRequest::full(fmt, backend),
        DecodeRequest::Region { roi } => MetalDecodeRequest::region(fmt, roi, backend),
        DecodeRequest::Reduced { scale } => MetalDecodeRequest::scaled(fmt, scale, backend),
        DecodeRequest::RegionReduced { roi, scale } => {
            MetalDecodeRequest::region_scaled(fmt, roi, scale, backend)
        }
        other => {
            return Err(WsiError::Unsupported {
                reason: format!("no JP2K Metal decode for {other:?}"),
            })
        }
    })
}

/// Crops without color conversion, so YCbCr components stay as decoded.
pub(super) fn cropped_metal_jp2k_tile(
    surface: j2k_metal::Surface,
    job: &PreparedJp2kJob<'_>,
    sessions: &crate::output::metal::MetalBackendSessions,
    group: &mut Rgb8Group,
) -> Result<crate::output::metal::MetalDeviceTile, WsiError> {
    let tile = crate::output::metal::MetalDeviceTile::from_j2k(surface)?.ok_or_else(|| {
        WsiError::Unsupported {
            reason: "strict JP2K Metal decode returned a non-resident surface".into(),
        }
    })?;
    let tile = match job.output_colorspace {
        Jp2kColorSpace::Rgb => group.align(tile, sessions)?,
        Jp2kColorSpace::YCbCr => tile,
    };
    tile.crop_top_left(job.expected_width, job.expected_height)
}
