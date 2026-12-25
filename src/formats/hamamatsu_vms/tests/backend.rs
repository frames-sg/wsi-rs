use std::fs;

use super::super::jpeg::read_vms_jpeg_header;
use super::super::*;
use super::fixtures::VmsFixture;
use crate::core::registry::Slide;
use crate::formats::hamamatsu_vms::model::VmsLevel;

#[test]
fn svcache_freshness_includes_vms_companion_images() {
    let fixture = VmsFixture::complete();
    let cache = crate::default_svcache_path(&fixture.path);
    crate::build_svcache(&fixture.path, &cache).unwrap();
    let before = crate::Slide::open(&cache)
        .unwrap()
        .read_associated("macro")
        .unwrap()
        .data()
        .as_u8()
        .unwrap()[..3]
        .to_vec();

    fs::copy(&fixture.image_paths[0], &fixture.macro_path).unwrap();
    assert!(!crate::svcache_matches_source(&cache, &fixture.path).unwrap());

    let source = crate::Slide::open_with_options(
        &fixture.path,
        crate::SlideOpenOptions::default().with_svcache_policy(crate::SvcachePolicy::PreferFresh),
    )
    .unwrap()
    .read_associated("macro")
    .unwrap();
    assert_ne!(source.data().as_u8().unwrap()[..3], before);
    assert!(crate::Slide::open_with_options(
        &fixture.path,
        crate::SlideOpenOptions::default().with_svcache_policy(crate::SvcachePolicy::RequireFresh),
    )
    .is_err());
}

#[test]
fn complete_vms_probes_opens_and_exposes_normalized_metadata() {
    let fixture = VmsFixture::complete();
    let backend = HamamatsuVmsBackend::new();

    let first_probe = backend.probe(&fixture.path).expect("probe synthetic VMS");
    assert!(first_probe.detected);
    assert_eq!(first_probe.vendor, "hamamatsu");
    assert_eq!(first_probe.confidence, ProbeConfidence::Definite);
    assert!(
        backend
            .probe(&fixture.path)
            .expect("repeat cached VMS probe")
            .detected
    );

    let reader = backend
        .open(&fixture.path)
        .expect("open cached synthetic VMS");
    let dataset = reader.dataset();
    let quickhash = dataset
        .properties
        .quickhash1()
        .expect("VMS quickhash property");
    assert_eq!(format!("{:032x}", dataset.id.get()), quickhash[..32]);
    assert_eq!(dataset.properties.vendor(), Some("hamamatsu"));
    assert_eq!(dataset.properties.objective_power(), Some(40.0));
    assert_eq!(dataset.properties.mpp(), Some((1.0, 1.0)));
    assert_eq!(
        dataset.properties.get("openslide.comment"),
        Some("synthetic VMS comment")
    );
    assert_eq!(
        dataset.properties.get("hamamatsu.Reference"),
        Some("synthetic")
    );

    let series = &dataset.scenes[0].series[0];
    assert_eq!(series.axes, AxesShape::default());
    assert_eq!(series.sample_type, SampleType::Uint8);
    assert!(series.channels.is_empty());
    let dimensions: Vec<_> = series.levels.iter().map(|level| level.dimensions).collect();
    assert_eq!(
        dimensions,
        vec![(256, 16), (128, 8), (64, 8), (32, 4), (16, 2), (8, 1)]
    );
    assert_eq!(series.levels[0].downsample, 1.0);
    assert_eq!(series.levels[5].downsample, 32.0);
    assert!(matches!(
        series.levels[0].tile_layout,
        TileLayout::Regular {
            tile_width: 64,
            tile_height: 8,
            tiles_across: 4,
            tiles_down: 2,
        }
    ));
    let macro_image = dataset
        .associated_images
        .get("macro")
        .expect("VMS macro metadata");
    assert_eq!(macro_image.dimensions, (24, 16));
    assert_eq!(macro_image.sample_type, SampleType::Uint8);
    assert_eq!(macro_image.channels, 3);
}

#[test]
fn configured_metadata_limit_rejects_vms_ini_before_open_allocations() {
    let fixture = VmsFixture::complete();
    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(4)
        .unwrap();
    let backend = HamamatsuVmsBackend::new();

    let error = match backend.open_with_config(
        &fixture.path,
        BackendOpenConfig::new(CacheConfig::deterministic(), limits),
    ) {
        Ok(_) => panic!("tiny configured metadata limit must reject VMS INI values"),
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
fn configured_index_limit_accumulates_across_vms_shards() {
    let fixture = VmsFixture::complete();
    // Covers the shard list and the first shard's two offset vectors, not the second's.
    let index_bytes = 2 * 64 + 4 * 2 * 16;
    let limits = crate::SlideLimits::default()
        .with_tile_index_bytes(index_bytes)
        .unwrap();

    let error = HamamatsuVmsBackend::new()
        .open_with_config(
            &fixture.path,
            BackendOpenConfig::new(CacheConfig::deterministic(), limits),
        )
        .err();
    assert!(
        matches!(
            error,
            Some(WsiError::ResourceLimit {
                resource: "tile/frame index",
                limit,
                ..
            }) if limit == index_bytes
        ),
        "expected a tile index limit error, got {error:?}"
    );
}

#[test]
fn level_without_jpeg_shards_is_rejected() {
    assert!(matches!(
        VmsLevel::new(Path::new("slide.vms"), Vec::new(), 1),
        Err(WsiError::InvalidSlide { path, message })
            if path == Path::new("slide.vms") && message.contains("no JPEG shards")
    ));
}

#[test]
fn vms_reader_decodes_tiles_batches_scales_and_associated_image_cache() {
    let fixture = VmsFixture::complete();
    let reader = HamamatsuVmsBackend::new()
        .open(&fixture.path)
        .expect("open synthetic VMS");

    let first_request = TileRequest::new(0, 0, 0, 0, 0);
    let first = reader
        .read_tile_cpu(&first_request)
        .expect("read first VMS tile");
    assert_eq!((first.width(), first.height()), (64, 8));
    assert_eq!(first.channels(), 3);
    assert_eq!(first.color_space(), &ColorSpace::Rgb);
    assert_eq!(first.layout(), CpuTileLayout::Interleaved);

    let second_shard = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 2, 0))
        .expect("read tile from second VMS shard");
    assert_ne!(first.as_u8(), second_shard.as_u8());

    let cached = reader
        .read_tile_cpu(&first_request)
        .expect("repeat cached VMS tile");
    assert_eq!(cached.as_u8(), first.as_u8());

    let batch = reader
        .read_tiles_cpu(&[
            TileRequest::new(0, 0, 1, 0, 0),
            TileRequest::new(0, 0, 3, 0, 0),
            TileRequest::new(0, 0, 4, 0, 0),
            TileRequest::new(0, 0, 5, 0, 0),
        ])
        .expect("read scaled VMS batch");
    let dimensions: Vec<_> = batch
        .into_iter()
        .map(|tile| (tile.width(), tile.height()))
        .collect();
    assert_eq!(dimensions, vec![(32, 4), (32, 4), (16, 2), (8, 1)]);

    let macro_first = reader.read_associated("macro").expect("decode VMS macro");
    let macro_cached = reader
        .read_associated("macro")
        .expect("read cached VMS macro");
    assert_eq!((macro_first.width(), macro_first.height()), (24, 16));
    assert_eq!(macro_first.as_u8(), macro_cached.as_u8());
    assert!(matches!(
        reader.read_associated("label"),
        Err(WsiError::AssociatedImageNotFound(name)) if name == "label"
    ));
}

#[test]
fn vms_reader_rejects_signed_and_grid_tile_bounds() {
    let fixture = VmsFixture::complete();
    let reader = HamamatsuVmsBackend::new()
        .open(&fixture.path)
        .expect("open synthetic VMS");

    for request in [
        TileRequest::new(0, 0, 0, -1, 0),
        TileRequest::new(0, 0, 0, 4, 0),
        TileRequest::new(0, 0, 0, 0, -1),
        TileRequest::new(0, 0, 0, 0, 2),
    ] {
        assert!(matches!(
            reader.read_tile_cpu(&request),
            Err(WsiError::TileRead { .. })
        ));
    }
}

#[test]
fn second_row_offset_at_the_scan_start_does_not_alias_the_first_row() {
    let fixture = VmsFixture::complete();
    let read_second_row = || {
        HamamatsuVmsBackend::new()
            .open(&fixture.path)
            .expect("open synthetic VMS")
            .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 1))
            .expect("read second-row VMS tile")
    };
    let expected = read_second_row();

    let scan_start = read_vms_jpeg_header(&fixture.image_paths[0])
        .unwrap()
        .header
        .len() as u64;
    let mut opt = fs::read(&fixture.opt_path).unwrap();
    opt[40..48].copy_from_slice(&scan_start.to_le_bytes());
    fs::write(&fixture.opt_path, opt).unwrap();

    assert!(
        read_second_row().as_u8() == expected.as_u8(),
        "bogus second-row offset changed the decoded pixels"
    );
}

#[test]
fn vms_reads_reject_nonzero_planes() {
    let (fixture, slide) = open_public_slide();
    let reader = HamamatsuVmsBackend::new()
        .open(&fixture.path)
        .expect("open synthetic VMS");
    let origin = TileRequest::new(0, 0, 0, 0, 0);
    slide.read_tile(&origin).expect("read plane zero first");

    for (plane, expected_axis) in [
        (PlaneSelection { z: 1, c: 0, t: 0 }, "z"),
        (PlaneSelection { z: 0, c: 1, t: 0 }, "c"),
        (PlaneSelection { z: 0, c: 0, t: 1 }, "t"),
    ] {
        let request = origin.clone().with_plane(plane);
        let batch = [origin.clone(), request.clone()];
        let view = TileViewRequest::new(0, 0, 0, 0, 0, 64, 8).with_plane(plane);
        for (route, error) in [
            ("single", reader.read_tile_cpu(&request).err()),
            ("batch", reader.read_tiles_cpu(&batch).err()),
            ("raw", reader.read_raw_compressed_tile(&request).err()),
            (
                "raw display",
                reader.read_raw_compressed_display_tile(&view).err(),
            ),
            ("location", reader.tile_location(&request).err()),
            ("slide", slide.read_tile(&request).err()),
        ] {
            assert!(
                matches!(
                    &error,
                    Some(WsiError::PlaneOutOfRange { axis, value: 1, max: 0 })
                        if axis == expected_axis
                ),
                "{route} read on axis {expected_axis}: {error:?}"
            );
        }
    }
}

#[test]
fn vms_raw_display_tiles_must_name_one_native_tile() {
    let fixture = VmsFixture::complete();
    let reader = HamamatsuVmsBackend::new()
        .open(&fixture.path)
        .expect("open synthetic VMS");
    let view = |col, row, width, height| TileViewRequest::new(0, 0, 0, col, row, width, height);

    let raw = reader
        .read_raw_compressed_display_tile(&view(1, 1, 64, 8))
        .expect("raw display tile on the native grid");
    let native = reader
        .read_raw_compressed_tile(&TileRequest::new(0, 0, 0, 1, 1))
        .expect("raw native tile");
    assert_eq!(raw.data(), native.data());
    assert!(matches!(
        reader.read_raw_compressed_display_tile(&view(0, 0, 32, 8)),
        Err(WsiError::Unsupported { reason })
            if reason == "VMS raw JPEG display tile size 32x8 does not match native tile size 64x8"
    ));
    assert!(matches!(
        reader.read_raw_compressed_display_tile(&view(4, 0, 64, 8)),
        Err(WsiError::TileRead { col: 4, row: 0, .. })
    ));
}

fn open_public_slide() -> (VmsFixture, Slide) {
    let fixture = VmsFixture::complete();
    let slide = Slide::open(&fixture.path).expect("open synthetic VMS through registry");
    (fixture, slide)
}

fn public_tile_error(slide: &Slide, request: TileRequest) -> WsiError {
    match slide.read_tile(&request) {
        Ok(_) => panic!("invalid VMS index unexpectedly read a tile"),
        Err(error) => error,
    }
}

#[test]
fn slide_reads_valid_vms_tile() {
    let (_fixture, slide) = open_public_slide();
    let valid = slide
        .read_tile(&TileRequest::new(0, 0, 0, 0, 0))
        .expect("read valid VMS tile through public Slide boundary");
    assert_eq!((valid.width(), valid.height()), (64, 8));
}

#[test]
fn slide_rejects_invalid_vms_scene() {
    let (_fixture, slide) = open_public_slide();
    let scene_error = public_tile_error(&slide, TileRequest::new(1, 1, 6, 0, 0));
    assert!(matches!(
        scene_error,
        WsiError::SceneOutOfRange { index: 1, count: 1 }
    ));
}

#[test]
fn slide_rejects_invalid_vms_series() {
    let (_fixture, slide) = open_public_slide();
    let series_error = public_tile_error(&slide, TileRequest::new(0, 1, 6, 0, 0));
    assert!(matches!(
        series_error,
        WsiError::SeriesOutOfRange { index: 1, count: 1 }
    ));
}

#[test]
fn slide_rejects_invalid_vms_level() {
    let (_fixture, slide) = open_public_slide();
    let level_error = public_tile_error(&slide, TileRequest::new(0, 0, 6, 0, 0));
    assert!(matches!(
        level_error,
        WsiError::LevelOutOfRange { level: 6, count: 6 }
    ));
}

#[test]
fn slide_composes_region_across_vms_jpeg_shards() {
    let fixture = VmsFixture::complete();
    let slide = Slide::open(&fixture.path).expect("open synthetic VMS through registry");
    let region = slide
        .read_region(&RegionRequest::new(0, 0, 0, (124, 0), (8, 8)))
        .expect("compose VMS region across shard boundary");

    assert_eq!((region.width(), region.height()), (8, 8));
    let pixels = region.as_u8().expect("RGB VMS region");
    assert_ne!(&pixels[0..3], &pixels[4 * 3..5 * 3]);
}

#[test]
fn associated_reads_recover_poisoned_cache_and_report_removed_source() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let fixture = VmsFixture::complete();
    let reader = HamamatsuVmsBackend::new()
        .open(&fixture.path)
        .expect("open synthetic VMS");

    let slide = VmsSlide::parse_with_cache_config(&fixture.path, CacheConfig::deterministic())
        .expect("parse mutable VMS slide");
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _guard = slide.associated_cache.lock().unwrap();
        panic!("poison associated cache");
    }));
    let poisoned_reader = VmsReader {
        slide: Arc::new(slide),
    };
    assert_eq!(
        poisoned_reader
            .read_associated("macro")
            .expect("recover poisoned associated cache")
            .width(),
        24
    );

    let encoding = reader
        .associated_encoding("macro")
        .expect("measure VMS macro")
        .expect("VMS macro encoding");
    assert_eq!(encoding.compression, crate::core::types::Compression::Jpeg);
    assert_eq!(
        (encoding.decoded_bytes, encoding.encoded_bytes),
        (
            Some(24 * 16 * 3),
            Some(fs::metadata(&fixture.macro_path).unwrap().len())
        )
    );
    assert_eq!(reader.associated_encoding("label").unwrap(), None);

    fs::remove_file(&fixture.macro_path).expect("remove associated source after parse");
    assert!(matches!(
        reader.read_associated("macro"),
        Err(WsiError::IoWithPath { .. })
    ));
    assert!(matches!(
        reader.associated_encoding("macro"),
        Err(WsiError::IoWithPath { .. })
    ));
}

#[cfg(unix)]
#[test]
fn replaced_associated_source_is_refused_instead_of_read() {
    let fixture = VmsFixture::complete();
    let reader = HamamatsuVmsBackend::new()
        .open(&fixture.path)
        .expect("open synthetic VMS");
    let macro_path = fs::canonicalize(&fixture.macro_path).expect("resolve VMS macro");
    crate::test_support::replace_file_with_copy(&macro_path);

    let error = reader
        .read_associated("macro")
        .expect_err("a replaced associated source must not be read");
    assert!(
        matches!(
            &error,
            WsiError::InvalidSlide { path, message }
                if *path == macro_path
                    && message == "VMS associated image changed after the slide was opened"
        ),
        "unexpected error: {error:?}"
    );
    let error = reader
        .associated_encoding("macro")
        .expect_err("a replaced associated source must not be sized");
    assert!(
        matches!(
            &error,
            WsiError::InvalidSlide { path, message }
                if *path == macro_path
                    && message == "VMS associated image changed after the slide was opened"
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn slide_reports_unknown_level_encoding_and_tile_presence_for_vms() {
    use crate::core::types::{LevelIdx, SceneId, SeriesId};

    let (_fixture, slide) = open_public_slide();
    assert_eq!(
        slide
            .level_encoding(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0))
            .expect("VMS level encoding"),
        None
    );
    assert_eq!(
        slide
            .tile_is_present(&TileRequest::new(0, 0, 0, 0, 0))
            .expect("VMS tile presence"),
        None
    );
}
