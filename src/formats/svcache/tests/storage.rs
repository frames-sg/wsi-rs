use super::*;

#[test]
fn source_fingerprint_detects_same_size_same_mtime_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.j2c");
    std::fs::write(&source, b"first-content").unwrap();
    let original_modified = std::fs::metadata(&source).unwrap().modified().unwrap();
    let first = fingerprint_source(&source).unwrap();

    std::fs::write(&source, b"other-content").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_times(FileTimes::new().set_modified(original_modified))
        .unwrap();
    let second = fingerprint_source(&source).unwrap();

    assert_eq!(first.len, second.len);
    assert_eq!(first.modified_unix_nanos, second.modified_unix_nanos);
    assert_ne!(first.sha256, second.sha256);
    assert_ne!(first, second);
}

#[test]
fn source_fingerprint_records_the_file_as_lowercase_sha256_hex() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("abc.bin");
    std::fs::write(&source, b"abc").unwrap();
    let metadata = std::fs::metadata(&source).unwrap();

    let fingerprint = fingerprint_source(&source).unwrap();

    assert_eq!(
        fingerprint.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        fingerprint.path,
        std::fs::canonicalize(&source).unwrap().to_string_lossy()
    );
    assert_eq!(fingerprint.len, 3);
    assert_eq!(
        fingerprint.modified_unix_nanos,
        Some(
            metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    );
}

#[test]
fn source_fingerprint_hashes_bytes_between_former_sample_windows() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("large-source.bin");
    std::fs::write(&source, vec![0u8; 1024 * 1024]).unwrap();
    let original_modified = std::fs::metadata(&source).unwrap().modified().unwrap();
    let first = fingerprint_source(&source).unwrap();

    let mut file = std::fs::File::options().write(true).open(&source).unwrap();
    file.seek(SeekFrom::Start(400 * 1024)).unwrap();
    file.write_all(&[1]).unwrap();
    file.set_times(FileTimes::new().set_modified(original_modified))
        .unwrap();
    let second = fingerprint_source(&source).unwrap();

    assert_eq!(first.len, second.len);
    assert_eq!(first.modified_unix_nanos, second.modified_unix_nanos);
    assert_ne!(first.sha256, second.sha256);
}

#[test]
fn sparse_svcache_is_not_fresh_for_auto_resolution() {
    let payload = tempfile::tempfile().unwrap();
    // This is intentionally not a readable slide. Incomplete metadata must
    // short-circuit before source discovery or hashing.
    let source = tempfile::NamedTempFile::new().unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("sparse.svcache");
    let metadata = SvcacheMetadata {
        metadata_sha256: None,
        schema_version: SCHEMA_VERSION,
        complete: false,
        source: fingerprint_source(source.path()).unwrap(),
        source_dependencies: Vec::new(),
        properties: Vec::new(),
        scenes: vec![SceneMeta {
            id: "scene-0".into(),
            name: None,
            series: Vec::new(),
        }],
        associated: Vec::new(),
        icc_profile_blobs: Vec::new(),
        icc_profiles: Vec::new(),
        source_icc_profiles: Vec::new(),
    };
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    assert!(!is_fresh_svcache(&out_path, source.path()).unwrap());
}

#[test]
fn sparse_svcache_can_match_source_for_read_through_overlay() {
    let payload = tempfile::tempfile().unwrap();
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("sparse-overlay.svcache");
    let metadata = SvcacheMetadata {
        metadata_sha256: None,
        schema_version: SCHEMA_VERSION,
        complete: false,
        source: fingerprint_source(source.path()).unwrap(),
        source_dependencies: Vec::new(),
        properties: Vec::new(),
        scenes: Vec::new(),
        associated: Vec::new(),
        icc_profile_blobs: Vec::new(),
        icc_profiles: Vec::new(),
        source_icc_profiles: Vec::new(),
    };
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    assert!(svcache_matches_source(&out_path, source.path()).unwrap());
}

#[test]
fn legacy_single_plane_cache_remains_readable_and_matchable() {
    let payload = tempfile::tempfile().unwrap();
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("legacy-single-plane.svcache");
    let mut metadata = single_level_svcache_metadata(source.path(), false, 1, 1, Vec::new());
    metadata.schema_version = LEGACY_SCHEMA_VERSION;
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    read_svcache(&out_path).unwrap();
    assert!(svcache_matches_source(&out_path, source.path()).unwrap());
}

#[test]
fn legacy_companion_format_cache_is_not_selected_as_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("slide.vms");
    std::fs::write(&source, b"legacy entry").unwrap();
    let out_path = dir.path().join("slide.vms.svcache");
    let mut metadata = single_level_svcache_metadata(&source, false, 1, 1, Vec::new());
    metadata.schema_version = LEGACY_SCHEMA_VERSION;
    write_svcache_file(&out_path, &metadata, tempfile::tempfile().unwrap()).unwrap();

    // An explicitly opened snapshot needs only its own pixels and metadata.
    Slide::open(&out_path).expect("read the single-plane snapshot directly");
    let (_, _, metadata) = read_svcache(&out_path).unwrap();
    assert!(!metadata_matches_source(
        &metadata,
        &fingerprint_source(&source).unwrap(),
        &[],
        false,
        false,
    ));
}

#[test]
fn source_matching_compares_trusted_dependency_sets_without_opening_cached_paths() {
    let source = raw_jp2k_source();
    let mut metadata = single_level_svcache_metadata(source.path(), false, 1, 1, Vec::new());
    metadata.source_dependencies = vec![SourceFingerprint {
        path: "/cache-controlled/path-that-must-not-be-opened".into(),
        len: 1,
        modified_unix_nanos: None,
        sha256: "0".repeat(64),
    }];
    let source_fingerprint = fingerprint_source(source.path()).unwrap();
    assert!(!metadata_matches_source(
        &metadata,
        &source_fingerprint,
        &[],
        false,
        false,
    ));
    assert!(metadata_matches_source(
        &metadata,
        &source_fingerprint,
        &metadata.source_dependencies,
        false,
        false,
    ));
}

#[test]
fn legacy_multiplane_cache_is_stale_for_selection_and_rejected_when_opened_directly() {
    let source = raw_jp2k_source();
    let out_path = default_svcache_path(source.path());
    let tile = TileMeta {
        payload_offset: 0,
        payload_len: 1,
        decoded_len: 3,
        width: 1,
        height: 1,
        channels: 3,
        color_space: ColorSpaceMeta::Rgb,
        codec: PayloadCodec::Zstd,
        sha256: "0".repeat(64),
    };
    let mut metadata = single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(tile)]);
    metadata.schema_version = LEGACY_SCHEMA_VERSION;
    metadata.scenes[0].series[0].axes.z = 2;
    let mut payload = tempfile::tempfile().unwrap();
    payload.write_all(&[0]).unwrap();
    write_svcache_file(&out_path, &metadata, payload).unwrap();

    assert!(!svcache_matches_source(&out_path, source.path()).unwrap());
    assert_eq!(
        resolve_open_path_with_policy(source.path(), SvcachePolicy::PreferFresh).unwrap(),
        source.path()
    );
    assert!(resolve_open_path_with_policy(source.path(), SvcachePolicy::RequireFresh).is_err());
    assert!(SvcacheBackend.open(&out_path).is_err());
}

#[test]
fn storage_rejects_header_schema_and_arithmetic_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let oversized = dir.path().join("oversized.svcache");
    let mut bytes = MAGIC.to_vec();
    bytes.extend_from_slice(&u64::MAX.to_le_bytes());
    std::fs::write(&oversized, bytes).unwrap();
    assert!(read_svcache(&oversized)
        .unwrap_err()
        .to_string()
        .contains("metadata is too large"));

    let source = tempfile::NamedTempFile::new().unwrap();
    let schema = dir.path().join("schema.svcache");
    let mut metadata = SvcacheMetadata {
        metadata_sha256: None,
        schema_version: LEGACY_SCHEMA_VERSION - 1,
        complete: true,
        source: fingerprint_source(source.path()).unwrap(),
        source_dependencies: Vec::new(),
        properties: Vec::new(),
        scenes: Vec::new(),
        associated: Vec::new(),
        icc_profile_blobs: Vec::new(),
        icc_profiles: Vec::new(),
        source_icc_profiles: Vec::new(),
    };
    write_svcache_file(&schema, &metadata, tempfile::tempfile().unwrap()).unwrap();
    assert!(read_svcache(&schema)
        .unwrap_err()
        .to_string()
        .contains("unsupported svcache schema"));

    let tile_count = dir.path().join("tile-count.svcache");
    metadata.schema_version = SCHEMA_VERSION;
    metadata.complete = false;
    metadata.scenes = single_level_svcache_metadata(source.path(), false, 1, 1, Vec::new()).scenes;
    let level = &mut metadata.scenes[0].series[0].levels[0];
    level.dimensions = (u64::MAX, 2);
    level.tile_width = 1;
    level.tile_height = 1;
    level.tiles_across = u64::MAX;
    level.tiles_down = 2;
    write_svcache_file(&tile_count, &metadata, tempfile::tempfile().unwrap()).unwrap();
    assert!(read_svcache(&tile_count)
        .unwrap_err()
        .to_string()
        .contains("tile count overflow"));

    let decoded = dir.path().join("decoded-overflow.svcache");
    let overflowing_tile = TileMeta {
        payload_offset: 0,
        payload_len: 1,
        decoded_len: 1,
        width: u32::MAX,
        height: u32::MAX,
        channels: 4,
        color_space: ColorSpaceMeta::Rgba,
        codec: PayloadCodec::Zstd,
        sha256: "0".repeat(64),
    };
    metadata.scenes =
        single_level_svcache_metadata(source.path(), true, 1, 1, vec![Some(overflowing_tile)])
            .scenes;
    {
        let level = &mut metadata.scenes[0].series[0].levels[0];
        level.dimensions = (u64::from(u32::MAX), u64::from(u32::MAX));
        level.tile_width = u32::MAX;
        level.tile_height = u32::MAX;
    }
    let mut payload = tempfile::tempfile().unwrap();
    payload.write_all(&[0]).unwrap();
    write_svcache_file(&decoded, &metadata, payload).unwrap();
    assert!(read_svcache(&decoded)
        .unwrap_err()
        .to_string()
        .contains("decoded tile length overflow"));

    assert!(matches!(
        fingerprint_source(&dir.path().join("missing")),
        Err(WsiError::IoWithPath { .. })
    ));
}

/// Fingerprints store their path lossily, so a path that is not valid UTF-8
/// is recorded with replacement characters. It must still match itself.
#[cfg(unix)]
#[test]
fn stored_entry_path_names_a_source_path_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let canonical = Path::new(std::ffi::OsStr::from_bytes(b"/slides/\xFFscan/slide.svs"));
    let stored = canonical.to_string_lossy().into_owned();

    assert!(stored_path_names(&stored, canonical));
    assert!(stored_path_names(
        "/slides/a.svs",
        Path::new("/slides/a.svs")
    ));
    assert!(!stored_path_names("/slides/other/slide.svs", canonical));
}
