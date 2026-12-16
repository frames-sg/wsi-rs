use j2k_core::BackendRequest as J2kBackendRequest;
use std::borrow::Cow;

use crate::error::WsiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Jp2kColorSpace {
    Rgb,
    YCbCr,
}

#[derive(Debug, Clone)]
pub(crate) struct Jp2kDecodeJob<'a> {
    pub data: Cow<'a, [u8]>,
    pub expected_width: u32,
    pub expected_height: u32,
    pub rgb_color_space: bool,
    pub backend: J2kBackendRequest,
}

impl Jp2kDecodeJob<'_> {
    /// The color space the container declares for the decoded components.
    fn color_space(&self) -> Jp2kColorSpace {
        if self.rgb_color_space {
            Jp2kColorSpace::Rgb
        } else {
            Jp2kColorSpace::YCbCr
        }
    }
}

/// A codec failure as [`WsiError::Jp2k`], carrying the codec's message.
pub(crate) fn codec_error(error: impl std::fmt::Display) -> WsiError {
    WsiError::Jp2k(error.to_string())
}

mod batch;
mod cpu;
#[cfg(feature = "cuda")]
mod cuda;
#[cfg(any(feature = "metal", feature = "cuda"))]
mod device;
#[cfg(feature = "metal")]
#[path = "jp2k/metal.rs"]
mod metal_backend;
#[cfg(all(feature = "metal", target_os = "macos"))]
mod metal_batch;
mod output;
mod prepare;
mod source;

pub(crate) use source::CodestreamSource;

pub(crate) use batch::decode_batch_jp2k;
#[cfg(test)]
pub(crate) use cpu::decode_jp2k_to_sample_buffer;
pub(crate) use cpu::{jp2k_decodable_reduction_levels, reduced_jp2k_dimensions};
#[cfg(feature = "cuda")]
pub(crate) use device::decode_batch_jp2k_cuda;
#[cfg(feature = "metal")]
pub(crate) use device::{decode_batch_jp2k_metal, decode_region_batch_jp2k_metal};
#[cfg(feature = "metal")]
pub(crate) use prepare::device_downscale;

#[cfg(test)]
#[path = "jp2k/tests.rs"]
mod tests;
