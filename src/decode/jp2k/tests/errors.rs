use super::*;

#[test]
fn decode_jp2k_rejects_empty_data() {
    let result = decode_jp2k_to_sample_buffer(&[], 8, 8, Jp2kColorSpace::Rgb);
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(msg.contains("empty"), "unexpected error: {msg}");
}

#[test]
fn decode_jp2k_rejects_invalid_data() {
    let result = decode_jp2k_to_sample_buffer(&[0xFF; 100], 8, 8, Jp2kColorSpace::Rgb);
    assert!(result.is_err());
}

#[test]
fn decode_jp2k_rejects_truncated_stream() {
    let mut buf = vec![0xFF, 0x4F, 0xFF, 0x51];
    buf.extend_from_slice(&[0x00; 50]);
    let result = decode_jp2k_to_sample_buffer(&buf, 8, 8, Jp2kColorSpace::Rgb);
    assert!(result.is_err());
}

#[test]
fn rgb_output_rejects_dimension_arithmetic_overflow() {
    let error = super::super::output::sample_buffer_from_rgb8_bytes(
        Vec::new(),
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        Jp2kColorSpace::Rgb,
    )
    .unwrap_err();
    assert!(error.to_string().contains("size overflow"));
}

#[test]
fn rgb_output_at_the_decoded_size_is_the_decoded_buffer_even_when_empty() {
    use super::super::output::sample_buffer_from_rgb8_bytes;

    let pixels = vec![1, 2, 3, 4, 5, 6];
    let allocation = pixels.as_ptr();
    let tile =
        sample_buffer_from_rgb8_bytes(pixels, 2, 1, 2, 1, Jp2kColorSpace::Rgb).expect("RGB tile");
    assert_eq!((tile.width(), tile.height()), (2, 1));
    assert_eq!(tile.as_u8().unwrap(), &[1, 2, 3, 4, 5, 6]);
    assert_eq!(tile.as_u8().unwrap().as_ptr(), allocation);

    let error = sample_buffer_from_rgb8_bytes(vec![0; 5], 2, 1, 2, 1, Jp2kColorSpace::Rgb)
        .expect_err("short buffer");
    assert_eq!(
        error.to_string(),
        "JPEG2000 decode error: unexpected decoded JP2K buffer length: expected 6, found 5"
    );

    // An empty RGB image comes back as decoded. A color conversion or a crop
    // to nothing is refused.
    let empty = sample_buffer_from_rgb8_bytes(Vec::new(), 0, 4, 0, 4, Jp2kColorSpace::Rgb)
        .expect("empty RGB tile");
    assert_eq!((empty.width(), empty.height()), (0, 4));
    for (pixels, width, colorspace) in [
        (Vec::new(), 0, Jp2kColorSpace::YCbCr),
        (vec![0; 12], 1, Jp2kColorSpace::Rgb),
    ] {
        let error = sample_buffer_from_rgb8_bytes(pixels, width, 4, 0, 4, colorspace)
            .expect_err("empty output through the crop");
        assert!(error.to_string().contains("must be non-zero"), "{error}");
    }
}
