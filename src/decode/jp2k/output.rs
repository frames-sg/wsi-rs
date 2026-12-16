use crate::core::types::CpuTile;
use crate::decode::jp2k::Jp2kColorSpace;
use crate::decode::jp2k_backend::DecodedInterleavedImage;
use crate::decode::jp2k_raster::{
    interleaved_image_to_cropped_sample_buffer, interleaved_image_to_sample_buffer,
};
use crate::error::WsiError;

pub(super) fn sample_buffer_from_rgb8_bytes(
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    expected_width: u32,
    expected_height: u32,
    colorspace: Jp2kColorSpace,
) -> Result<CpuTile, WsiError> {
    let image = DecodedInterleavedImage {
        width: width as usize,
        height: height as usize,
        colorspace,
        pixels: bytes,
    };
    // RGB at the decoded size is the buffer as decoded, whatever its size;
    // the crop refuses an empty image.
    if colorspace == Jp2kColorSpace::Rgb && width == expected_width && height == expected_height {
        return interleaved_image_to_sample_buffer(image);
    }
    interleaved_image_to_cropped_sample_buffer(image, expected_width, expected_height)
}
