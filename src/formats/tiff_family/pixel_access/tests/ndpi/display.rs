use super::super::*;

fn make_ndpi_strip(width: u32, height: u32, rgb: [u8; 3]) -> Arc<CpuTile> {
    let mut data = vec![0u8; width as usize * height as usize * 3];
    for pixel in data.as_chunks_mut::<3>().0 {
        pixel.copy_from_slice(&rgb);
    }
    Arc::new(CpuTile {
        width,
        height,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(data),
    })
}

#[test]
fn ndpi_display_tile_only_populates_requested_strip_keys() {
    let (reader, ifd_id) = build_test_ndpi_reader_for_strip_cache(680, 72, 5);

    let empty = reader
        .read_display_tile(&TileViewRequest::new(0, 0, 1, 0, 0, 0, 32))
        .unwrap();
    assert_eq!(empty.width, 0);
    assert_eq!(reader.ndpi_strip_cache.current_bytes(), 0);

    let tile = reader
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
            tile_width: 250,
            tile_height: 32,
        })
        .unwrap();

    assert_eq!(tile.width, 250);
    assert_eq!(tile.height, 32);

    let cache = &reader.ndpi_strip_cache;
    assert!(cache
        .get(&NdpiStripKey {
            ifd_id,
            col: 0,
            native_row: 0,
            scale_denom: 1
        })
        .is_some());
    assert!(cache
        .get(&NdpiStripKey {
            ifd_id,
            col: 1,
            native_row: 0,
            scale_denom: 1
        })
        .is_some());
    assert!(cache
        .get(&NdpiStripKey {
            ifd_id,
            col: 0,
            native_row: 1,
            scale_denom: 1
        })
        .is_some());
    assert!(cache
        .get(&NdpiStripKey {
            ifd_id,
            col: 1,
            native_row: 1,
            scale_denom: 1
        })
        .is_some());
    assert!(cache
        .get(&NdpiStripKey {
            ifd_id,
            col: 2,
            native_row: 1,
            scale_denom: 1
        })
        .is_none());
}

#[test]
fn ndpi_display_tile_composites_from_strip_cache_across_rows_and_columns() {
    let (reader, ifd_id) = build_test_ndpi_reader_for_strip_cache(256, 48, 2);
    {
        let cache = &reader.ndpi_strip_cache;
        cache.put(
            NdpiStripKey {
                ifd_id,
                col: 0,
                native_row: 0,
                scale_denom: 1,
            },
            make_ndpi_strip(128, 16, [10, 0, 0]),
        );
        cache.put(
            NdpiStripKey {
                ifd_id,
                col: 1,
                native_row: 0,
                scale_denom: 1,
            },
            make_ndpi_strip(128, 16, [20, 0, 0]),
        );
        cache.put(
            NdpiStripKey {
                ifd_id,
                col: 0,
                native_row: 1,
                scale_denom: 1,
            },
            make_ndpi_strip(128, 16, [30, 0, 0]),
        );
        cache.put(
            NdpiStripKey {
                ifd_id,
                col: 1,
                native_row: 1,
                scale_denom: 1,
            },
            make_ndpi_strip(128, 16, [40, 0, 0]),
        );
    }

    let tile = reader
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            row: 0,
            col: 0,
            tile_width: 200,
            tile_height: 32,
        })
        .unwrap();

    let CpuTileData::U8(rgb) = tile.data else {
        panic!("expected RGB data");
    };
    assert_eq!(&rgb[0..3], &[10, 0, 0]);
    let right = 128 * 3;
    assert_eq!(&rgb[right..right + 3], &[20, 0, 0]);
    let lower = (16 * tile.width as usize) * 3;
    assert_eq!(&rgb[lower..lower + 3], &[30, 0, 0]);
    let lower_right = ((16 * tile.width as usize) + 128) * 3;
    assert_eq!(&rgb[lower_right..lower_right + 3], &[40, 0, 0]);
}

#[test]
fn ndpi_display_tile_clips_before_narrowing_in_a_level_wider_than_u32() {
    let (mut reader, ifd_id) = build_test_ndpi_reader_for_strip_cache(256, 48, 2);
    reader.layout.dataset.scenes[0].series[0].levels[1]
        .dimensions
        .0 = (1 << 32) + 1;
    for (col, red) in [(0, 10), (1, 20)] {
        reader.ndpi_strip_cache.put(
            NdpiStripKey {
                ifd_id,
                col,
                native_row: 0,
                scale_denom: 1,
            },
            make_ndpi_strip(128, 16, [red, 0, 0]),
        );
    }

    let tile = reader
        .read_display_tile(&TileViewRequest::new(0, 0, 1, 0, 0, 200, 16))
        .unwrap();
    assert_eq!((tile.width, tile.height), (200, 16));
    let rgb = tile.data.as_u8().unwrap();
    assert_eq!(&rgb[..3], &[10, 0, 0]);
    assert_eq!(&rgb[199 * 3..200 * 3], &[20, 0, 0]);

    // Truncating this origin to `u32` would return the first strip.
    let error = reader
        .read_display_tile(&TileViewRequest::new(0, 0, 1, 1 << 25, 0, 128, 16))
        .unwrap_err();
    assert!(error.to_string().contains("exceeds u32"), "{error}");
}

#[test]
fn ndpi_display_tile_rejects_origins_outside_the_level() {
    let (reader, _) = build_test_ndpi_reader_for_strip_cache(256, 48, 2);
    for (col, row) in [
        (-1, 0),
        (0, -1),
        (2, 0),
        (0, 3),
        (i64::MIN, 0),
        (i64::MAX, 0),
        (0, i64::MIN),
        (0, i64::MAX),
    ] {
        let error = reader
            .read_display_tile(&TileViewRequest::new(0, 0, 1, col, row, 128, 16))
            .unwrap_err();
        assert!(
            error.to_string().contains("origin out of bounds"),
            "({col}, {row}): {error}"
        );
    }
}

#[test]
fn ndpi_display_tile_respects_the_configured_decoded_output_limit() {
    const TILE_BYTES: u64 = 128 * 16 * 3;
    let mut reader = super::fixtures::build_test_ndpi_restart_reader(false);
    // The same bytes the fixture reads, reopened below under each limit.
    let (file, _, _) = build_ndpi_scan_data_tiff_from_blobs(
        128,
        16,
        &super::fixtures::TEST_NDPI_RESTART_COLORS,
        false,
    );
    let mut read_with_limit = |limit| {
        let limits = crate::SlideLimits::default()
            .with_decoded_output_bytes(limit)
            .unwrap();
        let budget = crate::core::registry::OpenBudget::new(limits);
        reader.container = Arc::new(TiffContainer::open_with_budget(file.path(), budget).unwrap());
        reader.read_display_tile(&TileViewRequest::new(0, 0, 0, 0, 0, 128, 16))
    };

    let error = read_with_limit(TILE_BYTES - 1).unwrap_err();
    assert!(
        error.to_string().contains("exceeds 6143 byte safety limit"),
        "{error}"
    );
    let tile = read_with_limit(TILE_BYTES).unwrap();
    assert_eq!((tile.width, tile.height), (128, 16));
}

#[test]
fn ndpi_display_tile_composites_across_multiple_strip_rows_and_columns() {
    let (reader, ifd_id) = build_test_ndpi_reader_for_strip_cache(320, 600, 3);
    {
        let cache = &reader.ndpi_strip_cache;
        for native_row in 16..=31 {
            for col in 0..=1 {
                cache.put(
                    NdpiStripKey {
                        ifd_id,
                        col,
                        native_row,
                        scale_denom: 1,
                    },
                    make_ndpi_strip(128, 16, [(col * 50) as u8, native_row as u8, 7]),
                );
            }
        }
    }

    let tile = reader
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 1u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 1,
            tile_width: 256,
            tile_height: 256,
        })
        .unwrap();

    assert_eq!(tile.width, 256);
    assert_eq!(tile.height, 256);
    let rgb = tile.data.as_u8().unwrap();
    let pixel = |x: usize, y: usize| -> [u8; 3] {
        let idx = (y * tile.width as usize + x) * 3;
        [rgb[idx], rgb[idx + 1], rgb[idx + 2]]
    };

    assert_eq!(pixel(50, 4), [0, 16, 7]);
    assert_eq!(pixel(50, 20), [0, 17, 7]);
    assert_eq!(pixel(200, 20), [50, 17, 7]);
}

#[test]
fn ndpi_region_fastpath_matches_clipped_sequential_composition() {
    let reader = super::fixtures::build_test_ndpi_restart_reader(false);
    for budget in [0, 1, 1024 * 1024] {
        let cache = crate::TileCache::new(budget);
        for (origin, size) in [
            ((0, 0), (128, 16)),
            ((-7, -2), (77, 19)),
            ((120, 8), (23, 13)),
        ] {
            let req = RegionRequest::new(0usize, 0usize, 0u32, origin, size);
            let expected = composite_region_from_source(&reader, None, &req, 8192).unwrap();
            let mut ctx = crate::core::registry::SlideReadContext::new(Some(&cache), 8192);
            let actual = reader
                .read_region_fastpath(&mut ctx, &req)
                .expect("restart strips should use bounded region batches")
                .unwrap();
            assert_eq!((actual.width(), actual.height()), size);
            assert_eq!(actual.as_u8(), expected.as_u8());
        }
    }
}

#[test]
fn ndpi_batch_preserves_duplicates_and_first_error_order() {
    let reader = super::fixtures::build_test_ndpi_restart_reader(false);
    let reqs =
        [(1, 1), (0, 0), (1, 0), (1, 1)].map(|(x, y)| TileRequest::new(0usize, 0usize, 0u32, x, y));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let region_reader = super::super::super::ndpi_batch::NdpiRegionReader(&reader);
    let actual = pool
        .install(|| region_reader.read_tiles_cpu(&reqs))
        .unwrap();
    for (req, tile) in reqs.iter().zip(actual) {
        assert_eq!(tile.as_u8(), reader.read_tile_cpu(req).unwrap().as_u8());
    }
    let bad = [
        TileRequest::new(0usize, 0usize, 0u32, 9, 0),
        TileRequest::new(0usize, 0usize, 0u32, -1, 0),
    ];
    let error = pool
        .install(|| region_reader.read_tiles_cpu(&bad))
        .unwrap_err();
    assert!(matches!(error, WsiError::TileRead { col: 9, .. }));
}

#[test]
fn cancelled_ndpi_batch_does_not_start_source_decodes() {
    let reader = super::fixtures::build_test_ndpi_restart_reader(false);
    let token = crate::ReadCancellationToken::new();
    token.cancel();
    let reqs = [
        TileRequest::new(0usize, 0usize, 0u32, 0, 0),
        TileRequest::new(0usize, 0usize, 0u32, 1, 0),
    ];
    assert!(matches!(
        reader.read_tiles_cpu_controlled(&reqs, &crate::ReadControl::new(token)),
        Err(WsiError::Cancelled)
    ));
    assert_eq!(reader.ndpi_strip_cache.current_bytes(), 0);
}

#[test]
fn uncached_ndpi_regions_decode_their_strips_on_one_worker() {
    use crate::core::execution_telemetry::{test_count, Event};
    let request = RegionRequest::new(0, 0, 0, (-7, -2), (77, 19));
    let read_in_pool = |threads| {
        let reader = super::fixtures::build_test_ndpi_restart_reader(false);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            let cache = crate::TileCache::new(1024 * 1024);
            let mut context = crate::core::registry::SlideReadContext::new(Some(&cache), 8192);
            let decoded = || {
                crate::core::execution_telemetry::test_count(
                    crate::core::execution_telemetry::Event::NdpiStripDecodes,
                )
            };
            let before = decoded();
            let tile = reader
                .read_region_fastpath(&mut context, &request)
                .unwrap()
                .unwrap();
            (decoded() - before, tile)
        })
    };
    let (all_strips, expected) = read_in_pool(1);
    let (on_composer, actual) = read_in_pool(4);
    assert!(all_strips > 1, "the region spans several strips");
    assert_eq!(
        on_composer, all_strips,
        "strips fanned out to other workers"
    );
    assert_eq!(actual.as_u8(), expected.as_u8());

    let reader = super::fixtures::build_test_ndpi_restart_reader(false);
    let cache = crate::TileCache::new(1024 * 1024);
    let mut context = crate::core::registry::SlideReadContext::new(Some(&cache), 8192);
    let before = test_count(Event::CpuPoolDispatches);
    reader
        .read_region_fastpath(&mut context, &request)
        .unwrap()
        .unwrap();
    assert_eq!(test_count(Event::CpuPoolDispatches) - before, 1);
}

#[test]
fn cached_ndpi_region_avoids_decoder_worker_dispatch() {
    use crate::core::execution_telemetry::{test_count, Event};
    let reader = super::fixtures::build_test_ndpi_restart_reader(false);
    let cache = crate::TileCache::new(1024 * 1024);
    let request = RegionRequest::new(0, 0, 0, (-7, -2), (77, 19));
    let mut context = crate::core::registry::SlideReadContext::new(Some(&cache), 8192);
    let expected = reader
        .read_region_fastpath(&mut context, &request)
        .unwrap()
        .unwrap();
    let before = test_count(Event::CpuPoolDispatches);
    let actual = reader
        .read_region_fastpath(&mut context, &request)
        .unwrap()
        .unwrap();
    assert_eq!(actual.as_u8(), expected.as_u8());
    assert_eq!(
        test_count(Event::CpuPoolDispatches) - before,
        0,
        "cached strip composition has no CPU codec work to dispatch"
    );
}
