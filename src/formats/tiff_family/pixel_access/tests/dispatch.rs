use super::*;
use crate::formats::tiff_family::test_support::{build_tiff_tree, SyntheticIfd, SyntheticTag};

/// One RGB tile, 16x16 for JPEG XR and otherwise 2x2. `samples` is stored as is
/// except for Deflate, whose tiles are tagged with Predictor 2.
fn rgb_sample_reader(
    bits: Option<&[u32]>,
    sample_format: Option<&[u32]>,
    compression: Compression,
    samples: &[u8],
) -> TiffPixelReader {
    let (side, compression_tag) = match compression {
        Compression::JpegXr => (16, 22610),
        Compression::Deflate => (2, 8),
        _ => (2, 1),
    };
    let mut ifd_tags = vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, side),
        SyntheticTag::long(tags::IMAGE_LENGTH, side),
        SyntheticTag::short(tags::COMPRESSION, compression_tag),
        SyntheticTag::short(tags::PHOTOMETRIC, 2),
        SyntheticTag::short(tags::SAMPLES_PER_PIXEL, 3),
        SyntheticTag::long(tags::TILE_WIDTH, side),
        SyntheticTag::long(tags::TILE_LENGTH, side),
    ];
    let payload = if compression == Compression::Deflate {
        ifd_tags.push(SyntheticTag::short(tags::PREDICTOR, 2));
        let mut encoder = ZlibEncoder::new(Vec::new(), DeflateCompression::fast());
        encoder.write_all(samples).unwrap();
        encoder.finish().unwrap()
    } else {
        samples.to_vec()
    };
    ifd_tags.push(SyntheticTag::long(
        tags::TILE_BYTE_COUNTS,
        payload.len() as u32,
    ));
    ifd_tags.push(SyntheticTag::blob_offsets(
        tags::TILE_OFFSETS,
        vec![payload],
    ));
    ifd_tags.extend(bits.map(|bits| SyntheticTag::long_array(tags::BITS_PER_SAMPLE, bits)));
    ifd_tags
        .extend(sample_format.map(|format| SyntheticTag::long_array(tags::SAMPLE_FORMAT, format)));
    let file = build_tiff_tree(&[SyntheticIfd {
        tags: ifd_tags,
        sub_ifds: Vec::new(),
    }]);
    build_tiled_reader_from_file(
        file,
        side,
        side,
        side,
        side,
        DatasetId::new(71),
        compression,
        None,
    )
}

#[test]
fn jpegxr_tiles_check_the_sample_format_of_every_sample() {
    let encoded = include_bytes!("../../../../../tests/fixtures/jxr/rgb.jxr");
    let expected =
        image::load_from_memory(include_bytes!("../../../../../tests/fixtures/jxr/rgb.ppm"))
            .unwrap()
            .into_rgb8();
    let request = TileRequest::new(0, 0, 0, 0, 0);
    let read = |format: &[u32]| {
        rgb_sample_reader(Some(&[8, 8, 8]), Some(format), Compression::JpegXr, encoded)
            .read_tile_cpu(&request)
    };

    let tile = read(&[1, 1, 1]).unwrap();
    assert_eq!(tile.data.as_u8(), Some(expected.as_raw().as_slice()));
    for format in [[3, 3, 3], [1, 1, 3]] {
        let err = read(&format).unwrap_err();
        assert!(
            err.to_string().contains("contiguous unsigned 8-bit"),
            "{format:?}: {err}"
        );
    }
}

#[test]
fn rgb16_tiles_decode_alike_from_scalar_and_per_sample_tags() {
    let samples: Vec<u16> = (0..12).map(|index| 1000 + index * 257).collect();
    let stored: Vec<u8> = samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    let differenced: Vec<u8> = samples
        .chunks(6)
        .flat_map(|row| {
            (0..6).map(move |index| match index {
                0..=2 => row[index],
                _ => row[index].wrapping_sub(row[index - 3]),
            })
        })
        .flat_map(u16::to_le_bytes)
        .collect();
    let request = TileRequest::new(0, 0, 0, 0, 0);

    for bits in [[16].as_slice(), [16, 16, 16].as_slice()] {
        for (compression, payload) in [
            (Compression::None, &stored),
            (Compression::Deflate, &differenced),
        ] {
            let reader = rgb_sample_reader(Some(bits), Some(&[1, 1, 1]), compression, payload);
            let tile = reader.read_tile_cpu(&request).unwrap();
            assert_eq!(
                tile.data.as_u16(),
                Some(samples.as_slice()),
                "{bits:?} {compression:?}"
            );
            let TileLocation::Stored(location) = reader.tiff_tile_location(&request).unwrap()
            else {
                panic!("tile should be stored");
            };
            let unit = location.single_unit().unwrap();
            assert_eq!(unit.codec().bits_per_sample(), 16);
            let raw = reader.read_raw_compressed_tile(&request).unwrap();
            assert_eq!(raw.bits_allocated(), 16);

            let ifd_id = reader.container.top_ifds()[0];
            assert_eq!(
                reader
                    .tiled_ifd_jp2k_format(ifd_id, Compression::Jp2kRgb)
                    .unwrap(),
                (16, 3, EncodedTilePhotometricInterpretation::Rgb)
            );
        }
    }
}

#[test]
fn missing_bits_per_sample_decodes_as_8_bit() {
    let samples: Vec<u8> = (0..12).collect();
    let reader = rgb_sample_reader(None, None, Compression::None, &samples);
    let tile = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap();
    assert_eq!(tile.data.as_u8(), Some(samples.as_slice()));
}

#[test]
fn mixed_sample_tags_are_rejected_instead_of_read_as_8_bit() {
    let request = TileRequest::new(0, 0, 0, 0, 0);
    let mixed_bits = Some([8, 16, 8].as_slice());
    let mixed_format = Some([1, 1, 3].as_slice());
    for (bits, format) in [(mixed_bits, None), (Some([8].as_slice()), mixed_format)] {
        for compression in [Compression::None, Compression::Deflate] {
            let reader = rgb_sample_reader(bits, format, compression, &[0; 24]);
            assert!(reader.read_tile_cpu(&request).is_err());
            assert!(reader.read_raw_compressed_tile(&request).is_err());
            assert!(matches!(
                reader.tiff_tile_location(&request),
                Err(WsiError::Unsupported { .. })
            ));
        }
    }

    let reader = rgb_sample_reader(mixed_bits, None, Compression::None, &[0; 24]);
    let ifd_id = reader.container.top_ifds()[0];
    assert!(matches!(
        reader.tiled_ifd_jp2k_format(ifd_id, Compression::Jp2kRgb),
        Err(WsiError::Unsupported { .. })
    ));

    // Signed samples stored once per sample are as unsupported as a scalar tag.
    let reader = rgb_sample_reader(Some(&[8]), Some(&[2, 2, 2]), Compression::None, &[0; 12]);
    let err = reader.read_tile_cpu(&request).unwrap_err();
    assert!(err.to_string().contains("format=2"), "{err}");
}

#[test]
fn tile_presence_distinguishes_missing_payload_from_acquired_black_pixels() {
    let tiles = [Vec::new(), encode_solid_rgb_jpeg(8, 8, [0, 0, 0])];
    let reader = build_tiled_jpeg_reader(16, 8, 8, 8, &tiles);
    assert_eq!(
        reader
            .tile_is_present(&TileRequest::new(0, 0, 0, 0, 0))
            .unwrap(),
        Some(false)
    );
    assert_eq!(
        reader
            .tile_is_present(&TileRequest::new(0, 0, 0, 1, 0))
            .unwrap(),
        Some(true)
    );
    assert!(reader
        .tile_is_present(&TileRequest::new(0, 0, 0, 2, 0))
        .is_err());
}

#[test]
fn tiled_input_bounds_account_for_every_encoded_payload_and_duplicate() {
    use crate::core::registry::ManagedSlideReader;
    let tiles = [
        encode_solid_rgb_jpeg(8, 8, [200, 10, 10]),
        encode_solid_rgb_jpeg(8, 8, [10, 200, 10]),
    ];
    let reader = build_tiled_jpeg_reader(16, 8, 8, 8, &tiles);
    let a = TileRequest::new(0, 0, 0, 0, 0);
    let b = TileRequest::new(0, 0, 0, 1, 0);
    assert_eq!(
        reader.tile_encoded_upper_bound(&a).unwrap(),
        tiles[0].len() as u64 * 2
    );
    assert_eq!(
        reader
            .tile_batch_encoded_upper_bound(&[b, a.clone(), a])
            .unwrap(),
        2 * (tiles[1].len() + 2 * tiles[0].len()) as u64
    );
    assert_eq!(reader.tile_batch_encoded_upper_bound(&[]).unwrap(), 0);
    assert!(reader
        .tile_encoded_upper_bound(&TileRequest::new(0, 0, 0, 2, 0))
        .is_err());
}

#[test]
fn read_tiles_classifies_distinct_jpeg_tiled_ifd_requests_as_batchable() {
    let tiles = [
        encode_solid_rgb_jpeg(8, 8, [200, 10, 10]),
        encode_solid_rgb_jpeg(8, 8, [10, 200, 10]),
        encode_solid_rgb_jpeg(8, 8, [10, 10, 200]),
        encode_solid_rgb_jpeg(8, 8, [220, 220, 20]),
    ];
    let reader = build_tiled_jpeg_reader(16, 16, 8, 8, &tiles);
    let reqs = [
        TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        },
        TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 1,
            row: 0,
        },
        TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 1,
        },
        TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 1,
            row: 1,
        },
    ];

    assert_eq!(
        reader.tiled_ifd_batch_compression(&reqs).unwrap(),
        Some(Compression::Jpeg)
    );

    let batched = reader.read_tiles_cpu(&reqs).unwrap();
    let controlled = reader
        .read_tiles_cpu_controlled(&reqs, &crate::ReadControl::default())
        .expect("controlled TIFF batch");
    let sequential = reqs
        .iter()
        .map(|req| reader.read_tile_cpu(req))
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(batched.len(), sequential.len());
    assert_eq!(controlled.len(), reqs.len());
    for ((batched, controlled), sequential) in
        batched.iter().zip(controlled.iter()).zip(sequential.iter())
    {
        assert_eq!((batched.width, batched.height), (8, 8));
        assert_eq!(batched.data.as_u8(), sequential.data.as_u8());
        assert_eq!(controlled.data.as_u8(), sequential.data.as_u8());
    }
}

#[test]
fn read_tiles_single_jpeg_request_matches_direct_tile_read() {
    let tiles = [encode_solid_rgb_jpeg(8, 8, [200, 10, 10])];
    let reader = build_tiled_jpeg_reader(8, 8, 8, 8, &tiles);
    let req = TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 0u32.into(),
        plane: PlaneSelection::default().into(),
        col: 0,
        row: 0,
    };

    let batched = reader.read_tiles_cpu(std::slice::from_ref(&req)).unwrap();
    let direct = reader.read_tile_cpu(&req).unwrap();

    assert_eq!(batched.len(), 1);
    assert_eq!((batched[0].width, batched[0].height), (8, 8));
    assert_eq!(batched[0].data.as_u8(), direct.data.as_u8());
}

#[test]
fn dispatch_fallbacks_and_associated_metadata_errors_are_contextual() {
    let tiles = [encode_solid_rgb_jpeg(8, 8, [200, 10, 10])];
    let mut reader = build_tiled_jpeg_reader(8, 8, 8, 8, &tiles);
    let ifd_id = reader.container.top_ifds()[0];
    let key = tile_source_key(0);
    let request = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let view = TileViewRequest::new(0usize, 0usize, 0u32, 0, 0, 8, 8);

    assert!(reader.use_display_tile_cache(&view));
    reader.layout.tile_sources.remove(&key);
    let error = reader.tile_source_for(&request).unwrap_err();
    assert!(error.to_string().contains("no tile source"));
    assert!(reader.use_display_tile_cache(&view));

    reader.layout.tile_sources.insert(
        key.clone(),
        TileSource::Stripped {
            ifd_id,
            jpeg_tables: None,
            compression: Compression::Jpeg,
            strip_offsets: vec![],
            strip_byte_counts: vec![],
        },
    );
    let error = reader
        .read_tiles_cpu(std::slice::from_ref(&request))
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("Associated stripped images cannot be read via read_tile"));

    reader.layout.tile_sources.insert(
        key.clone(),
        TileSource::TiledIfd {
            ifd_id,
            jpeg_tables: None,
            compression: Compression::None,
        },
    );
    let decoded = reader
        .read_tiles_cpu(std::slice::from_ref(&request))
        .unwrap();
    assert_eq!((decoded[0].width, decoded[0].height), (8, 8));
    assert!(reader.read_raw_compressed_display_tile(&view).is_err());

    reader.layout.tile_sources.insert(
        key.clone(),
        TileSource::SyntheticDownsample {
            base_level: 0,
            factor: 2,
        },
    );
    assert!(!reader.use_display_tile_cache(&view));
    assert!(reader.read_raw_compressed_display_tile(&view).is_err());

    reader.layout.tile_sources.insert(
        key,
        TileSource::NdpiFullDecode {
            ifd_id,
            jpeg_header: vec![],
            strip_offset: 0,
            strip_byte_count: 0,
        },
    );
    assert!(!reader.use_display_tile_cache(&view));

    reader.layout.associated_sources.insert(
        "missing-stripped".into(),
        TileSource::Stripped {
            ifd_id,
            jpeg_tables: None,
            compression: Compression::None,
            strip_offsets: vec![],
            strip_byte_counts: vec![],
        },
    );
    assert!(reader
        .read_associated("missing-stripped")
        .unwrap_err()
        .to_string()
        .contains("missing-stripped"));

    reader.layout.associated_sources.insert(
        "missing-whole".into(),
        TileSource::NdpiFullDecode {
            ifd_id,
            jpeg_header: vec![],
            strip_offset: 0,
            strip_byte_count: 0,
        },
    );
    assert!(reader
        .read_associated("missing-whole")
        .unwrap_err()
        .to_string()
        .contains("missing-whole"));

    reader.layout.associated_sources.insert(
        "missing-tiled".into(),
        TileSource::TiledIfd {
            ifd_id,
            jpeg_tables: None,
            compression: Compression::Jpeg,
        },
    );
    assert!(reader
        .read_associated("missing-tiled")
        .unwrap_err()
        .to_string()
        .contains("missing-tiled"));

    reader.layout.associated_sources.insert(
        "missing-external".into(),
        TileSource::ExternalJpeg {
            path: reader.container.path().with_extension("missing.jpg"),
        },
    );
    assert!(reader
        .read_associated("missing-external")
        .unwrap_err()
        .to_string()
        .contains("failed to read external JPEG"));
}

#[test]
fn repeated_tiff_cpu_requests_share_decoded_pixels_in_request_order() {
    let reader = build_tiled_jpeg_reader(
        16,
        8,
        8,
        8,
        &[
            encode_solid_rgb_jpeg(8, 8, [200, 10, 10]),
            encode_solid_rgb_jpeg(8, 8, [10, 200, 10]),
        ],
    );
    let requests = [1, 0, 1].map(|col| TileRequest::new(0, 0, 0, col, 0));
    let tiles = reader.read_tiles_cpu(&requests).unwrap();

    assert_eq!(tiles.len(), requests.len());
    for (tile, request) in tiles.iter().zip(&requests) {
        assert_eq!(tile.as_u8(), reader.read_tile_cpu(request).unwrap().as_u8());
    }
    assert_ne!(tiles[0].as_u8(), tiles[1].as_u8());
    assert!(Arc::ptr_eq(
        &tiles[0].pixels_arc().unwrap(),
        &tiles[2].pixels_arc().unwrap()
    ));
}

#[test]
fn subtile_batches_decode_each_stored_tile_once_with_a_one_tile_cache() {
    // Two 8x8 stored tiles side by side, each painted as 2x2 cells of 4x4.
    let mut reader = build_tiled_jpeg_reader(
        16,
        8,
        8,
        8,
        &[
            encode_solid_rgb_jpeg(8, 8, [200, 10, 10]),
            encode_solid_rgb_jpeg(8, 8, [10, 200, 10]),
        ],
    );
    let ifd_id = reader.container.top_ifds()[0];
    reader.layout.tile_sources.insert(
        tile_source_key(0),
        TileSource::TiledIfdSubtiles {
            ifd_id,
            jpeg_tables: None,
            compression: Compression::Jpeg,
            subtiles_per_tile: 2,
        },
    );
    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Irregular {
        tile_advance: (4.0, 4.0),
        extra_tiles: (0, 0, 0, 0),
        tiles: (0..4)
            .flat_map(|col| (0..2).map(move |row| ((col, row), TileEntry::new((0.0, 0.0), (4, 4)))))
            .collect(),
    };
    // Eviction would decode tile 0 again and replace the blue stand-in with red.
    reader.full_decode_cache = FullDecodeCache::new(8 * 8 * 3);
    let stand_in = [10, 10, 200];
    reader.full_decode_cache.put(
        FullDecodeKey::StoredTile { ifd_id, index: 0 },
        Arc::new(
            CpuTile::from_u8_interleaved(8, 8, 3, ColorSpace::Rgb, stand_in.repeat(64)).unwrap(),
        ),
    );

    // Row-major cells alternate between the two stored tiles.
    let requests: Vec<_> = (0..2)
        .flat_map(|row| (0..4).map(move |col| TileRequest::new(0, 0, 0, col, row)))
        .collect();
    let tiles = reader.read_tiles_cpu(&requests).unwrap();

    assert_eq!(tiles.len(), requests.len());
    for (tile, request) in tiles.iter().zip(&requests) {
        let pixels = tile.as_u8().unwrap();
        assert_eq!((tile.width, tile.height), (4, 4));
        if request.col < 2 {
            assert_eq!(pixels, stand_in.repeat(16), "cell {request:?}");
        } else {
            assert!(
                pixels
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .all(|rgb| rgb[1] > 150 && rgb[0] < 60),
                "cell {request:?} is not the green stored tile"
            );
        }
    }
}

#[test]
fn mixed_batch_declines_a_missing_tile_before_reading_payloads() {
    let file = build_tiled_encoded_tiff(16, 8, 8, 8, &[vec![1, 2, 3], Vec::new()], 33004, 3, 2);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    // Keep the parsed directory readable while making any payload read fail.
    container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap();
    container
        .get_u64_array(ifd_id, tags::TILE_BYTE_COUNTS)
        .unwrap();
    let layout = single_series_layout(
        DatasetId::new(33),
        vec![regular_level(16, 8, 8, 8)],
        HashMap::from([(
            tile_source_key(0),
            TileSource::TiledIfd {
                ifd_id,
                jpeg_tables: None,
                compression: Compression::Jp2kRgb,
            },
        )]),
    );
    let reader = TiffPixelReader::new(container, layout);
    file.as_file().set_len(0).unwrap();
    let requests = [
        TileRequest::new(0, 0, 0, 0, 0),
        TileRequest::new(0, 0, 0, 1, 0),
    ];
    assert!(reader
        .decode_tiled_ifd_mixed_batch(&requests)
        .expect("a sparse batch must decline before reading any payload")
        .is_none());
}

#[test]
fn jp2k_batch_preserves_request_order_with_a_missing_tile() {
    let encoded = [
        include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec(),
        Vec::new(),
        include_bytes!("../../../../../tests/fixtures/jp2k/rgb_rct.j2k").to_vec(),
    ];
    let expected = [
        load_fixture_rgb(include_bytes!(
            "../../../../../tests/fixtures/jp2k/rgb_nomct.ppm"
        )),
        load_fixture_rgb(include_bytes!(
            "../../../../../tests/fixtures/jp2k/rgb_rct.ppm"
        )),
    ];
    let (width, height) = expected[0].dimensions();
    let reader = build_tiled_encoded_reader(
        width * 3,
        height,
        width,
        height,
        &encoded,
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    for columns in [[2, 0, 2], [2, 1, 0]] {
        let requests = columns.map(|col| TileRequest::new(0, 0, 0, col, 0));
        let tiles = reader.read_tiles_cpu(&requests).unwrap();
        assert_eq!(tiles.len(), requests.len());
        for (col, tile) in columns.into_iter().zip(tiles) {
            assert_eq!((tile.width(), tile.height()), (width, height));
            if col == 1 {
                assert!(tile.as_u8().unwrap().iter().all(|&value| value == 0));
            } else {
                assert_eq!(tile.as_u8().unwrap(), expected[col as usize / 2].as_raw());
            }
        }
    }
}

#[test]
fn malformed_jp2k_batch_preserves_tile_request_context() {
    let reader = build_tiled_encoded_reader(
        8,
        8,
        8,
        8,
        &[vec![1, 2, 3, 4]],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    let request = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let error = reader.read_tiles_cpu(&[request]).unwrap_err();
    assert!(matches!(error, WsiError::TileRead { col: 0, row: 0, .. }));
}

#[test]
fn tiled_ifd_raw_passthrough_reports_layout_and_table_errors() {
    let jpeg_tiles = [encode_solid_rgb_jpeg(8, 8, [200, 10, 10])];
    let mut jpeg_reader = build_tiled_jpeg_reader(8, 8, 8, 8, &jpeg_tiles);
    let ifd_id = *jpeg_reader.container.top_ifds().first().unwrap();

    let err = jpeg_reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, 1, 0), ifd_id, None)
        .unwrap_err();
    assert!(err.to_string().contains("tile (1,0) out of range"));

    jpeg_reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::WholeLevel {
        width: 8,
        height: 8,
        virtual_tile_width: 8,
        virtual_tile_height: 8,
    };
    let err = jpeg_reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0), ifd_id, None)
        .unwrap_err();
    assert!(err.to_string().contains("does not use WholeLevel layout"));

    let mut short_jpeg_reader = build_tiled_jpeg_reader(8, 8, 8, 8, &jpeg_tiles);
    let ifd_id = *short_jpeg_reader.container.top_ifds().first().unwrap();
    short_jpeg_reader.layout.dataset.scenes[0].series[0].levels[0].dimensions = (16, 8);
    short_jpeg_reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout =
        TileLayout::Regular {
            tile_width: 8,
            tile_height: 8,
            tiles_across: 2,
            tiles_down: 1,
        };
    let err = short_jpeg_reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, 1, 0), ifd_id, None)
        .unwrap_err();
    assert!(err.to_string().contains("tile index 1 out of range"));

    let empty_jpeg_reader = build_tiled_jpeg_reader(8, 8, 8, 8, &[Vec::new()]);
    let ifd_id = *empty_jpeg_reader.container.top_ifds().first().unwrap();
    let err = empty_jpeg_reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0), ifd_id, None)
        .unwrap_err();
    assert!(err.to_string().contains("empty TIFF tiles"));

    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let mut short_jp2k_reader =
        build_tiled_encoded_reader(8, 8, 8, 8, &[codestream], Compression::Jp2kRgb, 33004, 3, 2);
    let ifd_id = *short_jp2k_reader.container.top_ifds().first().unwrap();
    short_jp2k_reader.layout.dataset.scenes[0].series[0].levels[0].dimensions = (16, 8);
    short_jp2k_reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout =
        TileLayout::Regular {
            tile_width: 8,
            tile_height: 8,
            tiles_across: 2,
            tiles_down: 1,
        };
    let err = short_jp2k_reader
        .read_tiled_ifd_raw_jp2k_tile(
            &TileRequest::new(0usize, 0usize, 0u32, 1, 0),
            ifd_id,
            Compression::Jp2kRgb,
        )
        .unwrap_err();
    assert!(err.to_string().contains("tile index 1 out of range"));

    let empty_jp2k_reader =
        build_tiled_encoded_reader(8, 8, 8, 8, &[Vec::new()], Compression::Jp2kRgb, 33004, 3, 2);
    let ifd_id = *empty_jp2k_reader.container.top_ifds().first().unwrap();
    let err = empty_jp2k_reader
        .read_tiled_ifd_raw_jp2k_tile(
            &TileRequest::new(0usize, 0usize, 0u32, 0, 0),
            ifd_id,
            Compression::Jp2kRgb,
        )
        .unwrap_err();
    assert!(err.to_string().contains("empty TIFF tiles"));

    let err = empty_jp2k_reader
        .decode_tiled_ifd_jpeg_batch(&[TileRequest::new(0usize, 0usize, 0u32, 0, 0)])
        .unwrap_err();
    assert!(err.to_string().contains("non-JPEG tile source"));
}

#[test]
fn tiled_ifd_raw_edge_tiles_report_the_stored_image_and_mark_the_tile() {
    let jpeg = build_tiled_jpeg_reader(12, 10, 16, 16, &[encode_solid_rgb_jpeg(16, 16, [9, 9, 9])]);
    let ifd_id = *jpeg.container.top_ifds().first().unwrap();
    let req = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let raw = jpeg
        .read_tiled_ifd_raw_jpeg_tile(&req, ifd_id, None)
        .unwrap();
    assert_eq!((raw.width(), raw.height()), (16, 16));
    assert_eq!(raw.tile_region(), PixelRect::new(0, 0, 12, 10));
    let TileLocation::Stored(stored) = jpeg.tiff_tile_location(&req).unwrap() else {
        panic!("edge tile should be stored");
    };
    let unit = stored.single_unit().unwrap();
    assert_eq!(unit.stored_size(), (raw.width(), raw.height()));
    assert_eq!(unit.source_region(), raw.tile_region());

    let short = build_tiled_jpeg_reader(12, 10, 16, 16, &[encode_solid_rgb_jpeg(8, 8, [9, 9, 9])]);
    let ifd_id = *short.container.top_ifds().first().unwrap();
    let err = short
        .read_tiled_ifd_raw_jpeg_tile(&req, ifd_id, None)
        .unwrap_err();
    assert!(
        err.to_string().contains("smaller than its 12x10 tile"),
        "{err}"
    );

    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let jp2k = build_tiled_encoded_reader(
        12,
        10,
        16,
        12,
        &[codestream],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    let ifd_id = *jp2k.container.top_ifds().first().unwrap();
    let raw = jp2k
        .read_tiled_ifd_raw_jp2k_tile(&req, ifd_id, Compression::Jp2kRgb)
        .unwrap();
    assert_eq!((raw.width(), raw.height()), (16, 12));
    assert_eq!(raw.tile_region(), PixelRect::new(0, 0, 12, 10));

    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let exact = build_tiled_encoded_reader(
        16,
        12,
        16,
        12,
        &[codestream],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    let ifd_id = *exact.container.top_ifds().first().unwrap();
    let raw = exact
        .read_tiled_ifd_raw_jp2k_tile(&req, ifd_id, Compression::Jp2kRgb)
        .unwrap();
    assert_eq!(raw.tile_region(), PixelRect::new(0, 0, 16, 12));
}

#[test]
fn tiled_ifd_levels_past_u32_keep_whole_tiles_and_check_their_index() {
    let jpeg_tiles = [encode_solid_rgb_jpeg(8, 8, [200, 10, 10])];
    let mut reader = build_tiled_jpeg_reader(8, 8, 8, 8, &jpeg_tiles);
    let ifd_id = reader.container.top_ifds()[0];
    let level = &mut reader.layout.dataset.scenes[0].series[0].levels[0];
    level.dimensions = (1 << 32, 8);
    level.tile_layout = TileLayout::Regular {
        tile_width: 8,
        tile_height: 8,
        tiles_across: 1 << 29,
        tiles_down: 1,
    };

    let first = TileRequest::new(0, 0, 0, 0, 0);
    let tile = reader.read_tile_cpu(&first).unwrap();
    assert_eq!((tile.width, tile.height), (8, 8));
    let last = TileRequest::new(0, 0, 0, (1 << 29) - 1, 0);
    assert_eq!(
        reader
            .tiled_ifd_tile_index_and_dimensions(&last, ifd_id)
            .unwrap(),
        ((1 << 29) - 1, 8, 8)
    );

    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Regular {
        tile_width: 8,
        tile_height: 8,
        tiles_across: u64::MAX,
        tiles_down: 2,
    };
    let err = reader
        .tiled_ifd_tile_index_and_dimensions(&TileRequest::new(0, 0, 0, 1, 1), ifd_id)
        .unwrap_err();
    assert!(matches!(err, WsiError::TileRead { col: 1, row: 1, .. }));
    assert!(err.to_string().contains("tile index overflows"), "{err}");
}

#[test]
fn tiled_ifd_irregular_layout_uses_tiff_grid_metadata_for_missing_tile_index() {
    let jpeg_tiles = [encode_solid_rgb_jpeg(8, 8, [200, 10, 10])];
    let mut reader = build_tiled_jpeg_reader(8, 8, 8, 8, &jpeg_tiles);
    let ifd_id = *reader.container.top_ifds().first().unwrap();
    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Irregular {
        tile_advance: (8.0, 8.0),
        extra_tiles: (0, 0, 0, 0),
        tiles: HashMap::from([
            ((0, 0), TileEntry::new((0.0, 0.0), (8, 8))),
            ((-1, 0), TileEntry::new((-8.0, 0.0), (8, 8))),
        ]),
    };

    let raw = reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0), ifd_id, None)
        .expect("irregular tile should resolve through TIFF grid metadata");
    assert_eq!((raw.width(), raw.height()), (8, 8));

    let err = reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, 1, 0), ifd_id, None)
        .unwrap_err();
    assert!(err.to_string().contains("no irregular tile at (1,0)"));

    let err = reader
        .read_tiled_ifd_raw_jpeg_tile(&TileRequest::new(0usize, 0usize, 0u32, -1, 0), ifd_id, None)
        .unwrap_err();
    assert!(err
        .to_string()
        .contains("irregular tile row/col out of range for TIFF tile grid"));
}

#[test]
fn sparse_philips_and_generic_tiles_preserve_transparency_in_single_and_batch_reads() {
    for vendor in ["philips", "generic-tiff", "aperio"] {
        let mut reader = build_tiled_jpeg_reader(8, 8, 8, 8, &[Vec::new()]);
        reader
            .layout
            .dataset
            .properties
            .insert("openslide.vendor", vendor);
        let request = TileRequest::new(0, 0, 0, 0, 0);
        let single = reader.read_tile_cpu(&request).unwrap();
        let batch = reader.read_tiles_cpu(&[request]).unwrap();
        let channels = if vendor == "aperio" { 3 } else { 4 };
        for tile in std::iter::once(&single).chain(&batch) {
            assert_eq!(tile.channels, channels, "sparse {vendor} channel contract");
            assert_eq!(
                tile.data.as_u8().unwrap(),
                vec![0; 8 * 8 * channels as usize]
            );
        }
    }
}

fn stripped_level_sample(strip: u8, row: u8, x: u32) -> u8 {
    (x as u8).wrapping_add(strip * 50 + row)
}

/// Both tiles across the 300-pixel width share each strip.
fn build_stripped_level_tiff() -> NamedTempFile {
    let strips: Vec<Vec<u8>> = (0..2u8)
        .map(|strip| {
            let raw: Vec<u8> = (0..2u8)
                .flat_map(|row| (0..300).map(move |x| stripped_level_sample(strip, row, x)))
                .collect();
            let mut encoder = ZlibEncoder::new(Vec::new(), DeflateCompression::fast());
            encoder.write_all(&raw).unwrap();
            encoder.finish().unwrap()
        })
        .collect();
    build_multi_stripped_tiff(300, 4, 2, &strips, 8, 1, 1)
}

fn stripped_level_reader(
    file: &NamedTempFile,
    edit_source: impl FnOnce(&mut TileSource),
) -> TiffPixelReader {
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    let mut source = stripped_level_source(&container, ifd_id, Compression::Deflate, None, 2);
    edit_source(&mut source);
    let layout = single_series_layout(
        DatasetId::new(41),
        vec![regular_level(300, 4, 256, 256)],
        HashMap::from([(tile_source_key(0), source)]),
    );
    TiffPixelReader::new(container, layout)
}

#[test]
fn stripped_level_tiles_share_each_decoded_strip() {
    let file = build_stripped_level_tiff();
    let reader = stripped_level_reader(&file, |_| {});
    let ifd_id = reader.container.top_ifds()[0];

    let left = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap();
    let expected_left: Vec<u8> = (0..2u8)
        .flat_map(|strip| (0..2u8).map(move |row| (strip, row)))
        .flat_map(|(strip, row)| (0..256).map(move |x| stripped_level_sample(strip, row, x)))
        .collect();
    assert_eq!(left.as_u8().unwrap(), expected_left);

    // The stand-in proves the right tile reuses cached strip 0.
    let stand_in = vec![7u8; 300 * 2];
    reader.full_decode_cache.put(
        FullDecodeKey::Strip { ifd_id, index: 0 },
        Arc::new(CpuTile::from_u8_interleaved(300, 2, 1, ColorSpace::Grayscale, stand_in).unwrap()),
    );
    let right = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 1, 0))
        .unwrap();

    assert_eq!((right.width, right.height), (44, 4));
    let pixels = right.as_u8().unwrap();
    assert_eq!(&pixels[..88], &[7u8; 88][..]);
    let strip1_rows: Vec<u8> = (0..2u8)
        .flat_map(|row| (256..300).map(move |x| stripped_level_sample(1, row, x)))
        .collect();
    assert_eq!(&pixels[88..], strip1_rows.as_slice());
}

#[test]
fn stripped_level_reads_only_intersecting_strips_and_reports_the_first_bad_one() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build()
        .unwrap();
    let pixels: Vec<_> = (0..517)
        .flat_map(|y| (0..277).flat_map(move |x| [x as u8, y as u8, (x ^ y) as u8]))
        .collect();
    for compression in [5, 8] {
        let strips: Vec<_> = pixels
            .chunks(97 * 277 * 3)
            .enumerate()
            .map(|(i, bytes)| {
                if i < 2 {
                    return vec![0];
                }
                if compression == 5 {
                    weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                        .encode(bytes)
                        .unwrap()
                } else {
                    let mut encoder = ZlibEncoder::new(Vec::new(), DeflateCompression::fast());
                    encoder.write_all(bytes).unwrap();
                    encoder.finish().unwrap()
                }
            })
            .collect();
        let file = build_multi_stripped_tiff(277, 517, 97, &strips, compression, 3, 2);
        let slide = crate::Slide::open(file.path()).unwrap();
        let area = region_request(0, 0, 0, PlaneSelection::default(), 0, 256, 277, 261);
        let actual = slide.read_region(&area).unwrap();
        assert_eq!(actual.as_u8().unwrap(), &pixels[256 * 277 * 3..]);
        let err = pool
            .install(|| {
                slide
                    .source()
                    .read_tile_cpu(&TileRequest::new(0, 0, 0, 1, 0))
            })
            .unwrap_err();
        assert!(err.to_string().contains("strip 0:"), "{err}");
    }
}

#[test]
fn stripped_level_reports_inconsistent_sources_as_tile_errors() {
    fn set_compression(source: &mut TileSource, value: Compression) {
        if let TileSource::StrippedLevel { compression, .. } = source {
            *compression = value;
        }
    }
    fn truncate_strip_table(source: &mut TileSource) {
        if let TileSource::StrippedLevel {
            strip_offsets,
            strip_byte_counts,
            ..
        } = source
        {
            strip_offsets.truncate(1);
            strip_byte_counts.truncate(1);
        }
    }
    let file = build_stripped_level_tiff();
    type SourceEdit = Box<dyn FnOnce(&mut TileSource)>;
    let cases: [(&str, SourceEdit); 4] = [
        (
            "missing from the strip table",
            Box::new(truncate_strip_table),
        ),
        (
            "zero rows per strip",
            Box::new(|source| {
                if let TileSource::StrippedLevel { rows_per_strip, .. } = source {
                    *rows_per_strip = 0;
                }
            }),
        ),
        (
            "cannot decode Jp2kRgb strips",
            Box::new(|source| set_compression(source, Compression::Jp2kRgb)),
        ),
        (
            "byte limit",
            Box::new(|source| {
                if let TileSource::StrippedLevel {
                    strip_byte_counts, ..
                } = source
                {
                    strip_byte_counts[0] = MAX_COMPRESSED_INPUT_BYTES + 1;
                }
            }),
        ),
    ];
    for (expected, edit) in cases {
        let reader = stripped_level_reader(&file, edit);
        let err = reader
            .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{expected}: {err}");
    }

    let reader = stripped_level_reader(&file, |_| {});
    let ifd_id = reader.container.top_ifds()[0];
    let gray = |width| {
        Arc::new(
            CpuTile::from_u8_interleaved(
                width,
                2,
                1,
                ColorSpace::Grayscale,
                vec![0; width as usize * 2],
            )
            .unwrap(),
        )
    };
    reader
        .full_decode_cache
        .put(FullDecodeKey::Strip { ifd_id, index: 0 }, gray(10));
    let err = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap_err();
    assert!(err.to_string().contains("expected 300x2"), "{err}");

    reader
        .full_decode_cache
        .put(FullDecodeKey::Strip { ifd_id, index: 0 }, gray(300));
    reader.full_decode_cache.put(
        FullDecodeKey::Strip { ifd_id, index: 1 },
        Arc::new(
            CpuTile::from_u8_interleaved(300, 2, 3, ColorSpace::Rgb, vec![0; 300 * 2 * 3]).unwrap(),
        ),
    );
    let err = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap_err();
    assert!(err.to_string().contains("other strips as"), "{err}");
}
