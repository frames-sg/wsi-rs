use super::*;
use crate::core::types::{ColorSpace, CpuTileData, CpuTileLayout};
use crate::decode::jp2k_codestream::{effective_output_colorspace, Jp2kCodestreamInfo};

fn test_header(multiple_component_transform: bool) -> Jp2kCodestreamInfo {
    Jp2kCodestreamInfo {
        image_width: 2,
        image_height: 1,
        components: vec![],
        multiple_component_transform,
    }
}

#[test]
fn multiple_component_transform_forces_rgb_output() {
    let header = test_header(true);
    assert_eq!(
        effective_output_colorspace(&header, Jp2kColorSpace::YCbCr),
        Jp2kColorSpace::Rgb
    );
}

#[test]
fn raw_ycbcr_without_mct_preserves_requested_colorspace() {
    let header = test_header(false);
    assert_eq!(
        effective_output_colorspace(&header, Jp2kColorSpace::YCbCr),
        Jp2kColorSpace::YCbCr
    );
}

#[test]
fn owned_ycbcr_conversion_reuses_its_input_allocation() {
    let pixels = vec![100, 128, 130, 5, 0, 0];
    let allocation = pixels.as_ptr();
    let tile = interleaved_image_to_sample_buffer(DecodedInterleavedImage {
        width: 2,
        height: 1,
        colorspace: Jp2kColorSpace::YCbCr,
        pixels,
    })
    .unwrap();
    assert_eq!(tile.as_u8().unwrap(), &[103, 99, 100, 0, 140, 0]);
    assert_eq!(
        tile.as_u8().unwrap().as_ptr(),
        allocation,
        "owned pointwise conversion must not allocate a second full image"
    );
}

#[test]
fn fused_conversion_and_crop_matches_full_conversion_then_crop() {
    for colorspace in [Jp2kColorSpace::Rgb, Jp2kColorSpace::YCbCr] {
        let image = DecodedInterleavedImage {
            width: 7,
            height: 5,
            colorspace,
            pixels: (0..105).map(|i| ((i * 71 + 13) % 256) as u8).collect(),
        };
        for (width, height) in [(1, 1), (3, 4), (7, 2), (7, 5)] {
            let expected = crop_sample_buffer(
                interleaved_image_to_sample_buffer(image.clone()).unwrap(),
                width,
                height,
            )
            .unwrap();
            let actual =
                interleaved_image_to_cropped_sample_buffer(image.clone(), width, height).unwrap();
            assert_eq!(actual.as_u8(), expected.as_u8());
            assert_eq!((actual.width(), actual.height()), (width, height));
        }
        for (width, height) in [(0, 1), (1, 0), (8, 1), (1, 6)] {
            assert!(
                interleaved_image_to_cropped_sample_buffer(image.clone(), width, height).is_err()
            );
        }
    }
}

#[test]
fn crop_sample_buffer_trims_to_requested_bounds() {
    let buffer = CpuTile {
        width: 4,
        height: 3,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8((0..36).collect()),
    };

    let cropped = crop_sample_buffer(buffer, 2, 2).unwrap();
    assert_eq!(cropped.width, 2);
    assert_eq!(cropped.height, 2);
    assert_eq!(
        cropped.data.as_u8().unwrap(),
        &[0, 1, 2, 3, 4, 5, 12, 13, 14, 15, 16, 17]
    );
}

#[test]
fn interleaved_rgb_image_wraps_without_repacking() {
    let image = DecodedInterleavedImage {
        width: 2,
        height: 1,
        colorspace: Jp2kColorSpace::Rgb,
        pixels: vec![10, 20, 30, 40, 50, 60],
    };

    let buffer = interleaved_image_to_sample_buffer(image).unwrap();
    assert_eq!(buffer.data.as_u8().unwrap(), &[10, 20, 30, 40, 50, 60]);
}

#[test]
fn interleaved_ycbcr_image_converts_to_rgb() {
    let image = DecodedInterleavedImage {
        width: 1,
        height: 1,
        colorspace: Jp2kColorSpace::YCbCr,
        pixels: vec![100, 128, 128],
    };

    let buffer = interleaved_image_to_sample_buffer(image).unwrap();
    assert_eq!(buffer.data.as_u8().unwrap(), &[100, 100, 100]);
}

#[test]
fn interleaved_ycbcr_image_matches_openslide_4_0_1_rounding() {
    let image = DecodedInterleavedImage {
        width: 7,
        height: 1,
        colorspace: Jp2kColorSpace::YCbCr,
        pixels: vec![
            100, 128, 130, // positive R chroma rounds up
            100, 128, 126, // negative R chroma rounds down
            100, 130, 128, // positive B and negative G chroma
            100, 126, 128, // negative B and positive G chroma
            100, 0, 1, // combined fixed-point G rounding
            250, 255, 255, // upper clamp
            5, 0, 0, // lower clamp
        ],
    };

    let buffer = interleaved_image_to_sample_buffer(image).unwrap();
    assert_eq!(
        buffer.data.as_u8().unwrap(),
        &[
            103, 99, 100, 97, 101, 100, 100, 99, 104, 100, 101, 96, 0, 235, 0, 255, 116, 255, 0,
            140, 0,
        ]
    );
}

#[test]
fn interleaved_image_rejects_dimensions_that_overflow_the_rgb_buffer_size() {
    let err = interleaved_image_to_sample_buffer(DecodedInterleavedImage {
        width: u32::MAX,
        height: u32::MAX,
        colorspace: Jp2kColorSpace::Rgb,
        pixels: Vec::new(),
    })
    .unwrap_err();

    assert!(err.to_string().contains("image size overflow"));
}

// Independent two-stage crop used as a test oracle.
fn crop_sample_buffer(
    buffer: CpuTile,
    expected_width: u32,
    expected_height: u32,
) -> Result<CpuTile, WsiError> {
    if expected_width == 0 || expected_height == 0 {
        return Err(WsiError::Jp2k(
            "cropped JP2K dimensions must be non-zero".into(),
        ));
    }
    if expected_width > buffer.width || expected_height > buffer.height {
        return Err(WsiError::Jp2k(format!(
            "decoded JP2K buffer too small to crop: decoded {}x{}, requested {}x{}",
            buffer.width, buffer.height, expected_width, expected_height
        )));
    }
    if expected_width == buffer.width && expected_height == buffer.height {
        return Ok(buffer);
    }
    if buffer.layout != CpuTileLayout::Interleaved {
        return Err(WsiError::Jp2k(format!(
            "unsupported JP2K buffer layout for crop: {:?}",
            buffer.layout
        )));
    }

    let channels = buffer.channels as usize;
    let src_width = buffer.width as usize;
    let dst_width = expected_width as usize;
    let dst_height = expected_height as usize;

    let data = match buffer.data {
        CpuTileData::U8(samples) => {
            let mut cropped = Vec::with_capacity(dst_width * dst_height * channels);
            let src_row_stride = src_width * channels;
            let dst_row_width = dst_width * channels;
            for row in 0..dst_height {
                let start = row * src_row_stride;
                cropped.extend_from_slice(&samples[start..start + dst_row_width]);
            }
            CpuTileData::u8(cropped)
        }
        other => {
            return Err(WsiError::Jp2k(format!(
                "unsupported JP2K sample type for crop: {:?}",
                other.sample_type()
            )))
        }
    };

    Ok(CpuTile {
        width: expected_width,
        height: expected_height,
        channels: buffer.channels,
        color_space: buffer.color_space,
        layout: buffer.layout,
        data,
    })
}
