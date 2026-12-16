use super::*;

#[test]
fn decode_empty_data_fails() {
    let result = decode_jpeg_rgb(&[], None, 0, 0);
    assert!(result.is_err());
}

#[test]
fn jpeg_jobs_preserve_codec_errors_for_every_resize_path() {
    for force_dimensions in [false, true] {
        for requested_size in [None, Some((4, 4)), Some((3, 5))] {
            let job = JpegDecodeJob {
                data: Cow::Borrowed(&[]),
                tables: None,
                expected_width: 8,
                expected_height: 8,
                color_transform: J2kColorTransform::Auto,
                force_dimensions,
                requested_size,
            };
            let error = decode_one_jpeg_job(&job).unwrap_err();
            assert!(
                matches!(&error, WsiError::Codec { codec: "jpeg", source }
                    if source.downcast_ref::<WsiError>().is_some_and(|error|
                        matches!(error, WsiError::Jpeg(_)))),
                "{force_dimensions:?}, {requested_size:?}: {error:?}"
            );
        }
    }
}

/// `jpeg` with `junk` between its last MCU and its EOI marker.
fn with_bytes_before_eoi(jpeg: &[u8], junk: &[u8]) -> Vec<u8> {
    assert_eq!(jpeg[jpeg.len() - 2..], [0xFF, 0xD9], "ends with EOI");
    let mut damaged = jpeg[..jpeg.len() - 2].to_vec();
    damaged.extend_from_slice(junk);
    damaged.extend_from_slice(&[0xFF, 0xD9]);
    damaged
}

#[test]
fn slide_jpegs_with_bytes_after_the_last_mcu_decode_as_libjpeg_turbo_reads_them() {
    let img = image::RgbImage::from_fn(32, 24, |x, y| {
        image::Rgb([(x * 7) as u8, (y * 9) as u8, ((x ^ y) * 13) as u8])
    });
    let clean = encode_test_jpeg(&img);
    let damaged = with_bytes_before_eoi(&clean, &[0x12, 0x34, 0x56]);
    // j2k-jpeg's default, strict policy refuses it.
    assert!(matches!(
        J2kJpegDecoder::new(&damaged)
            .unwrap()
            .decode_request(j2k_jpeg::DecodeRequest::full(J2kPixelFormat::Rgb8)),
        Err(j2k_jpeg::JpegError::RecoveryRequired {
            warning: j2k_jpeg::Warning::ExtraneousData { bytes: 3, .. }
        })
    ));

    // The tile fast path, the owned-output path (a container size smaller
    // than the frame), the DCT-scaled path and the batch path all decode it
    // to the clean image's pixels.
    let expected = decode_jpeg_rgb(&clean, None, 32, 24).unwrap();
    assert_eq!(
        decode_jpeg_rgb(&damaged, None, 32, 24).unwrap().pixels,
        expected.pixels
    );
    assert_eq!(
        decode_jpeg_rgb(&damaged, None, 16, 24).unwrap().pixels,
        decode_jpeg_rgb(&clean, None, 16, 24).unwrap().pixels
    );
    let half = |data: &[u8]| {
        decode_jpeg_rgb_downscaled_with_size_override(
            data,
            32,
            24,
            J2kDownscale::Half,
            J2kColorTransform::Auto,
        )
        .unwrap()
        .pixels
    };
    assert_eq!(half(&damaged), half(&clean));
    let jobs = [
        JpegDecodeJob::with_expected(&damaged, 32, 24),
        JpegDecodeJob::with_expected(&clean, 32, 24),
    ];
    let batch = try_decode_batch_jpeg_with_j2k(&jobs).expect("the batch decodes as one");
    for tile in batch {
        assert_eq!(tile.unwrap().as_u8().unwrap(), expected.pixels.as_slice());
    }
}

#[test]
fn slide_jpegs_with_a_frame_marker_in_place_of_eoi_stay_errors() {
    let img = image::RgbImage::from_pixel(16, 16, image::Rgb([10, 20, 30]));
    let clean = encode_test_jpeg(&img);
    // A SOF0 marker where EOI belongs is malformed under either policy.
    let mut damaged = clean[..clean.len() - 2].to_vec();
    damaged.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x02, 0xFF, 0xD9]);
    assert!(decode_jpeg_rgb(&damaged, None, 16, 16).is_err());
    assert!(decode_standalone_jpeg(&damaged).is_err());
}

#[test]
fn ff_fill_before_eoi_is_not_damage() {
    let image = image::RgbImage::from_fn(16, 16, |x, y| {
        image::Rgb([(x * 15) as u8, (y * 15) as u8, 128])
    });
    let jpeg = encode_test_jpeg(&image);
    let whole = decode_jpeg_rgb(&jpeg, None, 16, 16).unwrap();

    // 0xFF fill before a marker is legal (T.81 B.1.1.2), so strict decoding
    // accepts it and nothing is recovered.
    let filled = with_bytes_before_eoi(&jpeg, &[0xFF, 0xFF, 0xFF]);
    let (_, outcome) = J2kJpegDecoder::new(&filled)
        .unwrap()
        .decode_request(j2k_jpeg::DecodeRequest::full(J2kPixelFormat::Rgb8))
        .unwrap();
    assert!(!outcome.recovered);
    let decoded = decode_jpeg_rgb(&filled, None, 16, 16).unwrap();
    assert_eq!(decoded.pixels, whole.pixels);
}
