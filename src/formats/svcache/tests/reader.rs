use super::*;

#[test]
fn svcache_round_trips_single_tile() {
    let mut payload = tempfile::tempfile().unwrap();
    let tile =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![10_u8, 20_u8, 30_u8]).unwrap();
    let tile_meta = write_tile_payload(&mut payload, &tile).unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("roundtrip.svcache");
    let metadata = single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(tile_meta)]);
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    let backend = SvcacheBackend;
    let reader = backend.open(&out_path).unwrap();
    let decoded = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();

    assert_eq!(decoded.data.as_u8().unwrap(), &[10, 20, 30]);

    // Persisted dataset IDs depend on the path and the metadata bytes on disk.
    let stored = std::fs::read(&out_path).unwrap();
    let metadata_len = u64::from_le_bytes(stored[8..16].try_into().unwrap());
    let metadata_end = 16 + usize::try_from(metadata_len).unwrap();
    let digest = Sha256::new()
        .chain_update(out_path.to_string_lossy().as_bytes())
        .chain_update(Sha256::digest(&stored[16..metadata_end]))
        .finalize();
    assert_eq!(
        reader.dataset().id,
        DatasetId::new(u128::from_le_bytes(digest[..16].try_into().unwrap()))
    );
}

#[test]
fn svcache_sparse_level_reports_missing_tile() {
    let payload = tempfile::tempfile().unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("sparse.svcache");
    let metadata = single_level_svcache_metadata(source.path(), false, 2, 1, vec![None, None]);
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    let backend = SvcacheBackend;
    let reader = backend.open(&out_path).unwrap();
    let err = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 1,
            row: 0,
        })
        .unwrap_err();

    assert!(
        err.to_string().contains(".svcache tile not populated"),
        "unexpected error: {err}"
    );
}

#[test]
fn svcache_reader_covers_batch_associated_bounds_and_payload_failures() {
    let mut payload = tempfile::tempfile().unwrap();
    let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![10, 20, 30]).unwrap();
    let tile_meta = write_tile_payload(&mut payload, &tile).unwrap();
    let associated_meta = write_tile_payload(&mut payload, &tile).unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("reader.svcache");
    let mut metadata =
        single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(tile_meta)]);
    metadata.associated.push(AssociatedMeta {
        name: "label".into(),
        dimensions: (1, 1),
        tile: associated_meta,
        icc_profile_blob: None,
    });
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    let reader = SvcacheBackend.open(&out_path).unwrap();
    assert_eq!(reader.dataset().scenes.len(), 1);
    let request = TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 0u32.into(),
        plane: PlaneSelection::default().into(),
        col: 0,
        row: 0,
    };
    let batch = reader
        .read_tiles_cpu(std::slice::from_ref(&request))
        .unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(
        reader
            .read_associated("label")
            .unwrap()
            .data
            .as_u8()
            .unwrap(),
        &[10, 20, 30]
    );
    assert!(matches!(
        reader.read_associated("missing"),
        Err(WsiError::AssociatedImageNotFound(_))
    ));
    for invalid in [
        TileRequest {
            scene: 1usize.into(),
            ..request.clone()
        },
        TileRequest {
            col: -1,
            ..request.clone()
        },
        TileRequest {
            col: 1,
            ..request.clone()
        },
    ] {
        assert!(reader.read_tile_cpu(&invalid).is_err());
    }

    let corrupt_path = out_dir.path().join("checksum.svcache");
    let mut corrupt_payload = tempfile::tempfile().unwrap();
    let mut corrupt_meta = write_tile_payload(&mut corrupt_payload, &tile).unwrap();
    corrupt_meta.sha256 = "0".repeat(64);
    let corrupt_metadata =
        single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(corrupt_meta)]);
    write_svcache_file(&corrupt_path, &corrupt_metadata, corrupt_payload).unwrap();
    let corrupt_reader = SvcacheBackend.open(&corrupt_path).unwrap();
    assert!(corrupt_reader
        .read_tile_cpu(&request)
        .unwrap_err()
        .to_string()
        .contains("checksum mismatch"));

    let codec_path = out_dir.path().join("codec.svcache");
    let mut codec_payload = tempfile::tempfile().unwrap();
    codec_payload.write_all(&[0]).unwrap();
    let codec_meta = TileMeta {
        payload_offset: 0,
        payload_len: 1,
        decoded_len: 3,
        width: 1,
        height: 1,
        channels: 3,
        color_space: ColorSpaceMeta::Rgb,
        codec: PayloadCodec::Zstd,
        sha256: format!("{:x}", Sha256::digest([0])),
    };
    let codec_metadata =
        single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(codec_meta)]);
    write_svcache_file(&codec_path, &codec_metadata, codec_payload).unwrap();
    let codec_reader = SvcacheBackend.open(&codec_path).unwrap();
    assert!(matches!(
        codec_reader.read_tile_cpu(&request),
        Err(WsiError::Codec {
            codec: "svcache-zstd",
            ..
        })
    ));
}

fn single_tile_cache(
    dir: &std::path::Path,
    source: &std::path::Path,
    corrupt_checksum: bool,
) -> PathBuf {
    let mut payload = tempfile::tempfile().unwrap();
    let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![10, 20, 30]).unwrap();
    let mut tile_meta = write_tile_payload(&mut payload, &tile).unwrap();
    if corrupt_checksum {
        tile_meta.sha256 = "0".repeat(64);
    }
    let cache_path = dir.join("single.svcache");
    let metadata = single_level_svcache_metadata(source, true, 1, 1, vec![Some(tile_meta)]);
    write_svcache_file(&cache_path, &metadata, payload).unwrap();
    cache_path
}

#[test]
fn corrupt_cache_errors_name_the_cache_file_not_the_source_slide() {
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache_path = single_tile_cache(dir.path(), source.path(), true);
    let reader = SvcacheBackend.open(&cache_path).unwrap();

    let error = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap_err();
    assert!(
        matches!(
            &error,
            WsiError::InvalidSlide { path, message }
                if *path == cache_path && message == "svcache tile checksum mismatch"
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn payload_read_errors_name_the_cache_file() {
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cache_path = single_tile_cache(dir.path(), source.path(), false);
    let reader = SvcacheBackend.open(&cache_path).unwrap();
    // The tile payload ends the file, so a truncated cache cuts it short.
    let cache_len = std::fs::metadata(&cache_path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&cache_path)
        .unwrap()
        .set_len(cache_len - 1)
        .unwrap();

    let error = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .unwrap_err();
    assert!(
        matches!(
            &error,
            WsiError::IoWithPath { source, path }
                if *path == cache_path && source.kind() == std::io::ErrorKind::UnexpectedEof
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn reader_reports_which_scene_series_or_level_is_out_of_range() {
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let reader = SvcacheBackend
        .open(&single_tile_cache(dir.path(), source.path(), false))
        .unwrap();

    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(1, 0, 0, 0, 0)),
        Err(WsiError::SceneOutOfRange { index: 1, count: 1 })
    ));
    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(0, 1, 0, 0, 0)),
        Err(WsiError::SeriesOutOfRange { index: 1, count: 1 })
    ));
    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(0, 0, 1, 0, 0)),
        Err(WsiError::LevelOutOfRange { level: 1, count: 1 })
    ));
}

#[test]
fn reader_concurrent_payload_reads_preserve_checksums_and_lock_recovery() {
    let mut payload = tempfile::tempfile().unwrap();
    let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![7, 8, 9]).unwrap();
    let tile_meta = write_tile_payload(&mut payload, &tile).unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("poison.svcache");
    let metadata = single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(tile_meta)]);
    write_svcache_file(&path, &metadata, payload).unwrap();

    let (file, payload_start, metadata) = read_svcache(&path).unwrap();
    let reader = std::sync::Arc::new(SvcacheReader {
        path: path.clone(),
        file: PositionedFile::new(file),
        payload_start,
        dataset: stored_dataset(&path, &metadata),
        metadata,
        associated_index: HashMap::new(),
        encoded_unit_bytes: u64::MAX,
    });
    #[cfg(not(unix))]
    {
        let poisoner = std::sync::Arc::clone(&reader);
        assert!(
            std::thread::spawn(move || poisoner.file.poison_position_for_test())
                .join()
                .is_err()
        );
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..20 {
                        let tile = reader
                            .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
                            .unwrap();
                        assert_eq!(tile.as_u8().unwrap(), &[7, 8, 9]);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    });

    let decoded = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();
    assert_eq!(decoded.data.as_u8().unwrap(), &[7, 8, 9]);
}

#[test]
fn configured_metadata_limit_rejects_before_json_allocation() {
    let payload = tempfile::tempfile().unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata-limit.svcache");
    let metadata = single_level_svcache_metadata(source.path(), false, 1, 1, vec![None]);
    write_svcache_file(&path, &metadata, payload).unwrap();

    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(1)
        .expect("nonzero metadata limit");
    let config = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = match SvcacheBackend.open_with_config(&path, config) {
        Ok(_) => panic!("tiny configured metadata limit must reject svcache JSON"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        WsiError::ResourceLimit {
            resource: "individual metadata value",
            ..
        }
    ));
}

#[test]
fn configured_index_limit_rejects_deserialized_tile_tables() {
    let payload = tempfile::tempfile().unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index-limit.svcache");
    let metadata = single_level_svcache_metadata(source.path(), false, 1, 1, vec![None]);
    write_svcache_file(&path, &metadata, payload).unwrap();

    let limits = crate::SlideLimits::default()
        .with_tile_index_bytes(1)
        .expect("nonzero index limit");
    let config = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = match SvcacheBackend.open_with_config(&path, config) {
        Ok(_) => panic!("tiny configured index limit must reject svcache indexes"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        WsiError::ResourceLimit {
            resource: "tile/frame index",
            ..
        }
    ));
}

#[test]
fn configured_index_limit_accounts_for_each_restored_icc_reference() {
    let payload = tempfile::tempfile().unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("icc-index-limit.svcache");
    let mut metadata = single_level_svcache_metadata(source.path(), false, 1, 1, vec![None]);
    metadata.icc_profile_blobs = vec![vec![7; 1024]];
    metadata.source_icc_profiles = (0..16)
        .map(|index| SourceIccProfileMeta {
            scene: 0,
            series: 0,
            optical_path: Some(index),
            channel: None,
            blob: 0,
            provenance: IccProfileProvenanceMeta::ReaderMetadata {
                source: format!("profile-{index}"),
            },
        })
        .collect();
    write_svcache_file(&path, &metadata, payload).unwrap();

    let limits = crate::SlideLimits::default()
        .with_tile_index_bytes(8 * 1024)
        .expect("nonzero index limit");
    let config = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = match SvcacheBackend.open_with_config(&path, config) {
        Ok(_) => panic!("expanded ICC owners must count against the index limit"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        WsiError::ResourceLimit {
            resource: "tile/frame index",
            ..
        }
    ));
}

#[test]
fn index_limit_charges_each_table_profile_and_restored_profile_copy() {
    use std::mem::size_of;

    let mut payload = tempfile::tempfile().unwrap();
    let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1, 2, 3]).unwrap();
    let source = tempfile::NamedTempFile::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index-charge.svcache");
    let dense = vec![Some(write_tile_payload(&mut payload, &tile).unwrap()), None];
    let mut metadata = single_level_svcache_metadata(source.path(), false, 2, 1, dense);
    let mut sparse_series = metadata.scenes[0].series[0].clone();
    sparse_series.id = "series-1".into();
    sparse_series.levels[0].tiles.clear();
    sparse_series.levels[0]
        .insert_tile_for_index(1, write_tile_payload(&mut payload, &tile).unwrap());
    metadata.scenes[0].series.push(sparse_series);
    metadata.icc_profile_blobs = vec![vec![7; 100], vec![9; 30]];
    metadata.icc_profiles = vec![IccProfileMeta {
        scene: 0,
        series: 0,
        blob: 0,
    }];
    metadata.source_icc_profiles = vec![SourceIccProfileMeta {
        scene: 0,
        series: 1,
        optical_path: None,
        channel: None,
        blob: 1,
        provenance: IccProfileProvenanceMeta::TiffTag {
            ifd_id: 0,
            tag: 34675,
        },
    }];
    metadata.associated = vec![AssociatedMeta {
        name: "label".into(),
        dimensions: (1, 1),
        tile: write_tile_payload(&mut payload, &tile).unwrap(),
        icc_profile_blob: Some(0),
    }];
    write_svcache_file(&path, &metadata, payload).unwrap();

    let tables = size_of::<SceneMeta>()
        + 2 * size_of::<SeriesMeta>()
        + 2 * size_of::<LevelMeta>()
        + 2 * size_of::<Option<TileMeta>>()
        + size_of::<SparseTileMeta>()
        + size_of::<AssociatedMeta>()
        + size_of::<IccProfileMeta>()
        + size_of::<SourceIccProfileMeta>();
    let stored_profiles = 100 + 30;
    let restored_profiles = 100 + 30 + 100;
    let limits = crate::SlideLimits::default()
        .with_tile_index_bytes(1)
        .expect("nonzero index limit");
    let config = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = match SvcacheBackend.open_with_config(&path, config) {
        Ok(_) => panic!("a one-byte index limit must reject the cache"),
        Err(error) => error,
    };
    match error {
        WsiError::ResourceLimit {
            resource: "tile/frame index",
            requested,
            limit: 1,
        } => assert_eq!(
            requested,
            u64::try_from(tables + stored_profiles + restored_profiles).unwrap()
        ),
        other => panic!("unexpected error: {other}"),
    }
}

#[test]
fn reader_addresses_each_plane_by_z_then_c_then_t() {
    let (z_planes, c_planes, t_planes, tiles_across) = (2_u32, 3_u32, 2_u32, 2_u32);
    let source = tempfile::NamedTempFile::new().unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("planes.svcache");
    let mut payload = tempfile::tempfile().unwrap();
    let mut metadata =
        single_level_svcache_metadata(source.path(), false, u64::from(tiles_across), 1, Vec::new());
    metadata.scenes[0].series[0].axes = AxesMeta {
        z: z_planes,
        c: c_planes,
        t: t_planes,
    };
    let tile_count = z_planes * c_planes * t_planes * tiles_across;
    for index in 0..tile_count {
        let sample = u8::try_from(index).unwrap();
        let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![sample; 3]).unwrap();
        metadata.scenes[0].series[0].levels[0].insert_tile_for_index(
            u64::from(index),
            write_tile_payload(&mut payload, &tile).unwrap(),
        );
    }
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    let reader = SvcacheBackend.open(&out_path).unwrap();
    for t in 0..t_planes {
        for c in 0..c_planes {
            for z in 0..z_planes {
                for col in 0..tiles_across {
                    let tile = reader
                        .read_tile_cpu(&TileRequest {
                            scene: 0usize.into(),
                            series: 0usize.into(),
                            level: 0u32.into(),
                            plane: PlaneSelection::new(z, c, t).into(),
                            col: i64::from(col),
                            row: 0,
                        })
                        .unwrap();
                    let index = ((t * c_planes + c) * z_planes + z) * tiles_across + col;
                    assert_eq!(
                        tile.data.as_u8().unwrap(),
                        &[u8::try_from(index).unwrap(); 3],
                        "z={z} c={c} t={t} col={col}"
                    );
                }
            }
        }
    }
    let beyond = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::new(z_planes, 0, 0).into(),
            col: 0,
            row: 0,
        })
        .unwrap_err();
    assert!(matches!(beyond, WsiError::PlaneOutOfRange { .. }));
}
