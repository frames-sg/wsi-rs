use super::super::*;
use super::fixtures::{encode_jpeg, error, position_buffer, with_comment_segments, MiraxFixture};
use crate::core::cache::CacheConfig;
use crate::core::execution_telemetry::{test_count, Event};
use crate::core::registry::Slide;

#[test]
fn indexed_mirax_jpeg_tiles_fit_a_small_transient_budget() {
    let fixture = MiraxFixture::complete();
    let reqs = [
        TileRequest::new(0, 0, 0, 1, 0),
        TileRequest::new(0, 0, 0, 0, 0),
        TileRequest::new(0, 0, 0, 0, 1),
        TileRequest::new(0, 0, 0, 1, 0),
    ];
    let expected = Slide::open(&fixture.path)
        .unwrap()
        .read_tiles(&reqs)
        .unwrap();
    let limits = crate::SlideLimits::default()
        .with_operation_transient_bytes(64 * 1024)
        .unwrap();
    let slide = Slide::open_with_options(
        &fixture.path,
        crate::SlideOpenOptions::default().with_limits(limits),
    )
    .unwrap();
    let actual = slide.read_tiles(&reqs).unwrap();
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(&expected) {
        assert_eq!(actual.as_u8(), expected.as_u8());
    }
    assert!(matches!(
        slide.read_tile(&TileRequest::new(0, 0, 1, 0, 0)),
        Err(WsiError::ResourceLimit { .. })
    ));
}

#[test]
fn concurrent_mirax_batches_share_one_source_miss() {
    let fixture = MiraxFixture::complete();
    let mut slide = MiraxSlide::parse(&fixture.path).unwrap();
    if crate::core::batch::cpu_worker_count() > 1 {
        slide
            .probe
            .set_miss_barrier(Arc::new(std::sync::Barrier::new(2)));
    }
    let reader = MiraxReader {
        slide: Arc::new(slide),
    };
    let reqs = [
        TileRequest::new(0, 0, 1, 0, 0),
        TileRequest::new(0, 0, 1, 1, 0),
    ];
    std::thread::scope(|scope| {
        let a = scope.spawn(|| reader.read_tiles_cpu(&reqs).unwrap());
        let b = scope.spawn(|| reader.read_tiles_cpu(&reqs).unwrap());
        for (a, b) in a.join().unwrap().into_iter().zip(b.join().unwrap()) {
            assert_eq!(a.as_u8(), b.as_u8());
        }
    });
    assert_eq!(reader.slide.probe.decodes(), 1);
}

#[test]
fn mirax_batch_dispatches_only_for_several_sources_left_to_decode() {
    let fixture = MiraxFixture::complete();
    let open = || MiraxReader {
        slide: Arc::new(MiraxSlide::parse(&fixture.path).unwrap()),
    };
    let (reader, reference) = (open(), open());
    let [cached, first, second, third] =
        [(0, 0), (1, 0), (2, 0), (0, 1)].map(|(col, row)| TileRequest::new(0, 0, 0, col, row));
    reader.read_tile_cpu(&cached).unwrap();

    let parallel = u64::from(crate::core::batch::cpu_worker_count() > 1);
    for (case, reqs, dispatches) in [
        ("one miss", vec![cached.clone(), first.clone()], 0),
        ("no misses", vec![first, cached.clone()], 0),
        ("two misses", vec![second, third, cached], parallel),
    ] {
        let before = test_count(Event::CpuPoolDispatches);
        let tiles = reader.read_tiles_cpu(&reqs).unwrap();
        assert_eq!(
            test_count(Event::CpuPoolDispatches) - before,
            dispatches,
            "{case}"
        );
        assert_eq!(tiles.len(), reqs.len(), "{case}");
        for (req, tile) in reqs.iter().zip(&tiles) {
            let expected = reference.read_tile_cpu(req).unwrap();
            assert_eq!(tile.as_u8(), expected.as_u8(), "{case}");
        }
    }
    assert_eq!(reader.slide.probe.decodes(), 4);
}

#[test]
fn reversed_mirax_batches_decode_their_own_source_before_waiting() {
    let fixture = MiraxFixture::complete();
    let mut slide = MiraxSlide::parse(&fixture.path).unwrap();
    // Each batch claims its first source before either claims its second.
    if crate::core::batch::cpu_worker_count() > 1 {
        slide
            .probe
            .set_miss_barrier(Arc::new(std::sync::Barrier::new(2)));
    }
    let reader = MiraxReader {
        slide: Arc::new(slide),
    };
    let reqs = [
        TileRequest::new(0, 0, 0, 0, 0),
        TileRequest::new(0, 0, 0, 1, 0),
    ];
    let reversed = [reqs[1].clone(), reqs[0].clone()];
    let read = |reqs: &[TileRequest]| {
        let before = test_count(Event::CpuPoolDispatches);
        let tiles = reader.read_tiles_cpu(reqs).unwrap();
        (tiles, test_count(Event::CpuPoolDispatches) - before)
    };
    std::thread::scope(|scope| {
        let forward = scope.spawn(|| read(&reqs));
        let backward = scope.spawn(|| read(&reversed));
        let (forward, forward_dispatches) = forward.join().unwrap();
        let (backward, backward_dispatches) = backward.join().unwrap();
        assert_eq!((forward_dispatches, backward_dispatches), (0, 0));
        assert_eq!((forward.len(), backward.len()), (2, 2));
        for (forward, backward) in forward.iter().zip(backward.iter().rev()) {
            assert_eq!(forward.as_u8(), backward.as_u8());
        }
    });
    assert_eq!(reader.slide.probe.decodes(), 2);
}

#[test]
fn concurrent_mirax_neighbors_share_one_source_miss() {
    let fixture = MiraxFixture::complete();
    let mut slide = MiraxSlide::parse(&fixture.path).unwrap();
    let reference = MiraxSlide::parse(&fixture.path).unwrap();
    let reference = MiraxReader {
        slide: Arc::new(reference),
    };
    let reqs = [
        TileRequest::new(0, 0, 1, 0, 0),
        TileRequest::new(0, 0, 1, 1, 0),
    ];
    let expected: Vec<_> = reqs
        .iter()
        .map(|req| reference.read_tile_cpu(req).unwrap())
        .collect();
    slide
        .probe
        .set_miss_barrier(Arc::new(std::sync::Barrier::new(2)));
    let reader = MiraxReader {
        slide: Arc::new(slide),
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = reqs
            .iter()
            .map(|req| scope.spawn(|| reader.read_tile_cpu(req).unwrap()))
            .collect();
        for (handle, expected) in handles.into_iter().zip(&expected) {
            assert_eq!(handle.join().unwrap().as_u8(), expected.as_u8());
        }
    });
    assert_eq!(reader.slide.probe.decodes(), 1);
}

#[test]
fn mirax_batch_decodes_each_source_once_without_persistent_cache() {
    let fixture = MiraxFixture::complete();
    let reader = MiraxReader {
        slide: Arc::new(
            MiraxSlide::parse_with_cache_config(
                &fixture.path,
                CacheConfig::default().with_shared_tile_bytes(0),
            )
            .unwrap(),
        ),
    };
    let reqs = [
        TileRequest::new(0, 0, 1, 1, 0),
        TileRequest::new(0, 0, 0, 0, 0),
        TileRequest::new(0, 0, 1, 0, 0),
        TileRequest::new(0, 0, 1, 1, 0),
    ];
    let expected: Vec<_> = reqs
        .iter()
        .map(|req| reader.read_tile_cpu(req).unwrap())
        .collect();
    let before = reader.slide.probe.decodes();
    let actual = reader.read_tiles_cpu(&reqs).unwrap();
    assert_eq!(reader.slide.probe.decodes() - before, 2);
    assert_eq!(
        reader.slide.decoded_images.lock().unwrap().current_bytes(),
        0
    );
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(&expected) {
        assert_eq!(
            (actual.width(), actual.height()),
            (expected.width(), expected.height())
        );
        assert_eq!(actual.as_u8(), expected.as_u8());
    }
}

#[test]
fn synthetic_mirax_probes_opens_and_exposes_metadata() {
    let fixture = MiraxFixture::complete();
    let backend = MiraxBackend::new();

    let first = backend.probe(&fixture.path).expect("probe synthetic MIRAX");
    assert!(first.detected);
    assert_eq!(first.vendor, "mirax");
    assert_eq!(first.confidence, ProbeConfidence::Definite);
    assert!(
        backend
            .probe(&fixture.path)
            .expect("repeat MIRAX probe")
            .detected
    );

    let reader = backend.open(&fixture.path).expect("open synthetic MIRAX");
    let dataset = reader.dataset();
    assert_eq!(dataset.properties.vendor(), Some("mirax"));
    assert_eq!(dataset.properties.objective_power(), Some(20.0));
    assert_eq!(dataset.properties.mpp(), Some((0.25, 0.5)));
    assert_eq!(
        dataset.properties.get("openslide.background-color"),
        Some("332211")
    );
    assert_eq!(dataset.properties.get("openslide.bounds-x"), Some("0"));
    assert_eq!(dataset.properties.get("openslide.bounds-y"), Some("0"));
    assert_eq!(dataset.properties.get("openslide.bounds-width"), Some("66"));
    assert_eq!(
        dataset.properties.get("openslide.bounds-height"),
        Some("64")
    );
    let quickhash = dataset
        .properties
        .quickhash1()
        .expect("MIRAX quickhash property");
    assert_eq!(format!("{:032x}", dataset.id.get()), quickhash[..32]);

    let series = &dataset.scenes[0].series[0];
    assert_eq!(series.axes, AxesShape::default());
    assert_eq!(series.sample_type, SampleType::Uint8);
    assert!(series.channels.is_empty());
    assert_eq!(
        series
            .levels
            .iter()
            .map(|level| level.dimensions)
            .collect::<Vec<_>>(),
        vec![(64, 64), (32, 32), (16, 16)]
    );
    assert_eq!(
        series
            .levels
            .iter()
            .map(|level| level.downsample)
            .collect::<Vec<_>>(),
        vec![1.0, 2.0, 4.0]
    );
    for (level, expected_advance) in series.levels.iter().zip([16.0, 8.0, 4.0]) {
        let TileLayout::Irregular {
            tile_advance,
            tiles,
            ..
        } = &level.tile_layout
        else {
            panic!("synthetic MIRAX must expose irregular tiles");
        };
        assert_eq!(*tile_advance, (expected_advance, expected_advance));
        assert_eq!(tiles.len(), 15, "one sparse position is omitted");
        assert!(!tiles.contains_key(&(3, 3)));
    }

    assert_eq!(dataset.associated_images["macro"].dimensions, (12, 8));
    assert_eq!(dataset.associated_images["label"].dimensions, (10, 6));
    assert_eq!(dataset.associated_images["thumbnail"].dimensions, (8, 4));
}

#[test]
fn configured_metadata_limit_rejects_mirax_ini_before_open_allocations() {
    let fixture = MiraxFixture::complete();
    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(4)
        .unwrap();
    let backend = MiraxBackend::new();

    let error = match backend.open_with_config(
        &fixture.path,
        BackendOpenConfig::new(CacheConfig::deterministic(), limits),
    ) {
        Ok(_) => panic!("tiny configured metadata limit must reject MIRAX INI values"),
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
fn objective_magnification_is_optional_and_accepts_legacy_x_suffix() {
    let suffixed = MiraxFixture::complete();
    let source = suffixed.complete_slidedat();
    suffixed.write_slidedat(&source.replacen(
        "OBJECTIVE_MAGNIFICATION=20",
        "OBJECTIVE_MAGNIFICATION=20x",
        1,
    ));
    let reader = MiraxBackend::new()
        .open(&suffixed.path)
        .expect("open MIRAX with suffixed objective power");
    assert_eq!(reader.dataset().properties.objective_power(), Some(20.0));

    let missing = MiraxFixture::complete();
    let source = missing.complete_slidedat();
    missing.write_slidedat(&source.replacen("OBJECTIVE_MAGNIFICATION=20\n", "", 1));
    let reader = MiraxBackend::new()
        .open(&missing.path)
        .expect("open MIRAX without objective power");
    assert_eq!(reader.dataset().properties.objective_power(), None);
}

#[test]
fn reader_rejects_raster_payloads_that_do_not_match_the_declared_codec() {
    let fixture = MiraxFixture::complete();
    fixture.write_slidedat(
        &fixture
            .complete_slidedat()
            .replace("IMAGE_FORMAT=PNG", "IMAGE_FORMAT=BMP24"),
    );
    let slide = Slide::open(&fixture.path).unwrap();
    let error = slide
        .read_tile(&TileRequest::new(0, 0, 1, 0, 0))
        .expect_err("PNG bytes declared as BMP must not select another decoder");
    assert!(error.to_string().contains("failed to decode MIRAX image"));
}

#[test]
fn reader_decodes_jpeg_png_bmp_crops_batches_and_caches() {
    let fixture = MiraxFixture::complete();
    let slide = MiraxSlide::parse(&fixture.path).expect("parse synthetic MIRAX");
    let reader = MiraxReader {
        slide: Arc::new(slide),
    };

    let jpeg = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
        .expect("decode MIRAX JPEG tile");
    assert_eq!((jpeg.width(), jpeg.height()), (16, 16));
    assert_eq!(jpeg.color_space(), &ColorSpace::Rgb);
    assert_eq!(jpeg.layout(), CpuTileLayout::Interleaved);

    let png_left = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 1, 0, 0))
        .expect("decode first cropped MIRAX PNG tile");
    let png_right = reader
        .read_tile_cpu(&TileRequest::new(0, 0, 1, 1, 0))
        .expect("decode second cropped MIRAX PNG tile");
    assert_eq!((png_left.width(), png_left.height()), (8, 8));
    assert_ne!(png_left.as_u8(), png_right.as_u8());
    assert_eq!(
        reader
            .slide
            .decoded_images
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len(),
        2,
        "one JPEG image and one shared PNG image are cached"
    );

    let batch = reader
        .read_tiles_cpu(&[
            TileRequest::new(0, 0, 2, 0, 0),
            TileRequest::new(0, 0, 2, 2, 1),
        ])
        .expect("decode MIRAX BMP crop batch");
    let dimensions = batch
        .into_iter()
        .map(|tile| (tile.width(), tile.height()))
        .collect::<Vec<_>>();
    assert_eq!(dimensions, vec![(4, 4), (4, 4)]);

    assert!(reader
        .read_tiles_cpu(&[])
        .expect("empty MIRAX batch")
        .is_empty());
    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(0, 0, 0, 3, 3)),
        Err(WsiError::TileRead { .. })
    ));
}

#[test]
fn associated_images_decode_cache_and_report_missing_names() {
    let fixture = MiraxFixture::complete();
    let slide = MiraxSlide::parse(&fixture.path).expect("parse synthetic MIRAX");

    let cache_hits = || {
        crate::core::execution_telemetry::test_count(
            crate::core::execution_telemetry::Event::MiraxAssociatedCacheHits,
        )
    };
    let hits_before = cache_hits();
    for (name, dimensions) in [
        ("macro", (12, 8)),
        ("label", (10, 6)),
        ("thumbnail", (8, 4)),
    ] {
        let image = slide
            .read_associated(name)
            .expect("decode associated image");
        assert_eq!((image.width(), image.height()), dimensions);
    }
    let first = slide
        .read_associated("thumbnail")
        .expect("read cached associated image");
    let second = slide
        .read_associated("thumbnail")
        .expect("repeat cached associated image");
    assert_eq!(first.as_u8(), second.as_u8());
    assert_eq!(cache_hits() - hits_before, 2);
    assert!(matches!(
        slide.read_associated("overview"),
        Err(WsiError::AssociatedImageNotFound(name)) if name == "overview"
    ));
    let reader = MiraxReader {
        slide: Arc::new(slide),
    };
    assert_eq!(
        reader
            .read_associated("macro")
            .expect("delegate associated read through SlideReader")
            .width(),
        12
    );
    let encoding = reader
        .associated_encoding("macro")
        .expect("measure MIRAX macro")
        .expect("MIRAX macro encoding");
    assert_eq!(encoding.compression, crate::core::types::Compression::Jpeg);
    assert_eq!(
        (encoding.decoded_bytes, encoding.encoded_bytes),
        (Some(12 * 8 * 3), Some(encode_jpeg(12, 8, 200).len() as u64))
    );
    assert_eq!(reader.associated_encoding("overview").unwrap(), None);
}

#[test]
fn public_slide_composes_region_across_sparse_nonhierarchical_positions() {
    let fixture = MiraxFixture::complete();
    let slide = Slide::open(&fixture.path).expect("open synthetic MIRAX through registry");
    let region = slide
        .read_region(&RegionRequest::new(0, 0, 0, (14, 0), (8, 8)))
        .expect("compose MIRAX region across a position gap");

    assert_eq!((region.width(), region.height()), (8, 8));
    let pixels = region.as_u8().expect("RGB MIRAX region");
    assert_ne!(&pixels[0..3], &[0, 0, 0]);
    assert_eq!(&pixels[2 * 3..3 * 3], &[0, 0, 0]);
    assert_eq!(&pixels[3 * 3..4 * 3], &[0, 0, 0]);
    assert_ne!(&pixels[4 * 3..5 * 3], &[0, 0, 0]);
}

#[test]
fn compressed_stitching_positions_compose_like_the_raw_position_buffer() {
    use std::io::Write;

    let across_gap = RegionRequest::new(0, 0, 0, (14, 0), (8, 8));
    let raw = MiraxFixture::complete();
    let expected = Slide::open(&raw.path)
        .unwrap()
        .read_region(&across_gap)
        .unwrap();

    let fixture = MiraxFixture::complete();
    let source = fixture.complete_slidedat();
    fixture.write_slidedat(&source.replacen(
        VALUE_VIMSLIDE_POSITION_BUFFER,
        VALUE_STITCHING_INTENSITY_LAYER,
        1,
    ));
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&position_buffer()).unwrap();
    fixture.replace_nonhier_record(0, &encoder.finish().unwrap());
    let actual = Slide::open(&fixture.path)
        .unwrap()
        .read_region(&across_gap)
        .unwrap();

    assert_eq!(actual.as_u8(), expected.as_u8());
}

fn open_public_slide() -> (MiraxFixture, Slide) {
    let fixture = MiraxFixture::complete();
    let slide = Slide::open(&fixture.path).expect("open synthetic MIRAX through registry");
    (fixture, slide)
}

fn public_tile_error(slide: &Slide, request: TileRequest) -> WsiError {
    match slide.read_tile(&request) {
        Ok(_) => panic!("invalid MIRAX request unexpectedly read a tile"),
        Err(error) => error,
    }
}

#[test]
fn public_slide_rejects_invalid_mirax_scene_before_later_indices() {
    let (_fixture, slide) = open_public_slide();
    assert!(matches!(
        public_tile_error(&slide, TileRequest::new(1, 1, 3, 0, 0)),
        WsiError::SceneOutOfRange { index: 1, count: 1 }
    ));
}

#[test]
fn public_slide_rejects_invalid_mirax_series_before_level() {
    let (_fixture, slide) = open_public_slide();
    assert!(matches!(
        public_tile_error(&slide, TileRequest::new(0, 1, 3, 0, 0)),
        WsiError::SeriesOutOfRange { index: 1, count: 1 }
    ));
}

#[test]
fn public_slide_rejects_invalid_mirax_level() {
    let (_fixture, slide) = open_public_slide();
    assert!(matches!(
        public_tile_error(&slide, TileRequest::new(0, 0, 3, 0, 0)),
        WsiError::LevelOutOfRange { level: 3, count: 3 }
    ));
}

#[test]
fn public_slide_rejects_invalid_mirax_plane() {
    let (_fixture, slide) = open_public_slide();
    for (plane, expected_axis) in [
        (PlaneSelection { z: 1, c: 0, t: 0 }, "z"),
        (PlaneSelection { z: 0, c: 1, t: 0 }, "c"),
        (PlaneSelection { z: 0, c: 0, t: 1 }, "t"),
    ] {
        let request = TileRequest::new(0, 0, 0, 0, 0).with_plane(plane);
        assert!(matches!(
            public_tile_error(&slide, request),
            WsiError::PlaneOutOfRange {
                axis,
                value: 1,
                max: 0,
            } if axis == expected_axis
        ));
    }
}

#[test]
fn poisoned_private_caches_recover_without_changing_output() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let fixture = MiraxFixture::complete();
    let slide = MiraxSlide::parse(&fixture.path).expect("parse synthetic MIRAX");
    let expected = slide
        .read_associated("macro")
        .expect("prime associated image");
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _guard = slide.associated_cache.lock().unwrap();
        panic!("poison MIRAX associated cache");
    }));
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _guard = slide.decoded_images.lock().unwrap();
        panic!("poison MIRAX decoded image cache");
    }));

    assert_eq!(
        slide
            .read_associated("macro")
            .expect("recover associated cache")
            .as_u8(),
        expected.as_u8()
    );
    let reader = MiraxReader {
        slide: Arc::new(slide),
    };
    assert_eq!(
        reader
            .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
            .expect("recover decoded image cache")
            .width(),
        16
    );
}

#[test]
fn associated_record_open_errors_retain_the_missing_path() {
    let fixture = MiraxFixture::complete();
    let _parsed = MiraxSlide::parse(&fixture.path).expect("parse synthetic MIRAX");
    let reused = MiraxSlide::parse(&fixture.path).expect("reuse synthetic MIRAX index");
    let missing = std::fs::canonicalize(&fixture.data_path).expect("resolve MIRAX data file");
    std::fs::remove_file(&missing).expect("remove MIRAX data file");

    assert!(matches!(
        reused.read_associated("macro"),
        Err(WsiError::IoWithPath { path, .. }) if path == missing
    ));
}

#[cfg(unix)]
#[test]
fn replaced_data_file_is_refused_instead_of_read() {
    let fixture = MiraxFixture::complete();
    let parsed = MiraxSlide::parse(&fixture.path).expect("parse synthetic MIRAX");
    let reused = MiraxSlide::parse(&fixture.path).expect("reuse synthetic MIRAX index");
    assert!(Arc::ptr_eq(&parsed.shared, &reused.shared));
    let data_path = std::fs::canonicalize(&fixture.data_path).expect("resolve MIRAX data file");
    crate::test_support::replace_file_with_copy(&data_path);

    let reader = MiraxReader {
        slide: Arc::new(reused),
    };
    for error in [
        reader
            .slide
            .read_associated("macro")
            .expect_err("a replaced data file must not be read"),
        reader
            .read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0))
            .expect_err("a replaced data file must not be read"),
    ] {
        assert!(
            matches!(
                &error,
                WsiError::InvalidSlide { path, message }
                    if *path == data_path
                        && message == "MIRAX data file changed after the slide was opened"
            ),
            "unexpected error: {error:?}"
        );
    }
    parsed
        .read_associated("macro")
        .expect("read the originally opened data file");
}

fn parse_with_limits(path: &Path, limits: crate::SlideLimits) -> Result<MiraxSlide, WsiError> {
    MiraxSlide::parse_with_config(
        path,
        BackendOpenConfig::new(CacheConfig::deterministic(), limits),
    )
}

#[test]
fn reopened_mirax_shares_one_parsed_index() {
    let fixture = MiraxFixture::complete();
    let first = MiraxSlide::parse(&fixture.path).unwrap();
    let second = MiraxSlide::parse(&fixture.path).unwrap();

    assert!(Arc::ptr_eq(&first.shared, &second.shared));
    assert_eq!(first.shared.dataset.id, second.shared.dataset.id);
}

#[test]
fn changed_mirax_files_reparse_the_index() {
    let fixture = MiraxFixture::complete();
    for changed in [
        &fixture.slidedat_path,
        &fixture.index_path,
        &fixture.data_path,
    ] {
        let before = MiraxSlide::parse(&fixture.path).unwrap();
        let modified = std::fs::metadata(changed).unwrap().modified().unwrap();
        File::options()
            .write(true)
            .open(changed)
            .unwrap()
            .set_modified(modified + std::time::Duration::from_secs(1))
            .unwrap();
        let after = MiraxSlide::parse(&fixture.path).unwrap();

        assert!(
            !Arc::ptr_eq(&before.shared, &after.shared),
            "{} changed",
            changed.display()
        );
    }
}

#[test]
fn mirax_opens_under_different_limits_parse_separately() {
    let fixture = MiraxFixture::complete();
    let default = MiraxSlide::parse(&fixture.path).unwrap();
    let smaller_regions = parse_with_limits(
        &fixture.path,
        crate::SlideLimits::default()
            .with_region_pixels(1024)
            .unwrap(),
    )
    .unwrap();
    assert!(!Arc::ptr_eq(&default.shared, &smaller_regions.shared));

    let strict = crate::SlideLimits::default()
        .with_tile_index_bytes(1)
        .unwrap();
    assert!(matches!(
        parse_with_limits(&fixture.path, strict),
        Err(WsiError::ResourceLimit {
            resource: "tile/frame index",
            ..
        })
    ));
}

#[test]
fn associated_records_read_at_open_respect_the_encoded_unit_limit() {
    let fixture = MiraxFixture::complete();
    // The dimension probe ends before the frame header, so opening reads the
    // whole record.
    let jpeg = with_comment_segments(&encode_jpeg(12, 8, 200), 1);
    fixture.replace_nonhier_record(1, &jpeg);
    let open = |encoded_unit_bytes| {
        let limits = crate::SlideLimits::default()
            .with_encoded_unit_bytes(encoded_unit_bytes)
            .unwrap();
        parse_with_limits(&fixture.path, limits)
    };

    let slide = open(jpeg.len() as u64).unwrap();
    assert_eq!(
        slide.shared.dataset.associated_images["macro"].dimensions,
        (12, 8)
    );
    let error = error(open(jpeg.len() as u64 - 1));
    assert!(
        matches!(
            &error,
            WsiError::InvalidSlide { message, .. } if message.contains("byte safety limit")
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn handles_sharing_an_index_keep_their_own_decoded_caches() {
    let fixture = MiraxFixture::complete();
    let first = MiraxReader {
        slide: Arc::new(MiraxSlide::parse(&fixture.path).unwrap()),
    };
    let second = MiraxReader {
        slide: Arc::new(MiraxSlide::parse(&fixture.path).unwrap()),
    };
    assert!(Arc::ptr_eq(&first.slide.shared, &second.slide.shared));
    let req = TileRequest::new(0, 0, 1, 0, 0);

    let expected = first.read_tile_cpu(&req).unwrap();
    first.read_tile_cpu(&req).unwrap();
    let actual = second.read_tile_cpu(&req).unwrap();

    assert_eq!(actual.as_u8(), expected.as_u8());
    assert_eq!(first.slide.probe.decodes(), 1);
    assert_eq!(second.slide.probe.decodes(), 1);
}

#[test]
fn mirax_batch_bounds_live_decoded_sources_independently_of_encoded_allowance() {
    let fixture = MiraxFixture::complete();
    let reader = MiraxReader {
        slide: Arc::new(
            MiraxSlide::parse_with_cache_config(
                &fixture.path,
                CacheConfig::default().with_shared_tile_bytes(0),
            )
            .unwrap(),
        ),
    };
    let reqs = [
        TileRequest::new(0, 0, 1, 0, 0),
        TileRequest::new(0, 0, 1, 2, 0),
    ];
    let expected: Vec<_> = reqs
        .iter()
        .map(|req| reader.read_tile_cpu(req).unwrap())
        .collect();
    let actual = reader.read_tiles_cpu(&reqs).unwrap();
    for (actual, expected) in actual.iter().zip(&expected) {
        assert_eq!(actual.as_u8(), expected.as_u8());
    }
    assert!(reader.slide.probe.prepared_peak_bytes() <= 16 * 16 * 3);
}
