use super::*;

#[test]
fn synthetic_ndpi_levels_downsample_smallest_physical_level() {
    let mut image = image::RgbImage::new(4, 4);
    let source_pixels = [
        [10, 20, 30],
        [30, 40, 50],
        [50, 60, 70],
        [70, 80, 90],
        [90, 100, 110],
        [110, 120, 130],
        [130, 140, 150],
        [150, 160, 170],
        [20, 30, 40],
        [40, 50, 60],
        [60, 70, 80],
        [80, 90, 100],
        [100, 110, 120],
        [120, 130, 140],
        [140, 150, 160],
        [160, 170, 180],
    ];
    for (pixel, rgb) in image.pixels_mut().zip(source_pixels) {
        *pixel = image::Rgb(rgb);
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg, 100)
        .encode(
            image.as_raw().as_slice(),
            image.width() as u16,
            image.height() as u16,
            JpegColorType::Rgb,
        )
        .unwrap();
    let file = build_stripped_jpeg_tiff(4, 4, &jpeg);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = *container.top_ifds().first().unwrap();
    let layout = single_series_layout(
        DatasetId::new(99),
        vec![
            whole_level((4, 4), 1.0, (4, 4)),
            whole_level((2, 2), 2.0, (2, 2)),
            whole_level((1, 1), 4.0, (1, 1)),
        ],
        HashMap::from([
            (
                tile_source_key(0),
                TileSource::NdpiFullDecode {
                    ifd_id,
                    jpeg_header: Vec::new(),
                    strip_offset: 8,
                    strip_byte_count: jpeg.len() as u64,
                },
            ),
            (
                tile_source_key(1),
                TileSource::SyntheticDownsample {
                    base_level: 0u32,
                    factor: 2,
                },
            ),
            (
                tile_source_key(2),
                TileSource::SyntheticDownsample {
                    base_level: 0u32,
                    factor: 4,
                },
            ),
        ]),
    );
    let reader = TiffPixelReader::new(container, layout);

    let level1 = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();
    assert_eq!(level1.width, 2);
    assert_eq!(level1.height, 2);
    let level1_rgb = level1.data.as_u8().unwrap();
    assert_rgb_close(&level1_rgb[0..3], &[60, 70, 80], 1);
    assert_rgb_close(&level1_rgb[3..6], &[100, 110, 120], 1);
    assert_rgb_close(&level1_rgb[6..9], &[70, 80, 90], 1);
    assert_rgb_close(&level1_rgb[9..12], &[110, 120, 130], 1);

    let level2 = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 2u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();
    assert_eq!(level2.width, 1);
    assert_eq!(level2.height, 1);
    let level2_rgb = level2.data.as_u8().unwrap();
    assert_rgb_close(&level2_rgb[0..3], &[85, 95, 105], 1);
}

fn assert_rgb_close(actual: &[u8], expected: &[u8; 3], tolerance: u8) {
    assert_eq!(actual.len(), 3);
    for (actual, expected) in actual.iter().zip(expected.iter()) {
        assert!(
            actual.abs_diff(*expected) <= tolerance,
            "actual RGB channel {actual} differs from expected {expected} by more than {tolerance}"
        );
    }
}

fn synthetic_ndpi_base_pixel(x: u32, y: u32) -> [u8; 3] {
    [
        (10 + x.saturating_mul(7) + y.saturating_mul(3)).min(255) as u8,
        (20 + x.saturating_mul(5) + y.saturating_mul(11)).min(255) as u8,
        (30 + x.saturating_mul(13) + y.saturating_mul(2)).min(255) as u8,
    ]
}

fn synthetic_ndpi_base_image(width: u32, height: u32) -> image::RgbImage {
    image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb(synthetic_ndpi_base_pixel(x, y))
    })
}

fn crop_rgb_with_zero_fill(source: &CpuTile, x: i64, y: i64, w: u32, h: u32) -> CpuTile {
    assert_eq!(source.channels, 3);
    assert_eq!(source.color_space, ColorSpace::Rgb);
    assert_eq!(source.layout, CpuTileLayout::Interleaved);
    let src = source.data.as_u8().unwrap();
    let mut out = vec![0u8; w as usize * h as usize * 3];
    let clipped_x0 = x.max(0).min(i64::from(source.width));
    let clipped_y0 = y.max(0).min(i64::from(source.height));
    let clipped_x1 = x
        .saturating_add(i64::from(w))
        .max(0)
        .min(i64::from(source.width));
    let clipped_y1 = y
        .saturating_add(i64::from(h))
        .max(0)
        .min(i64::from(source.height));
    if clipped_x1 <= clipped_x0 || clipped_y1 <= clipped_y0 {
        return CpuTile {
            width: w,
            height: h,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(out),
        };
    }

    let copy_w = (clipped_x1 - clipped_x0) as usize;
    let copy_h = (clipped_y1 - clipped_y0) as usize;
    let dst_x = (clipped_x0 - x) as usize;
    let dst_y = (clipped_y0 - y) as usize;
    let src_stride = source.width as usize * 3;
    let dst_stride = w as usize * 3;
    for row in 0..copy_h {
        let src_off = (clipped_y0 as usize + row) * src_stride + clipped_x0 as usize * 3;
        let dst_off = (dst_y + row) * dst_stride + dst_x * 3;
        out[dst_off..dst_off + copy_w * 3].copy_from_slice(&src[src_off..src_off + copy_w * 3]);
    }

    CpuTile {
        width: w,
        height: h,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(out),
    }
}

fn expected_synthetic_ndpi_region(
    reader: &TiffPixelReader,
    factor: u32,
    x: i64,
    y: i64,
    w: u32,
    h: u32,
) -> CpuTile {
    let tile_req = TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 1u32.into(),
        plane: PlaneSelection::default().into(),
        col: 0,
        row: 0,
    };
    let full = if let Some(image) = reader
        .try_decode_synthetic_level_with_j2k(&tile_req, 0, factor)
        .unwrap()
    {
        image
    } else {
        let base = reader
            .read_tile_cpu(&TileRequest {
                scene: 0usize.into(),
                series: 0usize.into(),
                level: 0u32.into(),
                plane: PlaneSelection::default().into(),
                col: 0,
                row: 0,
            })
            .unwrap();
        let base = ensure_interleaved_rgb_u8(base).unwrap();
        let target = &reader.layout.dataset.scenes[0].series[0].levels[1];
        fit_synthetic_rgb_tile_to_dimensions(
            downsample_rgb_pow2_box(&base, factor).unwrap(),
            target.dimensions.0 as u32,
            target.dimensions.1 as u32,
        )
        .unwrap()
    };
    crop_rgb_with_zero_fill(&full, x, y, w, h)
}

fn assert_tile_eq(actual: &CpuTile, expected: &CpuTile) {
    assert_eq!(
        (actual.width, actual.height),
        (expected.width, expected.height)
    );
    assert_eq!(actual.channels, expected.channels);
    assert_eq!(actual.color_space, expected.color_space);
    assert_eq!(actual.layout, expected.layout);
    assert_eq!(actual.data.as_u8().unwrap(), expected.data.as_u8().unwrap());
}

fn read_synthetic_ndpi_region(reader: &TiffPixelReader, x: i64, y: i64, w: u32, h: u32) -> CpuTile {
    read_synthetic_ndpi_region_at(reader, 1, x, y, w, h, None)
}

fn build_synthetic_ndpi_reader(
    width: u32,
    height: u32,
    synthetic: &[(u64, u64, u32)],
) -> TiffPixelReader {
    let image = synthetic_ndpi_base_image(width, height);
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg, 95)
        .encode(
            image.as_raw().as_slice(),
            image.width() as u16,
            image.height() as u16,
            JpegColorType::Rgb,
        )
        .unwrap();
    let file = build_stripped_jpeg_tiff(width, height, &jpeg);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = *container.top_ifds().first().unwrap();

    let mut levels = vec![whole_level(
        (u64::from(width), u64::from(height)),
        1.0,
        (width, height),
    )];
    let mut tile_sources = HashMap::from([(
        tile_source_key(0),
        TileSource::NdpiFullDecode {
            ifd_id,
            jpeg_header: Vec::new(),
            strip_offset: 8,
            strip_byte_count: jpeg.len() as u64,
        },
    )]);

    for (idx, (level_width, level_height, factor)) in synthetic.iter().copied().enumerate() {
        let level_idx = (idx + 1) as u32;
        levels.push(whole_level(
            (level_width, level_height),
            f64::from(factor),
            (level_width as u32, level_height as u32),
        ));
        tile_sources.insert(
            tile_source_key(level_idx),
            TileSource::SyntheticDownsample {
                base_level: 0u32,
                factor,
            },
        );
    }

    let layout = single_series_layout(DatasetId::new(100), levels, tile_sources);
    TiffPixelReader::new(container, layout)
}

#[test]
fn synthetic_ndpi_dataset_access_does_not_prime_level_cache() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);

    assert_eq!(
        reader
            .synthetic_region_cache
            .lock()
            .unwrap()
            .current_bytes(),
        0,
        "synthetic region cache should start empty"
    );
    let _ = reader.dataset();
    assert_eq!(
        reader
            .synthetic_region_cache
            .lock()
            .unwrap()
            .current_bytes(),
        0,
        "metadata access must not decode or cache synthetic pixels"
    );
}

#[test]
fn synthetic_ndpi_level_source_kind_marks_generated_downsamples() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);

    assert_eq!(
        reader
            .level_source_kind(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0))
            .unwrap(),
        LevelSourceKind::Physical
    );
    assert_eq!(
        reader
            .level_source_kind(SceneId::new(0), SeriesId::new(0), LevelIdx::new(1))
            .unwrap(),
        LevelSourceKind::SyntheticDownsample
    );
}

#[test]
fn synthetic_ndpi_subregion_fastpath_matches_center_roi_without_materializing_level() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    let tile = read_synthetic_ndpi_region(&reader, 1, 1, 2, 2);
    let expected = expected_synthetic_ndpi_region(&reader, 2, 1, 1, 2, 2);

    assert_tile_eq(&tile, &expected);
    assert_eq!(
        reader.synthetic_level_cache.current_bytes(),
        0,
        "ROI reads must not materialize the whole synthetic level"
    );
    assert_eq!(
        reader
            .synthetic_region_cache
            .lock()
            .unwrap()
            .current_bytes(),
        0,
        "ROI reads must not populate full synthetic region cache entries"
    );
}

#[test]
fn synthetic_ndpi_region_fastpath_decodes_on_the_calling_thread() {
    use crate::core::execution_telemetry::{test_count, Event};
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    let before = test_count(Event::CpuPoolDispatches);
    let tile = read_synthetic_ndpi_region(&reader, 1, 1, 2, 2);
    assert_eq!(test_count(Event::CpuPoolDispatches) - before, 0);
    assert_tile_eq(
        &tile,
        &expected_synthetic_ndpi_region(&reader, 2, 1, 1, 2, 2),
    );
}

#[test]
fn synthetic_ndpi_display_tile_materializes_cacheable_level_for_reuse() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    let tile = reader
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            col: 1,
            row: 1,
            tile_width: 2,
            tile_height: 2,
        })
        .unwrap();
    let expected = expected_synthetic_ndpi_region(&reader, 2, 2, 2, 2, 2);

    assert_tile_eq(&tile, &expected);
    assert!(
        reader.synthetic_level_cache.current_bytes() > 0,
        "cacheable display-tile reads should materialize the synthetic level for reuse"
    );
}

#[test]
fn synthetic_ndpi_display_tile_left_of_the_level_is_zero_filled_at_any_distance() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    // The middle column puts the origin exactly 2^32 pixels from the level's right edge.
    for col in [-1, 2 - (1i64 << 31), i64::MIN] {
        let tile = reader
            .read_display_tile(&TileViewRequest {
                scene: 0usize.into(),
                series: 0usize.into(),
                level: 1u32.into(),
                plane: PlaneSelection::default().into(),
                col,
                row: 0,
                tile_width: 2,
                tile_height: 2,
            })
            .unwrap();
        assert_eq!((tile.width, tile.height), (2, 2), "column {col}");
        assert!(
            tile.data.as_u8().unwrap().iter().all(|&sample| sample == 0),
            "column {col}"
        );
    }
}

#[test]
fn synthetic_ndpi_display_tile_rejects_origins_past_the_right_and_bottom_edges() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    for (col, row) in [(2, 0), (0, 2), (i64::MAX, 0), (0, i64::MAX)] {
        let error = reader
            .read_display_tile(&TileViewRequest::new(0, 0, 1, col, row, 2, 2))
            .unwrap_err();
        assert!(
            error.to_string().contains("origin out of bounds"),
            "({col}, {row}): {error}"
        );
    }
}

#[test]
fn full_ndpi_display_tile_is_clipped_at_the_level_corner() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[]);
    let full = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap();

    let tile = reader
        .read_display_tile(&TileViewRequest::new(0, 0, 0, 1, 1, 5, 6))
        .unwrap();
    assert_tile_eq(
        &tile,
        &crop_rgb_interleaved_u8_buffer(&full, 5, 6, 3, 2).unwrap(),
    );

    for (col, row) in [(-1, 0), (0, -1), (2, 0), (i64::MIN, 0), (0, i64::MAX)] {
        let error = reader
            .read_display_tile(&TileViewRequest::new(0, 0, 0, col, row, 5, 6))
            .unwrap_err();
        assert!(
            error.to_string().contains("origin out of bounds"),
            "({col}, {row}): {error}"
        );
    }
}

#[test]
fn full_ndpi_display_tile_clips_before_narrowing_in_a_level_wider_than_u32() {
    let full = build_synthetic_ndpi_reader(8, 8, &[])
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap();
    let mut reader = build_synthetic_ndpi_reader(8, 8, &[]);
    reader.layout.dataset.scenes[0].series[0].levels[0]
        .dimensions
        .0 = (1 << 32) + 2;

    let tile = reader
        .read_display_tile(&TileViewRequest::new(0, 0, 0, 1, 0, 4, 4))
        .unwrap();
    assert_tile_eq(
        &tile,
        &crop_rgb_interleaved_u8_buffer(&full, 4, 0, 4, 4).unwrap(),
    );

    // Truncating this origin to `u32` would return the first column.
    let error = reader
        .read_display_tile(&TileViewRequest::new(0, 0, 0, 1 << 30, 0, 4, 4))
        .unwrap_err();
    assert!(error.to_string().contains("exceeds u32"), "{error}");
}

#[test]
fn synthetic_ndpi_subregion_fastpath_zero_fills_negative_origin() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    let tile = read_synthetic_ndpi_region(&reader, -1, -1, 3, 3);
    let expected = expected_synthetic_ndpi_region(&reader, 2, -1, -1, 3, 3);

    assert_tile_eq(&tile, &expected);
}

#[test]
fn synthetic_subregion_u32_sized_clipping_reaches_source_validation_without_overflow() {
    let reader = build_tiled_jpeg_reader(1, 1, 1, 1, &[encode_solid_rgb_jpeg(1, 1, [1, 2, 3])]);
    let request = RegionRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 0u32.into(),
        plane: PlaneSelection::default().into(),
        origin_px: (i64::MAX, 0),
        size_px: (u32::MAX, 1),
    };

    let error = reader
        .read_synthetic_subregion_fastpath(None, &request, 9, 2, (u64::MAX, 1), u64::MAX)
        .unwrap_err();
    assert!(matches!(error, WsiError::TileRead { .. }));
}

#[test]
fn synthetic_ndpi_subregion_fastpath_keeps_odd_ceil_edge_pixels() {
    let reader = build_synthetic_ndpi_reader(5, 5, &[(3, 3, 2)]);
    let tile = read_synthetic_ndpi_region(&reader, 2, 2, 1, 1);
    let expected = expected_synthetic_ndpi_region(&reader, 2, 2, 2, 1, 1);

    assert_tile_eq(&tile, &expected);
}

#[test]
fn synthetic_ndpi_subregion_fastpath_respects_cropped_synthetic_dimensions() {
    let reader = build_synthetic_ndpi_reader(5, 5, &[(2, 2, 2)]);
    let tile = read_synthetic_ndpi_region(&reader, 1, 1, 1, 1);
    let expected = expected_synthetic_ndpi_region(&reader, 2, 1, 1, 1, 1);

    assert_tile_eq(&tile, &expected);
}

#[test]
fn synthetic_ndpi_subregion_fastpath_does_not_prime_deepest_synthetic_level() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(3, 3, 2), (2, 2, 4)]);
    let tile = read_synthetic_ndpi_region(&reader, 1, 1, 1, 1);
    let expected = expected_synthetic_ndpi_region(&reader, 2, 1, 1, 1, 1);

    assert_tile_eq(&tile, &expected);
    assert_eq!(
        reader.synthetic_level_cache.current_bytes(),
        0,
        "ROI reads must not materialize the requested synthetic level"
    );
    assert_eq!(
        reader
            .synthetic_region_cache
            .lock()
            .unwrap()
            .current_bytes(),
        0,
        "ROI reads must not prime unrelated full synthetic levels"
    );
}

#[test]
fn synthetic_ndpi_subregion_fastpath_matches_factor_four_repeated_box_edges() {
    let reader = build_synthetic_ndpi_reader(9, 7, &[(3, 2, 4)]);
    let tile = read_synthetic_ndpi_region(&reader, 1, 1, 2, 1);
    let expected = expected_synthetic_ndpi_region(&reader, 4, 1, 1, 2, 1);

    assert_tile_eq(&tile, &expected);
}

#[test]
fn synthetic_ndpi_tile_path_uses_j2k_downscale_when_dimensions_match() {
    let reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    let direct_req = TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 1u32.into(),
        plane: PlaneSelection::default().into(),
        col: 0,
        row: 0,
    };
    let direct = reader
        .try_decode_synthetic_level_with_j2k(&direct_req, 0, 2)
        .expect("j2k synthetic downscale should decode")
        .expect("matching synthetic dimensions should use j2k downscale");
    assert_eq!((direct.width, direct.height), (4, 4));

    let tile = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();

    assert_eq!((tile.width, tile.height), (4, 4));
}

#[test]
fn synthetic_ndpi_level_falls_back_to_full_image_when_j2k_scaled_dims_do_not_match() {
    let reader = build_synthetic_ndpi_reader(5, 5, &[(2, 2, 2)]);
    let direct_req = TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 1u32.into(),
        plane: PlaneSelection::default().into(),
        col: 0,
        row: 0,
    };
    assert!(
        reader
            .try_decode_synthetic_level_with_j2k(&direct_req, 0, 2)
            .expect("j2k synthetic downscale should decode")
            .is_none(),
        "odd source dimensions should reject j2k result with mismatched target dimensions"
    );

    let expected = expected_synthetic_ndpi_region(&reader, 2, 0, 0, 2, 2);
    // A focal plane without restart markers shares the strip grid of one that has them,
    // so its virtual tiles can be smaller than the image.
    for base_virtual_tile in [(5, 5), (2, 2)] {
        let mut reader = build_synthetic_ndpi_reader(5, 5, &[(2, 2, 2)]);
        reader.layout.dataset.scenes[0].series[0].levels[0] =
            whole_level((5, 5), 1.0, base_virtual_tile);

        let region = read_synthetic_ndpi_region(&reader, 0, 0, 2, 2);
        assert_tile_eq(&region, &expected);

        let native = reader
            .read_tile_cpu(&TileRequest::new(0, 0, 1, 0, 0))
            .unwrap();
        assert_tile_eq(&native, &expected);
    }
}

#[test]
fn synthetic_ndpi_native_tiles_crop_the_declared_virtual_grid() {
    let mut reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    let full = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 1, 0, 0))
        .unwrap();
    reader.layout.dataset.scenes[0].series[0].levels[1].tile_layout = TileLayout::WholeLevel {
        width: 4,
        height: 4,
        virtual_tile_width: 2,
        virtual_tile_height: 2,
    };
    for (col, row) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let actual = reader
            .read_tile_cpu(&TileRequest::new(0, 0, 1, col, row))
            .unwrap();
        let expected =
            crop_rgb_interleaved_u8_buffer(&full, col as u32 * 2, row as u32 * 2, 2, 2).unwrap();
        assert_eq!((actual.width, actual.height), (2, 2));
        assert_eq!(actual.as_u8(), expected.as_u8());
    }
    assert!(reader
        .read_tile_cpu(&TileRequest::new(0, 0, 1, 2, 0))
        .is_err());
    assert!(reader
        .read_tile_cpu(&TileRequest::new(0, 0, 1, -1, 0))
        .is_err());
}

/// 128x32 textured 4:4:4 NDPI base with 8-MCU restart intervals (64x8 strips),
/// plus synthetic levels at factors 2 and 4 over it.
fn build_restart_based_synthetic_ndpi_reader() -> (TiffPixelReader, Vec<u8>) {
    build_restart_based_synthetic_ndpi_reader_with_height(32)
}

/// `height` must be a multiple of 32 so both synthetic levels divide evenly.
fn build_restart_based_synthetic_ndpi_reader_with_height(
    height: u32,
) -> (TiffPixelReader, Vec<u8>) {
    assert!(height.is_multiple_of(32));
    let width = 128u32;
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            ((x * 7 + y * 3) ^ (y * 29)) as u8,
            ((x * 13) ^ (y * 5)) as u8,
            ((x + y) * 11) as u8,
        ])
    });
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new(&mut jpeg, 90);
    encoder.set_sampling_factor(JpegSamplingFactor::R_4_4_4);
    encoder.set_restart_interval(8);
    encoder
        .encode(
            image.as_raw(),
            width as u16,
            height as u16,
            JpegColorType::Rgb,
        )
        .unwrap();
    let jpeg_header = jpeg[..find_test_jpeg_bitstream_start(&jpeg).unwrap()].to_vec();
    let strip_rows = height / 8;
    let file = build_ndpi_full_jpeg_tiff(width, height, &jpeg, 2 * strip_rows as usize);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = *container.top_ifds().first().unwrap();
    let h = u64::from(height);
    let layout = single_series_layout(
        DatasetId::new(101),
        vec![
            whole_level((128, h), 1.0, (64, 8)),
            whole_level((64, h / 2), 2.0, (64, height / 2)),
            whole_level((32, h / 4), 4.0, (32, height / 4)),
        ],
        HashMap::from([
            (
                tile_source_key(0),
                TileSource::NdpiJpeg {
                    ifd_id,
                    jpeg_header,
                    tiles_across: 2,
                    tiles_down: strip_rows,
                    restart_interval: 8,
                    strip_offset: 8,
                    strip_byte_count: jpeg.len() as u64,
                },
            ),
            (
                tile_source_key(1),
                TileSource::SyntheticDownsample {
                    base_level: 0,
                    factor: 2,
                },
            ),
            (
                tile_source_key(2),
                TileSource::SyntheticDownsample {
                    base_level: 0,
                    factor: 4,
                },
            ),
        ]),
    );
    (TiffPixelReader::new(container, layout), jpeg)
}

fn j2k_scaled_rgb(jpeg: &[u8], scale: J2kDownscale) -> Vec<u8> {
    J2kJpegDecoder::new(jpeg)
        .unwrap()
        .decode_request(J2kJpegDecodeRequest::scaled(J2kPixelFormat::Rgb8, scale))
        .unwrap()
        .0
}

#[test]
fn synthetic_ndpi_levels_over_restart_base_match_dct_scaled_decode() {
    // For 4:4:4, OpenSlide's `scale_denom` decode of each restart interval equals a
    // DCT-scaled decode of the whole image.
    let (reader, jpeg) = build_restart_based_synthetic_ndpi_reader();
    let (full, _) = J2kJpegDecoder::new(&jpeg)
        .unwrap()
        .decode_request(J2kJpegDecodeRequest::full(J2kPixelFormat::Rgb8))
        .unwrap();
    let full = cpu_tile_from_rgb_pixels(128, 32, full).unwrap();

    for (level, factor, scale) in [
        (1u32, 2u32, J2kDownscale::Half),
        (2, 4, J2kDownscale::Quarter),
    ] {
        let (level_w, level_h) = (128 / factor, 32 / factor);
        let expected =
            cpu_tile_from_rgb_pixels(level_w, level_h, j2k_scaled_rgb(&jpeg, scale)).unwrap();
        let boxed = downsample_rgb_pow2_box(&full, factor).unwrap();
        assert_ne!(
            boxed.as_u8(),
            expected.as_u8(),
            "fixture must separate DCT scaling from box filtering"
        );

        // Whole-level tile: the synthetic level cache path.
        let tile = reader
            .read_tile_cpu(&TileRequest::new(0, 0, level, 0, 0))
            .unwrap();
        assert_tile_eq(&tile, &expected);

        // Offset region crossing strip boundaries: the region fast path.
        let (x, y, w, h) = (3, 1, level_w - 5, level_h - 2);
        let region =
            read_synthetic_ndpi_region_at(&reader, level, i64::from(x), i64::from(y), w, h, None);
        let expected_region = crop_rgb_interleaved_u8_buffer(&expected, x, y, w, h).unwrap();
        assert_tile_eq(&region, &expected_region);
    }
}

#[test]
fn repeated_whole_synthetic_ndpi_region_reads_match_the_scaled_jpeg() {
    let (mut reader, jpeg) = build_restart_based_synthetic_ndpi_reader();
    reader.layout.dataset.scenes[0].series[0].levels[1] = whole_level((64, 16), 2.0, (20, 7));
    let slide = crate::Slide::from_source_with_cache_bytes(Box::new(reader), 64 * 1024);
    let req = RegionRequest::new(0, 0, 1, (0, 0), (64, 16));
    let expected =
        cpu_tile_from_rgb_pixels(64, 16, j2k_scaled_rgb(&jpeg, J2kDownscale::Half)).unwrap();

    for _ in 0..2 {
        assert_tile_eq(&slide.read_region(&req).unwrap(), &expected);
    }
}

#[test]
fn caching_a_whole_synthetic_level_preserves_subpixel_region_reads() {
    let mut reader = build_synthetic_ndpi_reader(8, 8, &[(4, 4, 2)]);
    reader.layout.dataset.scenes[0].series[0].levels[1] = whole_level((4, 4), 2.0, (2, 2));
    let req = RegionRequest::new(0, 0, 1, (0, 0), (4, 4));
    let slide = crate::Slide::from_source_with_cache_bytes(Box::new(reader), 64 * 1024);
    slide.read_region(&req).unwrap();
    let after_whole = slide.read_region_subpixel(&req, (0.5, 0.5)).unwrap();
    slide.replace_shared_tile_cache(Arc::new(crate::TileCache::new(0)));
    let uncached = slide.read_region_subpixel(&req, (0.5, 0.5)).unwrap();
    assert_tile_eq(&after_whole, &uncached);
}

#[test]
fn synthetic_ndpi_scaled_strips_are_shared_through_the_tile_cache() {
    let (reader, jpeg) = build_restart_based_synthetic_ndpi_reader();
    let expected =
        cpu_tile_from_rgb_pixels(64, 16, j2k_scaled_rgb(&jpeg, J2kDownscale::Half)).unwrap();
    let cache = crate::core::cache::TileCache::new(64 * 1024 * 1024);

    let first = read_synthetic_ndpi_region_at(&reader, 1, 0, 0, 40, 12, Some(&cache));
    let puts = cache.stats().puts;
    assert!(
        puts > 0,
        "scaled strips should be admitted to the tile cache"
    );
    let second = read_synthetic_ndpi_region_at(&reader, 1, 0, 0, 40, 12, Some(&cache));

    let expected = crop_rgb_interleaved_u8_buffer(&expected, 0, 0, 40, 12).unwrap();
    assert_tile_eq(&first, &expected);
    assert_tile_eq(&second, &expected);
    assert_eq!(
        cache.stats().puts,
        puts,
        "second read should be served from the cache"
    );
    // Scaled strips must not alias the base level's full-resolution strips.
    let base_key =
        CacheKey::from_tile_request(reader.layout.dataset.id, &TileRequest::new(0, 0, 0, 0, 0));
    assert!(cache.get(&base_key).is_none());
}

#[test]
fn concurrent_synthetic_ndpi_level_reads_in_one_rayon_pool_do_not_deadlock() {
    // Display-tile reads run inside the shared JP2K rayon pool. Readers of a
    // synthetic level wait on its single-flight claim, so the claim owner must
    // not depend on work other pool threads can steal: a thief can later pick
    // up one of those waiters and block beneath the stolen band.
    use rayon::prelude::*;
    use std::sync::mpsc;
    use std::time::Duration;

    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .build()
            .unwrap();
        let result = pool.install(|| {
            (0..40).try_for_each(|_| {
                let (reader, jpeg) = build_restart_based_synthetic_ndpi_reader_with_height(256);
                let expected = j2k_scaled_rgb(&jpeg, J2kDownscale::Half);
                (0..256u32).into_par_iter().try_for_each(|i| {
                    let row = i64::from(i % 8);
                    let tile = reader.read_synthetic_display_tile(
                        &TileViewRequest::new(0, 0, 1, 0, row, 64, 16),
                        0,
                        2,
                    )?;
                    let start = row as usize * 16 * 64 * 3;
                    assert_eq!(
                        tile.data.as_u8().unwrap(),
                        &expected[start..start + 16 * 64 * 3]
                    );
                    Ok::<(), WsiError>(())
                })
            })
        });
        let _ = done_tx.send(result);
    });

    match done_rx.recv_timeout(Duration::from_secs(60)) {
        Ok(result) => result.unwrap(),
        Err(_) => panic!("concurrent synthetic NDPI level reads deadlocked"),
    }
}

fn read_synthetic_ndpi_region_at(
    reader: &TiffPixelReader,
    level: u32,
    x: i64,
    y: i64,
    w: u32,
    h: u32,
    cache: Option<&crate::core::cache::TileCache>,
) -> CpuTile {
    let req = region_request(0, 0, level, PlaneSelection::default(), x, y, w, h);
    let mut ctx = crate::core::registry::SlideReadContext::new(cache, 256 * 1024 * 1024);
    reader
        .read_region_fastpath(&mut ctx, &req)
        .expect("synthetic level should have a region fast path")
        .expect("synthetic region fast path should produce pixels")
}
