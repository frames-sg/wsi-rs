use super::super::super::ndpi_core::NdpiJpegSource;
use super::super::*;
use super::fixtures::*;

fn build_ndpi_mcu_word_tiff(low: &[u32], high: &[u32]) -> NamedTempFile {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&le_u16(42));
    let first_ifd_pos = buf.len();
    buf.extend_from_slice(&le_u32(0));

    let low_offset = append_optional_u32_array(&mut buf, low);
    let high_offset = append_optional_u32_array(&mut buf, high);
    let ifd_offset = buf.len() as u32;
    buf[first_ifd_pos..first_ifd_pos + 4].copy_from_slice(&le_u32(ifd_offset));
    append_ifd_tags(
        &mut buf,
        vec![
            (256, 4, 1, le_u32(1)),
            (257, 4, 1, le_u32(1)),
            (
                65426,
                4,
                low.len() as u32,
                u32_array_offset_or_inline_value(low, low_offset),
            ),
            (
                65432,
                4,
                high.len() as u32,
                u32_array_offset_or_inline_value(high, high_offset),
            ),
        ],
    );
    temp_tiff_from_buffer(&buf)
}

#[test]
fn ndpi_mcu_starts_combine_low_and_high_words() {
    let file = build_ndpi_mcu_word_tiff(&[5, 7], &[1, 2]);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    let reader = TiffPixelReader::new(
        Arc::clone(&container),
        single_series_layout(DatasetId::new(1), vec![], HashMap::new()),
    );

    let starts = reader
        .ndpi_mcu_starts(ifd_id, 8, u64::MAX)
        .expect("combine NDPI MCU-start words");
    assert!(starts.iter().eq([0x1_0000_0005, 0x2_0000_0007]));

    let mismatch = build_ndpi_mcu_word_tiff(&[5, 7], &[1]);
    let container = Arc::new(TiffContainer::open(mismatch.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    let reader = TiffPixelReader::new(
        Arc::clone(&container),
        single_series_layout(DatasetId::new(2), vec![], HashMap::new()),
    );
    let error = reader
        .ndpi_mcu_starts(ifd_id, 8, u64::MAX)
        .expect_err("mismatched high-word count must fail");
    assert!(error.to_string().contains("high MCU-start count"));
}

#[test]
fn split_mcu_offsets_cross_4_gib_without_caching_another_table() {
    // File-absolute offsets start eight bytes before the low word wraps.
    let low: Vec<_> = (0..256u32).map(|i| (i * 16).wrapping_sub(8)).collect();
    let mut high = [1; 256];
    high[0] = 0;
    let file = build_ndpi_mcu_word_tiff(&low, &high);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    let reader = TiffPixelReader::new(
        container,
        single_series_layout(DatasetId::new(1), vec![], HashMap::new()),
    );
    for (col, expected) in [(0, (8, 24)), (1, (24, 40)), (255, (4088, 4096))] {
        let key = NdpiStripKey {
            ifd_id,
            col,
            native_row: 0,
            scale_denom: 1,
        };
        let range = reader
            .ndpi_restart_segment(ifd_id, 256, (1u64 << 32) - 16, 4096, key)
            .unwrap()
            .unwrap();
        assert_eq!(range, expected);
    }
    let cache = reader.ndpi_mcu_starts_cache.lock().unwrap();
    assert!(
        (1..=128).contains(&cache.current_bytes()),
        "only the offset base is needed"
    );
}

#[test]
fn ndpi_jpeg_tile_payload_rejects_malformed_strip_metadata() {
    let reader = build_test_ndpi_restart_reader(false);
    let req = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let source = ndpi_jpeg_source(reader.tile_source_for(&req).unwrap());
    let key = NdpiStripKey {
        ifd_id: source.ifd_id,
        col: 0,
        native_row: 0,
        scale_denom: 1,
    };

    for (source, key, expected) in [
        (
            source,
            NdpiStripKey {
                native_row: 2,
                ..key
            },
            "strip row 2 out of range",
        ),
        (
            source,
            NdpiStripKey { col: 2, ..key },
            "strip column 2 out of range",
        ),
        (
            NdpiJpegSource {
                tiles_down: 10,
                ..source
            },
            NdpiStripKey {
                native_row: 3,
                ..key
            },
            "MCU-starts index",
        ),
        (
            NdpiJpegSource {
                strip_byte_count: 0,
                ..source
            },
            key,
            "exceeds strip byte count 0",
        ),
        (
            NdpiJpegSource {
                jpeg_header: &[],
                ..source
            },
            key,
            "JPEG header is empty",
        ),
    ] {
        let err = reader
            .ndpi_jpeg_tile_payload(&req, source, key, (64, 8), (128, 16))
            .err()
            .unwrap_or_else(|| panic!("payload should be rejected with {expected:?}"));
        assert!(
            err.to_string().contains(expected),
            "expected {expected:?}, got {err}"
        );
    }
}

#[test]
fn ndpi_restart_reads_keep_native_tile_sizes_in_a_level_wider_than_u32() {
    let reference = build_test_ndpi_restart_reader(false);
    let mut reader = build_test_ndpi_restart_reader(false);
    reader.layout.dataset.scenes[0].series[0].levels[0].dimensions = ((1 << 32) + 1, 16);

    for col in 0..2 {
        let expected = read_test_ndpi_level0_tile(&reference, col, 1);
        let actual = read_test_ndpi_level0_tile(&reader, col, 1);
        assert_eq!((actual.width, actual.height), (64, 8), "column {col}");
        assert_eq!(actual.as_u8(), expected.as_u8(), "column {col}");
    }
}

#[test]
fn ndpi_jpeg_tile_payload_accepts_relative_and_file_absolute_mcu_starts() {
    let colors = [[240, 20, 20], [20, 220, 20], [20, 20, 230], [220, 220, 30]];
    for mode in [TestMcuStartsMode::Relative, TestMcuStartsMode::FileAbsolute] {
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
        let req = TileRequest::new(0usize, 0usize, 0u32, 0, 0);

        let payload = reader
            .ndpi_jpeg_tile_payload(
                &req,
                ndpi_jpeg_source(reader.tile_source_for(&req).unwrap()),
                NdpiStripKey {
                    ifd_id,
                    col: 0,
                    native_row: 0,
                    scale_denom: 1,
                },
                (64, 8),
                (128, 16),
            )
            .unwrap();

        assert!(payload.jpeg.starts_with(&[0xFF, 0xD8]));
        if matches!(mode, TestMcuStartsMode::FileAbsolute) {
            let cached = reader
                .ndpi_mcu_starts_cache
                .lock()
                .unwrap()
                .first_base()
                .expect("MCU starts were cached");
            assert_eq!(cached, strip_offset);
            let starts = reader
                .ndpi_mcu_starts(ifd_id, strip_offset, strip_byte_count)
                .unwrap();
            assert!(starts.iter().all(|start| start < strip_byte_count));
        }
    }
}

#[test]
fn relative_mcu_starts_borrow_the_validated_tiff_index_with_any_cache_budget() {
    let colors = [[240, 20, 20], [20, 220, 20], [20, 20, 230], [220, 220, 30]];
    let (file, _, strip_byte_count, strip_offset) =
        build_ndpi_scan_data_tiff_from_blobs_with_mcu_mode_and_offset(
            128,
            16,
            &colors,
            false,
            TestMcuStartsMode::Relative,
        );
    for cache in [
        crate::CacheConfig::default(),
        crate::CacheConfig::default().with_shared_tile_bytes(0),
        crate::CacheConfig::default().with_shared_tile_bytes(1),
    ] {
        let container = Arc::new(TiffContainer::open(file.path()).unwrap());
        let ifd_id = container.top_ifds()[0];
        let reader = TiffPixelReader::new_with_cache_config(
            Arc::clone(&container),
            single_series_layout(DatasetId::new(1), vec![], HashMap::new()),
            cache,
        );
        let original = container.get_u64_array(ifd_id, 65426).unwrap();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        for _ in 0..3 {
                            let starts = reader
                                .ndpi_mcu_starts(ifd_id, strip_offset, strip_byte_count)
                                .unwrap();
                            assert!(starts.iter().eq(original.iter().copied()));
                            assert_eq!(
                                starts.low.as_ptr(),
                                original.as_ptr(),
                                "relative offsets must reuse the immutable TIFF allocation"
                            );
                        }
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap();
            }
        });
        let mut offsets = reader.ndpi_mcu_starts_cache.lock().unwrap();
        assert!(offsets.current_bytes() <= 256);
        if cache.shared_tile_bytes.is_none() {
            assert_eq!(
                offsets.get(&(ifd_id, strip_offset, strip_byte_count)),
                Some(0)
            );
        } else {
            assert_eq!(offsets.current_bytes(), 0);
        }
    }
}

#[test]
fn mcu_offset_normalization_agrees_across_cache_profiles_and_revisits() {
    let colors = [[240, 20, 20], [20, 220, 20], [20, 20, 230], [220, 220, 30]];
    for mode in [TestMcuStartsMode::Relative, TestMcuStartsMode::FileAbsolute] {
        let (file, _, bytes, offset) =
            build_ndpi_scan_data_tiff_from_blobs_with_mcu_mode_and_offset(
                128, 16, &colors, false, mode,
            );
        let mut expected = None;
        for budget in [0, 1, 512, 1024 * 1024] {
            let container = Arc::new(TiffContainer::open(file.path()).unwrap());
            let ifd = container.top_ifds()[0];
            let reader = TiffPixelReader::new_with_cache_config(
                container,
                single_series_layout(DatasetId::new(1), vec![], HashMap::new()),
                crate::CacheConfig::default().with_shared_tile_bytes(budget),
            );
            for _ in 0..3 {
                let starts = reader.ndpi_mcu_starts(ifd, offset, bytes).unwrap();
                let values = expected.get_or_insert_with(|| starts.iter().collect::<Vec<_>>());
                assert!(starts.iter().eq(values.iter().copied()));
            }
            let cache = reader.ndpi_mcu_starts_cache.lock().unwrap();
            assert!(cache.current_bytes() <= cache.max_bytes());
        }
    }
}
