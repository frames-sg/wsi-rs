use super::super::*;
use super::fixtures::build_aperio_tiff;
use crate::formats::tiff_family::container::tags;
use crate::formats::tiff_family::test_support::{build_ndpi_with_strips, build_tiff, SyntheticTag};
use std::io::Write;
use tempfile::NamedTempFile;

#[test]
fn probe_detects_ndpi() {
    let file = build_ndpi_with_strips(&[(1024, 768, 40.0, 0, None)], None);
    let backend = TiffFamilyBackend::new();
    let result = backend.probe(file.path()).unwrap();

    assert!(result.detected);
    assert_eq!(result.vendor, "hamamatsu-ndpi");
    assert_eq!(result.confidence, ProbeConfidence::Definite);
}

#[test]
fn probe_rejects_non_tiff() {
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(b"this is not a tiff file at all").unwrap();
    file.flush().unwrap();

    let backend = TiffFamilyBackend::new();
    let result = backend.probe(file.path());

    let probe_result = result.unwrap();
    assert!(!probe_result.detected);
}

#[test]
fn probe_reports_malformed_ndpi_instead_of_hiding_parse_error() {
    let mut file = tempfile::Builder::new().suffix(".ndpi").tempfile().unwrap();
    file.write_all(b"II").unwrap();
    file.write_all(&42u16.to_le_bytes()).unwrap();
    file.write_all(&1024u32.to_le_bytes()).unwrap();
    file.flush().unwrap();

    let backend = TiffFamilyBackend::new();
    let err = backend
        .probe(file.path())
        .expect_err("malformed .ndpi should surface parser error");

    assert!(
        err.to_string().contains("first IFD offset")
            || err.to_string().contains("Error reading TIFF"),
        "got: {err}"
    );
}

#[test]
fn probe_rejects_plain_tiff_without_ndpi() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 512),
        SyntheticTag::long(tags::IMAGE_LENGTH, 384),
    ]]);

    let backend = TiffFamilyBackend::new();
    let result = backend.probe(file.path()).unwrap();

    assert!(!result.detected);
    assert!(result.vendor.is_empty());
}

#[test]
fn probe_detects_aperio() {
    let file = build_aperio_tiff(1024, 768);
    let backend = TiffFamilyBackend::new();
    let result = backend.probe(file.path()).unwrap();
    assert!(result.detected);
    assert_eq!(result.vendor, "aperio");
}

#[test]
fn configured_metadata_limit_rejects_aperio_description() {
    let file = build_aperio_tiff(1024, 768);
    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(1)
        .expect("nonzero metadata limit");
    let config = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = TiffFamilyBackend::new()
        .probe_with_config(file.path(), config)
        .expect_err("tiny configured metadata limit must reject TIFF tag payloads");
    assert!(matches!(
        error,
        WsiError::ResourceLimit {
            resource: "individual metadata value",
            ..
        }
    ));
}

#[test]
fn permissive_probe_cache_cannot_satisfy_a_stricter_open() {
    let file = build_aperio_tiff(1024, 768);
    let backend = TiffFamilyBackend::new();
    backend
        .probe_with_config(file.path(), BackendOpenConfig::deterministic())
        .expect("permissive probe");
    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(1)
        .expect("nonzero metadata limit");
    let strict = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = match backend.open_with_config(file.path(), strict) {
        Ok(_) => panic!("strict open must not consume a permissive probe cache entry"),
        Err(error) => error,
    };
    assert!(matches!(error, WsiError::ResourceLimit { .. }));
}

#[test]
fn configured_tile_index_limit_rejects_before_ifd_allocation() {
    let file = build_aperio_tiff(1024, 768);
    let limits = crate::SlideLimits::default()
        .with_tile_index_bytes(1)
        .expect("nonzero index limit");
    let config = BackendOpenConfig::new(crate::CacheConfig::deterministic(), limits);
    let error = TiffFamilyBackend::new()
        .probe_with_config(file.path(), config)
        .expect_err("tiny configured index limit must reject TIFF IFDs");
    assert!(matches!(
        error,
        WsiError::ResourceLimit {
            resource: "tile/frame index",
            ..
        }
    ));
}
