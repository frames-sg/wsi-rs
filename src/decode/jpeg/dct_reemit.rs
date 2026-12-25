//! WSI color and component signalling for baseline JPEG re-emission.
//! j2k-jpeg handles entropy coding, Annex K Huffman tables and frame layout.

use j2k_jpeg::transcode::{
    encode_baseline_dct_image_with_options, BaselineDctEncodeOptions, JpegDctImage,
};
use j2k_jpeg::JpegEncodeError;

use crate::error::WsiError;

/// Component identifiers j2k-jpeg writes for a frame it lays out itself.
const NUMERIC_COMPONENT_IDS: [u8; 3] = [1, 2, 3];

/// Re-emit with numeric component IDs. RGB and YCbCr output carries an Adobe
/// APP14 transform because the sampling of 4:4:4 YCbCr alone is ambiguous.
pub(crate) fn encode_baseline_dct_image(image: &JpegDctImage) -> Result<Vec<u8>, WsiError> {
    let component_count = image.components.len();
    let adobe_transform = match (component_count, image.color_space) {
        (1, j2k_jpeg::ColorSpace::Grayscale) => None,
        (3, j2k_jpeg::ColorSpace::Rgb) => Some(0),
        (3, j2k_jpeg::ColorSpace::YCbCr) => Some(1),
        _ => {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "DCT JPEG re-emission supports gray, RGB or YCbCr, got {:?} with {component_count} components",
                    image.color_space
                ),
            });
        }
    };
    let app_segments = adobe_transform.map(|transform| {
        [
            0xFF, 0xEE, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, transform,
        ]
    });
    encode(
        image,
        BaselineDctEncodeOptions {
            app_segments: app_segments
                .as_ref()
                .map_or(&[], |segment| segment.as_slice()),
            component_ids: &NUMERIC_COMPONENT_IDS[..component_count],
        },
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DctFrameMarkers {
    /// Complete APPn marker segments (marker, length, payload), such as JFIF
    /// APP0 and Adobe APP14, written right after SOI.
    pub(crate) app_segments: Vec<u8>,
    /// SOF and SOS component identifiers in declaration order.
    pub(crate) component_ids: Vec<u8>,
}

/// Re-emit as a baseline JPEG with the source's signalling. Every component
/// keeps its own quant table, so distinct Cb and Cr tables survive. Huffman
/// tables are the JPEG Annex K defaults and no restart interval is written.
pub(crate) fn encode_baseline_dct_image_with_markers(
    image: &JpegDctImage,
    markers: &DctFrameMarkers,
) -> Result<Vec<u8>, WsiError> {
    encode(
        image,
        BaselineDctEncodeOptions {
            app_segments: &markers.app_segments,
            component_ids: &markers.component_ids,
        },
    )
}

fn encode(
    image: &JpegDctImage,
    options: BaselineDctEncodeOptions<'_>,
) -> Result<Vec<u8>, WsiError> {
    encode_baseline_dct_image_with_options(image, options).map_err(|error| match error {
        JpegEncodeError::InvalidDctImage { reason } => WsiError::Unsupported {
            reason: format!("DCT JPEG re-emission rejected the coefficient image: {reason}"),
        },
        error => WsiError::Jpeg(format!("DCT JPEG re-emission failed: {error}")),
    })
}
