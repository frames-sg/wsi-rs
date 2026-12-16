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

#[test]
fn data_after_the_last_mcu_is_refused_and_ff_fill_is_accepted() {
    let image = image::RgbImage::from_fn(16, 16, |x, y| {
        image::Rgb([(x * 15) as u8, (y * 15) as u8, 128])
    });
    let jpeg = encode_test_jpeg(&image);
    let (scan, eoi) = jpeg.split_at(jpeg.len() - 2);
    assert_eq!(eoi, [0xFF, 0xD9]);
    let whole = decode_jpeg_rgb(&jpeg, None, 16, 16).unwrap();

    // Entropy-coded data running past the last MCU means a damaged stream.
    // Decoding is strict: its pixels are not handed on.
    let damaged = [scan, &[0x12, 0x34, 0x56, 0x78, 0x9A], eoi].concat();
    let Err(error) = decode_jpeg_rgb(&damaged, None, 16, 16) else {
        panic!("a JPEG with data after its last MCU decoded");
    };
    assert!(
        matches!(&error, WsiError::Jpeg(reason)
            if reason.contains("5 extraneous bytes after the last MCU before marker FFD9")),
        "{error:?}"
    );

    // 0xFF fill before a marker is legal (T.81 B.1.1.2).
    let filled = [scan, &[0xFF, 0xFF, 0xFF], eoi].concat();
    let decoded = decode_jpeg_rgb(&filled, None, 16, 16).unwrap();
    assert_eq!(decoded.pixels, whole.pixels);
}
