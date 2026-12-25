use super::super::*;
use super::fixtures::*;

#[test]
fn ndpi_cpu_tile_falls_back_to_full_decode_for_each_unlocatable_segment() {
    let colors = [[240, 20, 20], [20, 220, 20], [20, 20, 230], [220, 220, 30]];
    for (mode, (col, row), restart_error) in [
        (
            TestMcuStartsMode::InvalidFileAbsolute,
            (0, 0),
            "exceeds strip byte count",
        ),
        (
            TestMcuStartsMode::Truncated,
            (1, 1),
            "NDPI MCU-starts index 3 out of range (len=3)",
        ),
        (
            TestMcuStartsMode::NotIncreasing,
            (0, 0),
            "NDPI MCU-starts table is not strictly increasing at index 0",
        ),
    ] {
        let (file, jpeg_header, strip_byte_count, strip_offset) =
            build_ndpi_scan_data_tiff_from_blobs_with_mcu_mode_and_offset(
                128, 16, &colors, false, mode,
            );
        let container = Arc::new(TiffContainer::open(file.path()).unwrap());
        let ifd_id = *container.top_ifds().first().unwrap();
        let layout = build_test_ndpi_layout_from_header_with_strip_offset(
            TestNdpiJpegLayout {
                ifd_id,
                dimensions: (128, 16),
                virtual_tile: (64, 8),
                tile_grid: (2, 2),
                jpeg_header,
                strip_byte_count,
            },
            strip_offset,
        );
        let reader = TiffPixelReader::new(container, layout);
        let req = TileRequest::new(0usize, 0usize, 0u32, col, row);

        let restart_err = ndpi_restart_raw_error(&reader, &req);
        assert!(
            restart_err.to_string().contains(restart_error),
            "unexpected restart error: {restart_err}"
        );

        let tile = reader
            .read_tile_cpu(&req)
            .unwrap_or_else(|err| panic!("no full-decode fallback after {restart_error}: {err}"));
        assert_eq!((tile.width, tile.height), (64, 8));
        assert_eq!(tile.channels, 3);
        let center = (4 * 64 + 32) * 3;
        let expected = colors[(row * 2 + col) as usize];
        let actual = &tile.data.as_u8().unwrap()[center..center + 3];
        for (actual, expected) in actual.iter().zip(expected) {
            assert!(
                actual.abs_diff(expected) <= 16,
                "tile ({col},{row}) pixel {actual:?} is not {expected:?}"
            );
        }
        // Raw reads crop the tile out of the level JPEG instead.
        let raw = reader
            .read_raw_compressed_tile(&req)
            .unwrap_or_else(|err| panic!("no level JPEG crop after {restart_error}: {err}"));
        assert_eq!((raw.width(), raw.height()), (64, 8));
        assert_eq!(
            tile.data.as_u8(),
            Some(decode_raw_ndpi_tile(&raw).as_slice())
        );
    }
}

#[test]
fn ndpi_coordinates_outside_the_level_fail_before_the_full_decode() {
    let restart = build_test_ndpi_restart_reader(false);
    let (full, _, _) = full_decode_reader(false);
    let ifd_id = full.container.top_ifds()[0];
    for (col, row) in [(1i64 << 32, 0), (0, 1i64 << 32), (2, 0), (-1, 0)] {
        let req = TileRequest::new(0usize, 0usize, 0u32, col, row);
        let expected = format!("tile ({col},{row}) out of range (2x2)");
        for reader in [&restart, &full] {
            for err in [
                reader.read_tile_cpu(&req).unwrap_err(),
                reader.tile_location(&req).unwrap_err(),
                reader.read_raw_compressed_tile(&req).unwrap_err(),
            ] {
                assert!(
                    matches!(err, WsiError::TileRead { .. }),
                    "unexpected error: {err}"
                );
                assert!(
                    err.to_string().contains(&expected),
                    "unexpected error: {err}"
                );
            }
        }
    }

    let err = full
        .read_display_tile(&TileViewRequest::new(0usize, 0usize, 0u32, 2, 0, 64, 8))
        .unwrap_err();
    assert!(err.to_string().contains("origin out of bounds"));
    assert!(full
        .full_decode_cache
        .get(&FullDecodeKey::Level(ifd_id))
        .is_none());
}

#[test]
fn ndpi_full_image_crops_stay_inside_each_row() {
    let (mut reader, _, _) = full_decode_reader(false);
    reader.layout.dataset.scenes[0].series[0].levels[0] = whole_level((4, 2), 1.0, (4, 1));
    let key = FullDecodeKey::Level(reader.container.top_ifds()[0]);
    let read_both = |row| {
        [
            reader.read_tile_cpu(&TileRequest::new(0usize, 0usize, 0u32, 0, row)),
            reader.read_display_tile(&TileViewRequest::new(0usize, 0usize, 0u32, 0, row, 4, 1)),
        ]
    };

    // Row zero is one pixel short, but the buffer still holds the crop's byte count.
    reader
        .full_decode_cache
        .put(key, Arc::new(CpuTile::rgb_u8(3, 2, (0..18).collect())));
    for result in read_both(0) {
        let err = result.unwrap_err();
        assert!(
            matches!(err, WsiError::TileRead { .. }),
            "unexpected error: {err}"
        );
        assert!(
            err.to_string()
                .contains("crop 4x1 at 0,0 exceeds source 3x2"),
            "unexpected error: {err}"
        );
    }

    let pixels: Vec<u8> = (0..24).collect();
    reader
        .full_decode_cache
        .put(key, Arc::new(CpuTile::rgb_u8(4, 2, pixels.clone())));
    for result in read_both(1) {
        let tile = result.unwrap();
        assert_eq!((tile.width, tile.height, tile.channels), (4, 1, 3));
        assert_eq!(tile.data.as_u8(), Some(&pixels[12..]));
    }
}

#[test]
fn ndpi_raw_compressed_display_tile_rejects_invalid_layouts_and_coordinates() {
    let mut reader = build_test_ndpi_restart_reader(false);
    let tile_source = reader.layout.tile_sources[&tile_source_key(0)].clone();
    let source = ndpi_jpeg_source(&tile_source);
    let request = TileViewRequest::new(0usize, 0usize, 0u32, 0, 0, 128, 16);

    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::WholeLevel {
        width: 128,
        height: 16,
        virtual_tile_width: 0,
        virtual_tile_height: 8,
    };
    let err = reader
        .read_ndpi_raw_compressed_display_tile(&request, source)
        .unwrap_err();
    assert!(err
        .to_string()
        .contains("nonzero WholeLevel virtual tile dimensions"));

    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Regular {
        tile_width: 64,
        tile_height: 8,
        tiles_across: 2,
        tiles_down: 2,
    };
    let err = reader
        .read_ndpi_raw_compressed_display_tile(&request, source)
        .unwrap_err();
    assert!(err.to_string().contains("expects WholeLevel tile layout"));

    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::WholeLevel {
        width: 128,
        height: 16,
        virtual_tile_width: 64,
        virtual_tile_height: 8,
    };

    for (request, expected) in [
        (
            TileViewRequest::new(0usize, 0usize, 0u32, i64::MAX, 0, 2, 16),
            "tile x offset overflow",
        ),
        (
            TileViewRequest::new(0usize, 0usize, 0u32, 0, i64::MAX, 128, 2),
            "tile y offset overflow",
        ),
        (
            TileViewRequest::new(0usize, 0usize, 0u32, 2, 0, 128, 16),
            "NDPI raw JPEG retile origin out of bounds",
        ),
        (
            TileViewRequest::new(0usize, 0usize, 0u32, -1, 0, 128, 16),
            "NDPI raw JPEG retile origin out of bounds",
        ),
        (
            TileViewRequest::new(0usize, 0usize, 0u32, 0, 0, 0, 16),
            "requested empty frame",
        ),
    ] {
        let err = reader
            .read_ndpi_raw_compressed_display_tile(&request, source)
            .unwrap_err();
        assert!(
            err.to_string().contains(expected),
            "expected {expected:?}, got {err}"
        );
    }

    // The first width truncates to 0 as `u32`; the second case ends exactly at 2^32.
    for (level_width, col, expected) in [
        (1 << 32, 0, "requires level width to fit in u32"),
        (
            (1 << 32) + 64,
            (1 << 25) - 1,
            "requires level width to fit in u32",
        ),
        (
            (1 << 32) + 64,
            (1 << 25) + 1,
            "NDPI raw JPEG retile origin out of bounds",
        ),
    ] {
        reader.layout.dataset.scenes[0].series[0].levels[0].dimensions = (level_width, 16);
        let err = reader
            .read_raw_compressed_display_tile(&TileViewRequest::new(0, 0, 0, col, 0, 128, 16))
            .unwrap_err();
        assert!(
            err.to_string().contains(expected),
            "expected {expected:?}, got {err}"
        );
    }
}

#[test]
fn ndpi_display_tile_rejects_invalid_layout_coordinates_and_cached_strips() {
    let (mut reader, ifd_id) = build_test_ndpi_reader_for_strip_cache(128, 16, 1);
    let tile_source = reader.layout.tile_sources[&tile_source_key(1)].clone();
    let source = ndpi_jpeg_source(&tile_source);
    let request = TileViewRequest::new(0usize, 0usize, 1u32, 0, 0, 128, 16);

    reader.layout.dataset.scenes[0].series[0].levels[1].tile_layout = TileLayout::Regular {
        tile_width: 128,
        tile_height: 16,
        tiles_across: 1,
        tiles_down: 1,
    };
    let err = reader.read_ndpi_display_tile(&request, source).unwrap_err();
    assert!(err.to_string().contains("expects WholeLevel layout"));

    reader.layout.dataset.scenes[0].series[0].levels[1].tile_layout = TileLayout::WholeLevel {
        width: 128,
        height: 16,
        virtual_tile_width: 128,
        virtual_tile_height: 16,
    };
    let err = reader
        .read_ndpi_display_tile(
            &TileViewRequest::new(0usize, 0usize, 1u32, 1, 0, 128, 16),
            source,
        )
        .unwrap_err();
    assert!(err.to_string().contains("origin out of bounds"));

    let key = NdpiStripKey {
        ifd_id,
        col: 0,
        native_row: 0,
        scale_denom: 1,
    };
    reader.ndpi_strip_cache.put(
        key,
        Arc::new(CpuTile {
            width: 128,
            height: 16,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Planar,
            data: CpuTileData::u8(vec![0; 128 * 16 * 3]),
        }),
    );
    let err = reader.read_ndpi_display_tile(&request, source).unwrap_err();
    assert!(err.to_string().contains("expected interleaved RGB strips"));

    reader.ndpi_strip_cache.put(
        key,
        Arc::new(CpuTile {
            width: 128,
            height: 16,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u16(vec![0; 128 * 16 * 3]),
        }),
    );
    let err = reader.read_ndpi_display_tile(&request, source).unwrap_err();
    assert!(err.to_string().contains("expected U8 RGB strip data"));
}

#[test]
fn ndpi_raw_jpeg_tile_rejects_invalid_layout_and_coordinates() {
    let (mut reader, _) = build_test_ndpi_reader_for_strip_cache(128, 16, 1);
    let tile_source = reader.layout.tile_sources[&tile_source_key(1)].clone();
    let source = ndpi_jpeg_source(&tile_source);
    let inside = TileRequest::new(0usize, 0usize, 1u32, 0, 0);
    let outside = TileRequest::new(0usize, 0usize, 1u32, 1, 0);

    let err = reader
        .read_ndpi_raw_jpeg_tile(&outside, source)
        .unwrap_err();
    assert!(err.to_string().contains("tile (1,0) out of range"));

    let err = reader.read_ndpi_restart_tile(&outside, source).unwrap_err();
    assert!(err.to_string().contains("tile (1,0) out of range"));

    reader.layout.dataset.scenes[0].series[0].levels[1].tile_layout = TileLayout::WholeLevel {
        width: 128,
        height: 16,
        virtual_tile_width: 0,
        virtual_tile_height: 16,
    };
    let err = reader.read_ndpi_raw_jpeg_tile(&inside, source).unwrap_err();
    assert!(err
        .to_string()
        .contains("requires nonzero WholeLevel virtual tile dimensions"));

    reader.layout.dataset.scenes[0].series[0].levels[1].tile_layout = TileLayout::Regular {
        tile_width: 128,
        tile_height: 16,
        tiles_across: 1,
        tiles_down: 1,
    };
    let err = reader.read_ndpi_raw_jpeg_tile(&inside, source).unwrap_err();
    assert!(err.to_string().contains("expects WholeLevel tile layout"));

    let err = reader.read_ndpi_restart_tile(&inside, source).unwrap_err();
    assert!(err.to_string().contains("expects WholeLevel tile layout"));
}
