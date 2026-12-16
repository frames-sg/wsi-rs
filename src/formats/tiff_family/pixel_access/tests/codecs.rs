use super::*;

#[test]
fn compressed_tiff_rejects_short_decoded_payloads() {
    use std::io::Write;

    let pixels = [12, 34, 56];
    let mut deflate = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    deflate.write_all(&pixels).unwrap();
    let cases = [
        (Compression::Deflate, 8, deflate.finish().unwrap()),
        (
            Compression::Zstd,
            50000,
            zstd::stream::encode_all(pixels.as_slice(), 0).unwrap(),
        ),
        (
            Compression::Lzw,
            5,
            weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                .encode(&pixels)
                .unwrap(),
        ),
        // One literal run of the three samples.
        (Compression::PackBits, 32773, vec![2, 12, 34, 56]),
    ];
    for (compression, tag, data) in cases {
        let reader = build_tiled_encoded_reader(2, 1, 2, 1, &[data], compression, tag, 3, 2);
        let request = TileRequest::builder(0usize, 0usize, 0u32)
            .tile(0, 0)
            .build()
            .unwrap();
        assert!(
            reader.read_tile_cpu(&request).is_err(),
            "{compression:?} accepted half a tile"
        );
    }
}

#[test]
fn packbits_tiles_decode_to_their_samples() {
    // A 4x2 RGB tile: a replicate run for the first row's 12 equal samples,
    // a literal run for the second row, and a no-op header between them.
    let mut tile = vec![(-11_i8) as u8, 200, (-128_i8) as u8, 11];
    let second_row: Vec<u8> = (0..12).map(|value| value * 20).collect();
    tile.extend_from_slice(&second_row);
    let reader =
        build_tiled_encoded_reader(4, 2, 4, 2, &[tile], Compression::PackBits, 32773, 3, 2);
    let request = TileRequest::builder(0usize, 0usize, 0u32)
        .tile(0, 0)
        .build()
        .unwrap();
    let decoded = reader.read_tile_cpu(&request).unwrap();
    let mut expected = vec![200; 12];
    expected.extend_from_slice(&second_row);
    assert_eq!(decoded.as_u8().unwrap(), expected.as_slice());

    // A run cut off by the end of the payload is an error.
    let reader = build_tiled_encoded_reader(
        4,
        2,
        4,
        2,
        &[vec![(-11_i8) as u8, 200, 11, 1, 2]],
        Compression::PackBits,
        32773,
        3,
        2,
    );
    assert!(reader.read_tile_cpu(&request).is_err());
}

fn jpeg_sof(ids: [u8; 3], sampling: [(u8, u8); 3]) -> Vec<u8> {
    let mut jpeg = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x01, 0x00, 0x01, 0x03,
    ];
    for idx in 0..3 {
        jpeg.push(ids[idx]);
        jpeg.push((sampling[idx].0 << 4) | sampling[idx].1);
        jpeg.push(0);
    }
    jpeg
}

#[test]
fn jpeg_rgb_component_ids_zero_one_two_follow_tiff_photometric() {
    let jpeg = jpeg_sof([0, 1, 2], [(1, 1), (1, 1), (1, 1)]);

    assert_eq!(
        jpeg_bitstream_color_hint(&jpeg, None),
        JpegBitstreamColorHint::RgbComponentIds012
    );
    assert_eq!(
        tiff_jpeg_color_transform(2, 3, jpeg_bitstream_color_hint(&jpeg, None)),
        J2kColorTransform::ForceRgb
    );
    assert_eq!(
        tiff_jpeg_color_transform(6, 3, jpeg_bitstream_color_hint(&jpeg, None)),
        J2kColorTransform::ForceYCbCr
    );
}

#[test]
fn jpeg_rgb_component_ids_ascii_force_rgb() {
    let jpeg = jpeg_sof(*b"RGB", [(1, 1), (1, 1), (1, 1)]);

    assert_eq!(
        jpeg_bitstream_color_hint(&jpeg, None),
        JpegBitstreamColorHint::Rgb
    );
    assert_eq!(
        tiff_jpeg_color_transform(6, 3, jpeg_bitstream_color_hint(&jpeg, None)),
        J2kColorTransform::ForceRgb
    );
}

#[test]
fn jpeg_rgb_tiff_with_actual_chroma_subsampling_uses_ycbcr_hint() {
    let jpeg = jpeg_sof([1, 2, 3], [(2, 2), (1, 1), (1, 1)]);

    assert_eq!(
        jpeg_bitstream_color_hint(&jpeg, None),
        JpegBitstreamColorHint::YCbCr
    );
    assert_eq!(
        tiff_jpeg_color_transform(2, 3, jpeg_bitstream_color_hint(&jpeg, None)),
        J2kColorTransform::ForceYCbCr
    );
}

#[test]
fn jpeg_unknown_bitstream_falls_back_to_tiff_photometric() {
    assert_eq!(
        tiff_jpeg_color_transform(2, 3, JpegBitstreamColorHint::Unknown),
        J2kColorTransform::ForceRgb
    );
    assert_eq!(
        tiff_jpeg_color_transform(6, 3, JpegBitstreamColorHint::Unknown),
        J2kColorTransform::ForceYCbCr
    );
}

#[test]
fn jpeg_unknown_encoded_photometric_follows_tiff_photometric() {
    assert_eq!(
        tiff_jpeg_encoded_photometric_interpretation(2, 3, JpegBitstreamColorHint::Unknown)
            .unwrap(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    assert_eq!(
        tiff_jpeg_encoded_photometric_interpretation(6, 3, JpegBitstreamColorHint::Unknown)
            .unwrap(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
    assert_eq!(
        tiff_jpeg_encoded_photometric_interpretation(2, 3, JpegBitstreamColorHint::YCbCr).unwrap(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
}

#[test]
fn grayscale_jpeg_photometric_follows_tiff_min_is_white() {
    let gray = |photometric| {
        tiff_jpeg_encoded_photometric_interpretation(
            photometric,
            1,
            JpegBitstreamColorHint::Unknown,
        )
        .unwrap()
    };
    assert_eq!(gray(0), EncodedTilePhotometricInterpretation::Monochrome1);
    assert_eq!(gray(1), EncodedTilePhotometricInterpretation::Monochrome2);
}

// ── FullDecodeCache tests ─────────────────────────────────────

#[test]
fn raw_compressed_tile_returns_standalone_tiled_jpeg_byte_identical() {
    let jpeg = encode_solid_rgb_jpeg(8, 8, [200, 10, 30]);
    let reader = build_tiled_jpeg_reader(8, 8, 8, 8, std::slice::from_ref(&jpeg));

    let raw = reader
        .read_raw_compressed_tile(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();

    assert_eq!(raw.compression(), Compression::Jpeg);
    assert_eq!((raw.width(), raw.height()), (8, 8));
    assert_eq!(raw.bits_allocated(), 8);
    assert_eq!(raw.samples_per_pixel(), 3);
    assert_eq!(raw.data(), jpeg);
}

#[test]
fn raw_compressed_rgb_tiff_uses_container_hint_for_ambiguous_jpeg() {
    let pixels = [90, 40, 210].repeat(8 * 8);
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new(&mut jpeg, 95);
    encoder.set_sampling_factor(JpegSamplingFactor::R_4_4_4);
    encoder.encode(&pixels, 8, 8, JpegColorType::Rgb).unwrap();
    assert_eq!(
        jpeg_bitstream_color_hint(&jpeg, None),
        JpegBitstreamColorHint::RgbComponentIds012
    );
    let reader = build_tiled_encoded_reader(
        8,
        8,
        8,
        8,
        std::slice::from_ref(&jpeg),
        Compression::Jpeg,
        7,
        3,
        2,
    );

    let raw = reader
        .read_raw_compressed_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0))
        .unwrap();

    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    assert_eq!(raw.data(), jpeg);
}

#[test]
fn standalone_jpeg_frame_owned_keeps_allocation_when_tables_are_embedded() {
    let jpeg = encode_solid_rgb_jpeg(8, 8, [90, 40, 210]);
    let input_ptr = jpeg.as_ptr();

    let (frame, info) = standalone_jpeg_frame_owned(jpeg, None).unwrap();

    assert_eq!(frame.as_ptr(), input_ptr);
    assert_eq!((info.width, info.height), (8, 8));
    assert_eq!(info.bits_allocated, 8);
    assert_eq!(info.samples_per_pixel, 3);
}

#[test]
fn raw_compressed_tile_rebuilds_tiled_jpeg_with_jpeg_tables_without_reencoding_entropy() {
    let jpeg = encode_solid_rgb_jpeg(8, 8, [40, 180, 90]);
    let (abbreviated_tile, jpeg_tables) = split_test_jpeg_tables(&jpeg);
    let reader = build_tiled_jpeg_reader_with_tables(
        8,
        8,
        8,
        8,
        std::slice::from_ref(&abbreviated_tile),
        jpeg_tables,
    );

    let raw = reader
        .read_raw_compressed_tile(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();

    assert_eq!(raw.compression(), Compression::Jpeg);
    assert_eq!((raw.width(), raw.height()), (8, 8));
    assert!(raw.data().len() > abbreviated_tile.len());
    assert!(raw.data().windows(2).any(|bytes| bytes == [0xFF, 0xDB]));
    assert!(raw.data().windows(2).any(|bytes| bytes == [0xFF, 0xC4]));
    assert!(raw.data().ends_with(&[0xFF, 0xD9]));
    assert!(raw
        .data()
        .windows(abbreviated_tile.len().saturating_sub(2))
        .any(|window| window == &abbreviated_tile[2..]));
}

#[test]
fn raw_compressed_tile_returns_tiled_jp2k_rgb_byte_identical() {
    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let expected = load_fixture_rgb(include_bytes!(
        "../../../../../tests/fixtures/jp2k/rgb_nomct.ppm"
    ));
    let reader = build_tiled_encoded_reader(
        expected.width(),
        expected.height(),
        expected.width(),
        expected.height(),
        std::slice::from_ref(&codestream),
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );

    let raw = reader
        .read_raw_compressed_tile(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();

    assert_eq!(raw.compression(), Compression::Jp2kRgb);
    assert_eq!(
        (raw.width(), raw.height()),
        (expected.width(), expected.height())
    );
    assert_eq!(raw.bits_allocated(), 8);
    assert_eq!(raw.samples_per_pixel(), 3);
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    assert_eq!(raw.data(), codestream);
}

#[test]
fn raw_compressed_tile_returns_standalone_ndpi_restart_jpeg() {
    let (reader, _) = build_test_ndpi_reader_for_strip_cache(128, 16, 1);

    let raw = reader
        .read_raw_compressed_tile(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();

    assert_eq!(raw.compression(), Compression::Jpeg);
    assert_eq!((raw.width(), raw.height()), (128, 16));
    assert_eq!(raw.bits_allocated(), 8);
    assert_eq!(raw.samples_per_pixel(), 3);
    assert!(raw.data().starts_with(&[0xFF, 0xD8]));
    assert!(raw.data().ends_with(&[0xFF, 0xD9]));
    assert!(raw.data().windows(2).any(|bytes| bytes == [0xFF, 0xC0]));
    assert!(raw.data().windows(2).any(|bytes| bytes == [0xFF, 0xDA]));

    let decoded = decode_jpeg_rgb_with_size_override(
        raw.data(),
        None,
        raw.width(),
        raw.height(),
        None,
        None,
        J2kColorTransform::Auto,
    )
    .expect("decode raw NDPI JPEG tile");
    assert_eq!((decoded.width, decoded.height), (128, 16));
}

#[test]
fn raw_compressed_tile_crops_ndpi_levels_whose_restart_segments_cross_rows() {
    let (reader, _) = build_test_ndpi_reader_for_strip_cache(130, 16, 2);

    for (col, width) in [(0, 128), (1, 2)] {
        let req = TileRequest::new(0usize, 0usize, 1u32, col, 0);
        let err = ndpi_restart_raw_error(&reader, &req);
        assert!(
            err.to_string().contains("align to image rows"),
            "unexpected error: {err}"
        );

        // The restart interval cannot stand for the tile, so the raw tile is
        // cropped losslessly out of the level JPEG its location reports.
        let raw = reader.read_raw_compressed_tile(&req).unwrap();
        assert_eq!(raw.compression(), Compression::Jpeg);
        assert_eq!((raw.width(), raw.height()), (width, 16));
        assert_eq!(raw.tile_region(), PixelRect::new(0, 0, width, 16));
        let decoded = decode_raw_ndpi_tile(&raw);
        assert!(decoded.iter().all(|&sample| sample < 16), "black fixture");
    }
}

#[test]
fn empty_rgb_tile_rejects_overflowing_dimensions() {
    let err = match zero_rgb_interleaved_u8_tile(u32::MAX, u32::MAX) {
        Ok(_) => panic!("overflowing empty RGB tile should be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("length overflow"),
        "unexpected error: {err}"
    );
}

#[test]
fn empty_rgb_tile_rejects_dimensions_above_the_decoded_image_cap() {
    let err = zero_rgb_interleaved_u8_tile(8192, 8192).unwrap_err();
    assert!(
        err.to_string().contains("byte safety limit"),
        "unexpected error: {err}"
    );
}

#[test]
fn tile_codec_kind_classifies_tiff_jpeg_and_jp2k_sources() {
    let jpeg_tiles = [encode_solid_rgb_jpeg(8, 8, [200, 10, 10])];
    let jpeg_reader = build_tiled_jpeg_reader(8, 8, 8, 8, &jpeg_tiles);
    let req = TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 0u32.into(),
        plane: PlaneSelection::default().into(),
        col: 0,
        row: 0,
    };
    assert_eq!(jpeg_reader.tile_codec_kind(&req), TileCodecKind::Jpeg);

    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let expected = load_fixture_rgb(include_bytes!(
        "../../../../../tests/fixtures/jp2k/rgb_nomct.ppm"
    ));
    let jp2k_reader = build_tiled_encoded_reader(
        expected.width(),
        expected.height(),
        expected.width(),
        expected.height(),
        &[codestream],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    assert_eq!(jp2k_reader.tile_codec_kind(&req), TileCodecKind::Jp2k);
}

#[test]
fn jpegxr_tiff_reads_exact_pixels_and_crops_edge_tiles() {
    let encoded = include_bytes!("../../../../../tests/fixtures/jxr/rgb.jxr").to_vec();
    let expected =
        image::load_from_memory(include_bytes!("../../../../../tests/fixtures/jxr/rgb.ppm"))
            .unwrap()
            .into_rgb8();
    let file = build_tiled_encoded_tiff(19, 16, 16, 16, &[encoded.clone(), encoded], 22610, 3, 2);
    let slide = crate::Slide::open(file.path()).unwrap();
    let requests = [
        TileRequest::new(0usize, 0usize, 0, 0, 0),
        TileRequest::new(0usize, 0usize, 0, 1, 0),
    ];
    let tiles = slide.read_tiles(&requests).expect("JPEG XR TIFF batch");
    assert_eq!(tiles.len(), 2);
    assert_eq!(tiles[0].data.as_u8(), Some(expected.as_raw().as_slice()));
    let edge = image::imageops::crop_imm(&expected, 0, 0, 3, 16).to_image();
    assert_eq!((tiles[1].width, tiles[1].height), (3, 16));
    assert_eq!(tiles[1].data.as_u8(), Some(edge.as_raw().as_slice()));
}
