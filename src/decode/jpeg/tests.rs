use super::input::checked_jpeg_preparation_len;
use super::*;
use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder};

fn encode_test_jpeg(img: &image::RgbImage) -> Vec<u8> {
    let mut encoded = Vec::new();
    JpegEncoder::new(&mut encoded, 90)
        .encode(
            img.as_raw().as_slice(),
            img.width() as u16,
            img.height() as u16,
            JpegColorType::Rgb,
        )
        .unwrap();
    encoded
}

fn decode_jpeg_rgb(
    data: &[u8],
    tables: Option<&[u8]>,
    expected_width: u32,
    expected_height: u32,
) -> Result<DecodedJpegRgb, WsiError> {
    decode_jpeg_rgb_with_color_transform(
        data,
        tables,
        expected_width,
        expected_height,
        J2kColorTransform::Auto,
    )
}

#[test]
fn sof_marker_classification_covers_every_marker_byte() {
    const EXPECTED: [u8; 13] = [
        0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF,
    ];

    for marker in u8::MIN..=u8::MAX {
        assert_eq!(
            is_sof_marker(marker),
            EXPECTED.contains(&marker),
            "unexpected SOF classification for marker FF{marker:02X}",
        );
    }
}

mod batch;
mod cpu;
mod errors;
mod frame_tables;
mod input_repair;
mod lossless;
