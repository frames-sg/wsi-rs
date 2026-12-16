use super::*;

#[test]
fn prefer_fresh_surfaces_corrupt_cache_instead_of_falling_back() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.j2c");
    std::fs::write(&source, b"source").unwrap();
    let cache = default_svcache_path(&source);
    std::fs::write(&cache, b"corrupt").unwrap();

    let err = resolve_open_path_with_policy(&source, SvcachePolicy::PreferFresh).unwrap_err();
    assert!(
        err.to_string().contains("I/O error") || err.to_string().contains("svcache"),
        "unexpected corrupt-cache error: {err}"
    );
}

#[test]
fn automatic_policy_uses_the_callers_metadata_limit() {
    let source = raw_jp2k_source();
    let cache = default_svcache_path(source.path());
    build_svcache(source.path(), &cache).unwrap();
    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(1)
        .unwrap();
    let error = resolve_open_path_with_policy_and_config(
        source.path(),
        SvcachePolicy::PreferFresh,
        &FormatRegistry::builtin(),
        BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits),
    )
    .unwrap_err();
    assert!(matches!(error, WsiError::ResourceLimit { .. }));
}

#[test]
fn svcache_probe_distinguishes_truncated_foreign_and_valid_files() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.svcache");
    assert!(matches!(
        SvcacheBackend.probe(&missing),
        Err(WsiError::IoWithPath { path, .. }) if path == missing
    ));

    let truncated = dir.path().join("truncated.svcache");
    std::fs::write(&truncated, b"short").unwrap();
    assert!(!SvcacheBackend.probe(&truncated).unwrap().detected);

    let foreign = dir.path().join("foreign.svcache");
    std::fs::write(&foreign, b"NOTCACHE").unwrap();
    let negative = SvcacheBackend.probe(&foreign).unwrap();
    assert!(!negative.detected);
    assert_eq!(negative.confidence, ProbeConfidence::Definite);

    let source = tempfile::NamedTempFile::new().unwrap();
    let valid = dir.path().join("valid.svcache");
    write_svcache_file(
        &valid,
        &SvcacheMetadata {
            metadata_sha256: None,
            schema_version: SCHEMA_VERSION,
            complete: true,
            source: fingerprint_source(source.path()).unwrap(),
            source_dependencies: Vec::new(),
            properties: Vec::new(),
            scenes: Vec::new(),
            associated: Vec::new(),
            icc_profile_blobs: Vec::new(),
            icc_profiles: Vec::new(),
            source_icc_profiles: Vec::new(),
        },
        tempfile::tempfile().unwrap(),
    )
    .unwrap();
    let positive = SvcacheBackend.probe(&valid).unwrap();
    assert!(positive.detected);
    assert_eq!(positive.confidence, ProbeConfidence::Definite);
}

#[test]
fn require_fresh_reports_the_stale_candidate() {
    let source = raw_jp2k_source();
    let cache = default_svcache_path(source.path());
    write_svcache_file(
        &cache,
        &SvcacheMetadata {
            metadata_sha256: None,
            schema_version: SCHEMA_VERSION,
            complete: true,
            source: fingerprint_source(source.path()).unwrap(),
            source_dependencies: Vec::new(),
            properties: Vec::new(),
            scenes: Vec::new(),
            associated: Vec::new(),
            icc_profile_blobs: Vec::new(),
            icc_profiles: Vec::new(),
            source_icc_profiles: Vec::new(),
        },
        tempfile::tempfile().unwrap(),
    )
    .unwrap();
    let mut changed = std::fs::OpenOptions::new()
        .append(true)
        .open(source.path())
        .unwrap();
    changed.write_all(&[0]).unwrap();

    let error =
        resolve_open_path_with_policy(source.path(), SvcachePolicy::RequireFresh).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("fresh .svcache required"));
    assert!(message.contains("stale candidate"));
    assert!(message.contains(&cache.display().to_string()));
}

#[test]
fn custom_registry_without_svcache_backend_opens_the_source_path() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.j2c");
    std::fs::write(
        &source,
        include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.j2k"),
    )
    .unwrap();
    let cache = default_svcache_path(&source);
    build_svcache(&source, &cache).unwrap();
    assert_eq!(
        resolve_open_path_with_policy(&source, SvcachePolicy::PreferFresh).unwrap(),
        cache
    );

    let options = crate::SlideOpenOptions::default()
        .with_registry(crate::core::registry::FormatRegistry::builtin_native())
        .with_svcache_policy(SvcachePolicy::PreferFresh);
    let slide = crate::Slide::open_with_options(&source, options)
        .expect("a registry without the svcache backend should open the source");
    assert_eq!(slide.dataset().scenes.len(), 1);
}
