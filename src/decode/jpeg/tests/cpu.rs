use super::*;

#[test]
fn region_decode_matches_full_decode_for_unaligned_color_and_grayscale_windows() {
    let (width, height) = (39_u32, 31_u32);
    let pixels = (0..width * height)
        .flat_map(|index| {
            let x = index % width;
            let y = index / width;
            [
                (x * 17 + y * 3) as u8,
                (x * 5 + y * 19) as u8,
                (x * 11 + y * 7) as u8,
            ]
        })
        .collect::<Vec<_>>();
    let jpeg = j2k_jpeg::encode_jpeg_baseline(
        j2k_jpeg::JpegSamples::Rgb8 {
            data: &pixels,
            width,
            height,
        },
        j2k_jpeg::JpegEncodeOptions {
            quality: 91,
            subsampling: j2k_jpeg::JpegSubsampling::Ybr420,
            restart_interval: None,
            backend: j2k_jpeg::JpegBackend::Cpu,
        },
    )
    .unwrap()
    .data;
    let mut gray_jpeg = Vec::new();
    let gray = pixels
        .as_chunks::<3>()
        .0
        .iter()
        .map(|rgb| rgb[0])
        .collect::<Vec<_>>();
    JpegEncoder::new(&mut gray_jpeg, 91)
        .encode(&gray, width as u16, height as u16, JpegColorType::Luma)
        .unwrap();
    let region = j2k_jpeg::Rect {
        x: 3,
        y: 5,
        w: 17,
        h: 13,
    };
    for source in [&jpeg, &gray_jpeg] {
        let full = decode_jpeg_rgb(source, None, width, height).unwrap();
        let decoded = decode_jpeg_rgb_region(source, width, height, region).unwrap();
        let mut expected = Vec::new();
        for row in region.y..region.y + region.h {
            let start = ((row * width + region.x) * 3) as usize;
            expected.extend_from_slice(&full.pixels[start..start + region.w as usize * 3]);
        }
        assert_eq!((decoded.width, decoded.height), (region.w, region.h));
        assert_eq!(decoded.as_u8().unwrap(), expected);
    }
}

#[test]
fn repeated_color_overrides_match_explicit_codec_decodes() {
    let mut rgb = image::RgbImage::new(16, 16);
    for (idx, pixel) in rgb.pixels_mut().enumerate() {
        *pixel = image::Rgb([idx as u8, 90, 210]);
    }
    let data = encode_test_jpeg(&rgb);
    let mut forced = Vec::new();
    for transform in [
        J2kColorTransform::ForceRgb,
        J2kColorTransform::ForceYCbCr,
        J2kColorTransform::Auto,
        J2kColorTransform::ForceRgb,
        J2kColorTransform::ForceYCbCr,
    ] {
        let view = j2k_jpeg::JpegView::parse_with_options(
            &data,
            j2k_jpeg::DecodeOptions::default().with_color_transform(transform),
        )
        .unwrap();
        let expected = j2k_jpeg::Decoder::from_view(view)
            .unwrap()
            .decode_request(j2k_jpeg::DecodeRequest::full(j2k_jpeg::PixelFormat::Rgb8))
            .unwrap()
            .0;
        let actual = decode_jpeg_rgb_with_color_transform(&data, None, 16, 16, transform).unwrap();
        assert_eq!(actual.pixels, expected);
        forced.push(actual.pixels);
    }
    assert_ne!(
        forced[0], forced[1],
        "the fixture must distinguish RGB from YCbCr interpretation"
    );
}

#[test]
fn standalone_jpeg_decodes_at_the_size_its_header_declares() {
    let mut rgb = image::RgbImage::new(12, 6);
    for (idx, pixel) in rgb.pixels_mut().enumerate() {
        *pixel = image::Rgb([idx as u8 * 3, 120, 40]);
    }
    let data = encode_test_jpeg(&rgb);

    let tile = decode_standalone_jpeg(&data).unwrap();

    assert_eq!((tile.width, tile.height, tile.channels), (12, 6, 3));
    assert_eq!(tile.color_space, ColorSpace::Rgb);
    let expected =
        decode_jpeg_rgb_with_color_transform(&data, None, 12, 6, J2kColorTransform::Auto).unwrap();
    assert_eq!(tile.as_u8(), Some(expected.pixels.as_slice()));
}

#[test]
fn expected_size_hints_preserve_rgb_and_grayscale_edge_crops() {
    let rgb = image::RgbImage::from_fn(8, 8, |x, y| {
        image::Rgb([(x * 29) as u8, (y * 31) as u8, 160])
    });
    let gray = (0..64).map(|value| value * 4).collect::<Vec<u8>>();
    let mut grayscale_jpeg = Vec::new();
    JpegEncoder::new(&mut grayscale_jpeg, 90)
        .encode(&gray, 8, 8, JpegColorType::Luma)
        .unwrap();
    for data in [encode_test_jpeg(&rgb), grayscale_jpeg] {
        let decoded = decode_jpeg_rgb(&data, None, 0, 0).unwrap();
        let decoded = image::RgbImage::from_raw(8, 8, decoded.pixels).unwrap();
        for (width, height) in [(8, 8), (4, 4), (16, 16), (4, 16), (16, 4)] {
            let actual = decode_jpeg_rgb(&data, None, width, height).unwrap();
            let expected =
                image::imageops::crop_imm(&decoded, 0, 0, width.min(8), height.min(8)).to_image();
            assert_eq!((actual.width, actual.height), expected.dimensions());
            assert_eq!(actual.pixels, expected.into_raw());
        }
    }
}

#[test]
fn baseline_jpeg_and_split_tables_preserve_reference_pixels_exactly() {
    let jpeg_data = include_bytes!("../../../../tests/fixtures/jpeg/baseline_420_16x16.jpg");
    let expected = image::load_from_memory_with_format(
        include_bytes!("../../../../tests/fixtures/jpeg/baseline_420_16x16.ppm"),
        image::ImageFormat::Pnm,
    )
    .unwrap()
    .to_rgb8();
    let sos = jpeg_data
        .windows(2)
        .position(|marker| marker == [0xff, 0xda])
        .unwrap();
    let full = decode_jpeg_rgb(jpeg_data, None, 16, 16).unwrap();
    assert_eq!(full.pixels, *expected.as_raw());

    let sos_len = usize::from(u16::from_be_bytes([jpeg_data[sos + 2], jpeg_data[sos + 3]]));
    for split in [sos, sos + 2 + sos_len] {
        let mut tables = jpeg_data[..split].to_vec();
        tables.extend_from_slice(&[0xff, 0xd9]);
        let mut tile = vec![0xff, 0xd8];
        tile.extend_from_slice(&jpeg_data[split..]);

        let decoded = decode_jpeg_rgb(&tile, Some(&tables), 16, 16).unwrap();
        assert_eq!((decoded.width, decoded.height), expected.dimensions());
        assert_eq!(decoded.pixels, *expected.as_raw());
    }

    let scaled_reference = image::load_from_memory_with_format(
        include_bytes!("../../../../tests/fixtures/jpeg/baseline_420_16x16.r2.ppm"),
        image::ImageFormat::Pnm,
    )
    .unwrap()
    .to_rgb8();
    let scaled = try_decode_jpeg_rgb_scaled(ScaledJpegDecode {
        data: jpeg_data,
        tables: None,
        expected_width: 16,
        expected_height: 16,
        requested_width: 4,
        requested_height: 4,
        force_dimensions: false,
        color_transform: J2kColorTransform::Auto,
    })
    .unwrap()
    .expect("baseline JPEG supports reduced IDCT");
    assert_eq!((scaled.width, scaled.height), scaled_reference.dimensions());
    assert_eq!(scaled.pixels, *scaled_reference.as_raw());
}

#[test]
fn progressive_jpeg_preserves_reference_pixels_at_full_and_reduced_sizes() {
    let jpeg_data = include_bytes!("../../../../tests/fixtures/jpeg/progressive_8x8.jpg");
    let reference = image::load_from_memory_with_format(
        include_bytes!("../../../../tests/fixtures/jpeg/progressive_8x8.ppm"),
        image::ImageFormat::Pnm,
    )
    .unwrap()
    .to_rgb8();
    for (width, height) in [(8, 8), (4, 4), (3, 5)] {
        let decoded = decode_jpeg_rgb_with_size_override(
            jpeg_data,
            None,
            8,
            8,
            Some(width),
            Some(height),
            J2kColorTransform::Auto,
        )
        .unwrap();
        let expected = if (width, height) == (4, 4) {
            image::load_from_memory_with_format(
                include_bytes!("../../../../tests/fixtures/jpeg/progressive_8x8.r1.ppm"),
                image::ImageFormat::Pnm,
            )
            .unwrap()
            .to_rgb8()
        } else {
            image::RgbImage::from_fn(width, height, |x, y| {
                *reference.get_pixel(
                    x * reference.width() / width,
                    y * reference.height() / height,
                )
            })
        };
        assert_eq!((decoded.width, decoded.height), expected.dimensions());
        assert_eq!(decoded.pixels, *expected.as_raw());
    }

    let full = decode_jpeg_rgb(jpeg_data, None, 8, 8).unwrap();
    let region = j2k_jpeg::Rect {
        x: 1,
        y: 2,
        w: 5,
        h: 4,
    };
    let decoded = decode_jpeg_rgb_region(jpeg_data, 8, 8, region).unwrap();
    let mut expected = Vec::new();
    for row in region.y..region.y + region.h {
        let start = ((row * full.width + region.x) * 3) as usize;
        expected.extend_from_slice(&full.pixels[start..start + region.w as usize * 3]);
    }
    assert_eq!(decoded.as_u8().unwrap(), expected);
}

#[test]
fn non_power_of_two_requested_sizes_use_full_decode_resize_in_both_entry_points() {
    let mut rgb = image::RgbImage::new(8, 8);
    for (index, pixel) in rgb.pixels_mut().enumerate() {
        *pixel = image::Rgb([index as u8, (index * 3) as u8, (index * 7) as u8]);
    }
    let jpeg_data = encode_test_jpeg(&rgb);
    let full = decode_jpeg_rgb(&jpeg_data, None, 8, 8).unwrap();
    let mut expected = Vec::with_capacity(3 * 5 * 3);
    for y in 0..5 {
        let src_y = y * full.height as usize / 5;
        for x in 0..3 {
            let src_x = x * full.width as usize / 3;
            let offset = (src_y * full.width as usize + src_x) * 3;
            expected.extend_from_slice(&full.pixels[offset..offset + 3]);
        }
    }

    let override_decode = decode_jpeg_rgb_with_size_override(
        &jpeg_data,
        None,
        8,
        8,
        Some(3),
        Some(5),
        J2kColorTransform::Auto,
    )
    .unwrap();
    assert_eq!((override_decode.width, override_decode.height), (3, 5));
    assert_eq!(override_decode.pixels, expected);

    let job_decode = decode_one_jpeg_job(&JpegDecodeJob {
        data: Cow::Borrowed(&jpeg_data),
        tables: None,
        expected_width: 8,
        expected_height: 8,
        color_transform: J2kColorTransform::Auto,
        force_dimensions: false,
        requested_size: Some((3, 5)),
    })
    .unwrap();
    assert_eq!((job_decode.width, job_decode.height), (3, 5));
    assert_eq!(job_decode.data.as_u8().unwrap(), expected);
}

#[test]
fn downscaled_size_override_keeps_partial_mcus_like_libjpeg() {
    // NDPI edge strips force a SOF size that ends mid-MCU. libjpeg's scaled
    // output keeps ceil(dim / denominator) samples, and for 4:4:4 each block
    // scales independently, so the result is a crop of the aligned decode.
    let rgb = image::RgbImage::from_fn(24, 16, |x, y| {
        image::Rgb([(x * 10) as u8, (y * 15) as u8, ((x ^ y) * 9) as u8])
    });
    let mut data = Vec::new();
    let mut encoder = JpegEncoder::new(&mut data, 90);
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    encoder
        .encode(rgb.as_raw(), 24, 16, JpegColorType::Rgb)
        .unwrap();

    let aligned = decode_jpeg_rgb_downscaled_with_size_override(
        &data,
        24,
        16,
        J2kDownscale::Half,
        J2kColorTransform::Auto,
    )
    .unwrap();
    let partial = decode_jpeg_rgb_downscaled_with_size_override(
        &data,
        21,
        13,
        J2kDownscale::Half,
        J2kColorTransform::Auto,
    )
    .unwrap();

    assert_eq!((aligned.width, aligned.height), (12, 8));
    assert_eq!((partial.width, partial.height), (11, 7));
    let cropped: Vec<u8> = aligned
        .pixels
        .as_chunks::<{ 12 * 3 }>()
        .0
        .iter()
        .take(7)
        .flat_map(|row| row[..11 * 3].iter().copied())
        .collect();
    assert_eq!(partial.pixels, cropped);
}

#[test]
fn downscaled_size_override_rejects_non_u16_dimensions() {
    let data = encode_test_jpeg(&image::RgbImage::new(8, 8));
    for (width, height) in [(0, 8), (8, 0), (70_000, 8)] {
        assert!(decode_jpeg_rgb_downscaled_with_size_override(
            &data,
            width,
            height,
            J2kDownscale::Half,
            J2kColorTransform::Auto,
        )
        .is_err());
    }
}
