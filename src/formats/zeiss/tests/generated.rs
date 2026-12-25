use super::fixtures::*;
use crate::core::hash::Quickhash1;
use crate::core::registry::{ConfiguredDatasetReader, FormatProbe, ProbeConfidence, SlideReader};
use crate::core::types::{PlaneSelection, RegionRequest, TileRequest, TileViewRequest};
use crate::formats::zeiss::slide::{ZeissReader, ZeissSlide};
use crate::formats::zeiss::{ZeissBackend, FILE_MAGIC};
use crate::WsiError;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

#[test]
fn probe_distinguishes_missing_short_wrong_and_valid_czi_files() {
    let backend = ZeissBackend;
    let directory = tempfile::tempdir().expect("probe directory");
    let missing = backend
        .probe(&directory.path().join("missing.czi"))
        .expect("missing probe result");
    assert!(!missing.detected);
    assert!(missing.vendor.is_empty());

    for bytes in [b"short".as_slice(), b"not-a-czi-header!".as_slice()] {
        let mut file = tempfile::NamedTempFile::new().expect("probe fixture");
        file.write_all(bytes).expect("write probe fixture");
        let result = backend.probe(file.path()).expect("probe result");
        assert!(!result.detected);
    }

    let fixture = main_fixture();
    let result = backend.probe(fixture.path()).expect("valid probe result");
    assert!(result.detected);
    assert_eq!(result.vendor, "zeiss");
    assert!(matches!(result.confidence, ProbeConfidence::Definite));
}

#[test]
fn generated_czi_opens_with_metadata_levels_and_regions() {
    let fixture = main_fixture();
    let reader = ZeissBackend
        .open(fixture.path())
        .expect("open generated CZI");
    let dataset = reader.dataset();
    assert_eq!(dataset.scenes.len(), 1);
    let series = &dataset.scenes[0].series[0];
    assert_eq!(series.levels.len(), 2);
    assert_eq!(series.levels[0].dimensions, (4, 2));
    assert_eq!(series.levels[1].dimensions, (2, 1));
    assert_eq!(series.channels.len(), 1);
    assert_eq!(series.channels[0].name.as_deref(), Some("Brightfield"));
    assert_eq!(series.channels[0].color, Some([0x11, 0x22, 0x33]));
    assert_eq!(dataset.properties.get("openslide.vendor"), Some("zeiss"));
    assert_eq!(dataset.properties.get("openslide.mpp-x"), Some("0.250000"));
    assert_eq!(dataset.properties.get("openslide.mpp-y"), Some("0.500000"));
    assert_eq!(
        dataset.properties.get("openslide.objective-power"),
        Some("40")
    );
    assert_eq!(dataset.properties.get("openslide.region[0].x"), Some("0"));
    assert_eq!(dataset.properties.get("openslide.region[0].y"), Some("0"));
    assert_eq!(
        dataset.properties.get("openslide.region[0].width"),
        Some("4")
    );
    assert_eq!(
        dataset.properties.get("openslide.region[0].height"),
        Some("2")
    );
    assert_eq!(dataset.associated_images["label"].dimensions, (2, 1));
    assert_eq!(dataset.associated_images["macro"].dimensions, (1, 1));
    // The fixture stores bytes 0..=31 as its two header GUIDs, hashed in file order.
    let mut quickhash = Quickhash1::new();
    quickhash.update(&std::array::from_fn::<u8, 32, _>(|index| index as u8));
    quickhash.hash_string(&metadata_xml(4, 2));
    assert_eq!(
        dataset.properties.get("openslide.quickhash-1"),
        quickhash.finish().as_deref()
    );
}

#[test]
fn generated_czi_reads_tiles_batches_levels_and_cache_hits() {
    let fixture = main_fixture();
    let slide = ZeissSlide::parse(fixture.path()).expect("parse generated CZI");
    let composed = slide
        .scene_level_image(0, 0)
        .expect("compose full-resolution level");
    assert_eq!((composed.width, composed.height), (4, 2));
    assert_eq!(
        composed.data.as_u8(),
        Some(
            [
                1, 2, 3, 4, 5, 6, 13, 14, 15, 16, 17, 18, 7, 8, 9, 10, 11, 12, 19, 20, 21, 22, 23,
                24,
            ]
            .as_slice()
        )
    );
    let reduced = slide
        .scene_level_image(0, 1)
        .expect("compose reduced level");
    assert_eq!(
        reduced.data.as_u8(),
        Some([28, 29, 30, 31, 32, 33].as_slice())
    );

    let reader = ZeissBackend
        .open(fixture.path())
        .expect("open generated CZI");
    let level_zero = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let tile = reader
        .read_tile_cpu(&level_zero)
        .expect("read level-zero tile");
    assert_eq!((tile.width, tile.height, tile.channels), (4, 2, 3));
    assert_eq!(
        tile.data.as_u8().expect("u8 RGB"),
        &[1, 2, 3, 4, 5, 6, 13, 14, 15, 16, 17, 18, 7, 8, 9, 10, 11, 12, 19, 20, 21, 22, 23, 24,]
    );
    let cached = reader.read_tile_cpu(&level_zero).expect("read cached tile");
    assert_eq!(cached.data.as_u8(), tile.data.as_u8());

    let level_one = TileRequest::new(0usize, 0usize, 1u32, 0, 0);
    let downsampled = reader.read_tile_cpu(&level_one).expect("read reduced tile");
    assert_eq!((downsampled.width, downsampled.height), (2, 1));
    assert_eq!(
        downsampled.data.as_u8(),
        Some([28, 29, 30, 31, 32, 33].as_slice())
    );

    let batch = reader
        .read_tiles_cpu(&[level_zero.clone(), level_one])
        .expect("read mixed-level batch");
    assert_eq!(batch.len(), 2);

    let poisoned_slide =
        Arc::new(ZeissSlide::parse(fixture.path()).expect("parse CZI for poisoned-cache recovery"));
    let poison_target = poisoned_slide.clone();
    assert!(std::panic::catch_unwind(AssertUnwindSafe(move || {
        let _guard = poison_target
            .associated_cache
            .lock()
            .expect("unpoisoned associated cache");
        panic!("poison associated cache for recovery test");
    }))
    .is_err());
    let poison_target = poisoned_slide.clone();
    assert!(std::panic::catch_unwind(AssertUnwindSafe(move || {
        let _guard = poison_target
            .tile_cache
            .lock()
            .expect("unpoisoned tile cache");
        panic!("poison tile cache for recovery test");
    }))
    .is_err());
    let poison_target = poisoned_slide.clone();
    assert!(std::panic::catch_unwind(AssertUnwindSafe(move || {
        let _guard = poison_target.czi.lock().expect("unpoisoned CZI reader");
        panic!("poison CZI reader for recovery test");
    }))
    .is_err());
    let recovery_slide = poisoned_slide.clone();
    let poisoned_reader = ZeissReader {
        slide: poisoned_slide,
    };
    let recovered = poisoned_reader
        .read_associated("label")
        .expect("poisoned private caches recover");
    assert_eq!((recovered.width, recovered.height), (2, 1));
    let recovered = poisoned_reader
        .read_tile_cpu(&TileRequest::new(0usize, 0usize, 0u32, 0, 0))
        .expect("poisoned tile cache recovers");
    assert_eq!((recovered.width, recovered.height), (4, 2));
    let recovered = recovery_slide
        .scene_level_image(0, 0)
        .expect("poisoned CZI reader recovers");
    assert_eq!((recovered.width, recovered.height), (4, 2));
}

#[test]
fn generated_czi_internal_reader_region_display_and_associated_reads_are_deterministic() {
    let fixture = main_fixture();
    let source = ZeissBackend
        .open(fixture.path())
        .expect("open generated CZI with the internal reader");
    let slide = crate::Slide::from_source(source, Arc::new(crate::TileCache::new(1024 * 1024)));
    let region = slide
        .read_region(&RegionRequest::new(0usize, 0usize, 0u32, (1, 0), (3, 2)))
        .expect("read generated CZI region");
    assert_eq!((region.width, region.height), (3, 2));
    assert_eq!(
        region.data.as_u8(),
        Some([4, 5, 6, 13, 14, 15, 16, 17, 18, 10, 11, 12, 19, 20, 21, 22, 23, 24,].as_slice())
    );

    let display = slide
        .read_display_tile(&TileViewRequest::new(0usize, 0usize, 0u32, 1, 0, 2, 1))
        .expect("read generated CZI display tile");
    assert_eq!((display.width, display.height), (2, 1));
    assert_eq!(
        display.data.as_u8(),
        Some([13, 14, 15, 16, 17, 18].as_slice())
    );

    let label = slide.read_associated("label").expect("read label JPEG");
    assert_eq!((label.width, label.height, label.channels), (2, 1, 3));
    let cached_label = slide.read_associated("label").expect("read cached label");
    assert_eq!(cached_label.data.as_u8(), label.data.as_u8());
    let macro_image = slide.read_associated("macro").expect("read embedded CZI");
    assert_eq!((macro_image.width, macro_image.height), (1, 1));
    assert_eq!(macro_image.data.as_u8(), Some([9, 8, 7].as_slice()));
    assert!(matches!(
        slide.read_associated("thumbnail"),
        Err(WsiError::AssociatedImageNotFound(name)) if name == "thumbnail"
    ));
}

#[test]
fn raw_display_tiles_must_name_one_native_tile() {
    let jpeg = jpeg_rgb(8, 8, &[200, 80, 20].repeat(8 * 8));
    let mut compressed = SubblockSpec::bgr24(0, 0, 8, 8, jpeg.clone());
    compressed.compression = 1;
    let fixture = write_fixture(&[compressed], &[], &metadata_xml(8, 8));
    let reader = ZeissReader {
        slide: Arc::new(ZeissSlide::parse(fixture.path()).expect("parse JPEG-compressed CZI")),
    };
    let crate::TileLayout::Regular {
        tile_width,
        tile_height,
        ..
    } = reader.slide.dataset.scenes[0].series[0].levels[0].tile_layout
    else {
        panic!("CZI levels use regular tiles");
    };
    let view = |col, row, width, height| {
        TileViewRequest::new(0usize, 0usize, 0u32, col, row, width, height)
    };

    let raw = reader
        .read_raw_compressed_display_tile(&view(0, 0, tile_width, tile_height))
        .expect("raw display tile on the native grid");
    assert_eq!(raw.data(), jpeg);
    let error = reader
        .read_raw_compressed_display_tile(&view(0, 0, tile_width + 1, tile_height))
        .expect_err("display tile size differs from the native size");
    assert!(
        matches!(
            &error,
            WsiError::Unsupported { reason } if *reason == format!(
                "Zeiss raw JPEG display tile size {}x{tile_height} does not match native tile size {tile_width}x{tile_height}",
                tile_width + 1
            )
        ),
        "{error:?}"
    );
    assert!(matches!(
        reader.read_raw_compressed_display_tile(&view(1, 0, tile_width, tile_height)),
        Err(WsiError::TileRead { col: 1, row: 0, .. })
    ));
}

#[test]
fn generated_czi_reports_index_bounds_and_corrupt_input_context() {
    let fixture = main_fixture();
    let reader = ZeissBackend
        .open(fixture.path())
        .expect("open generated CZI");
    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(1usize, 0usize, 0u32, 0, 0)),
        Err(WsiError::SceneOutOfRange { index: 1, count: 1 })
    ));
    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(0usize, 1usize, 0u32, 0, 0)),
        Err(WsiError::SeriesOutOfRange { index: 1, count: 1 })
    ));
    let bad_series = TileRequest::new(0usize, 1usize, 0u32, 0, 0);
    assert!(matches!(
        reader.read_tiles_cpu(&[bad_series.clone(), bad_series]),
        Err(WsiError::SeriesOutOfRange { index: 1, count: 1 })
    ));
    assert!(matches!(
        reader.read_tile_cpu(&TileRequest::new(0usize, 0usize, 9u32, 0, 0)),
        Err(WsiError::LevelOutOfRange { level: 9, count: 2 })
    ));
    for (col, row) in [(-1, 0), (0, -1), (1, 0), (0, 1)] {
        let error = reader
            .read_tile_cpu(&TileRequest::new(0usize, 0usize, 0u32, col, row))
            .expect_err("out-of-range tile must fail");
        assert!(matches!(error, WsiError::TileRead { .. }));
    }

    let mut truncated = build_czi_bytes(
        &[SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3])],
        &[],
        &metadata_xml(1, 1),
    );
    truncated.truncate(64);
    let mut file = tempfile::Builder::new()
        .suffix(".czi")
        .tempfile()
        .expect("truncated fixture");
    file.write_all(&truncated).expect("write truncated fixture");
    let error = match ZeissBackend.open(file.path()) {
        Ok(_) => panic!("truncated CZI unexpectedly opened"),
        Err(error) => error,
    };
    assert!(matches!(error, WsiError::InvalidSlide { .. }));
    assert!(error.to_string().contains("file header"));

    let mut wrong_magic = vec![0; 544];
    wrong_magic[..FILE_MAGIC.len()].copy_from_slice(FILE_MAGIC);
    wrong_magic[0] = b'X';
    let mut file = tempfile::Builder::new()
        .suffix(".czi")
        .tempfile()
        .expect("wrong-magic fixture");
    file.write_all(&wrong_magic)
        .expect("write wrong-magic fixture");
    let error = match ZeissBackend.open(file.path()) {
        Ok(_) => panic!("wrong-magic CZI unexpectedly opened"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("magic"));
}

#[test]
fn single_decoded_reads_reject_planes_outside_the_dataset_axes() {
    let fixture = main_fixture();
    let reader = ZeissReader {
        slide: Arc::new(ZeissSlide::parse(fixture.path()).expect("parse generated CZI")),
    };
    let default_plane = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    for cached in [false, true] {
        if cached {
            reader
                .read_tile_cpu(&default_plane)
                .expect("cache the default-plane tile");
        }
        for (axis, plane) in [
            ("z", PlaneSelection::new(1, 0, 0)),
            ("c", PlaneSelection::new(0, 1, 0)),
            ("t", PlaneSelection::new(0, 0, 1)),
        ] {
            let req = default_plane.clone().with_plane(plane);
            for error in [
                reader.read_tile_cpu(&req).expect_err("single read"),
                reader
                    .read_tiles_cpu(std::slice::from_ref(&req))
                    .expect_err("one-tile batch"),
            ] {
                assert!(
                    matches!(
                        &error,
                        WsiError::PlaneOutOfRange { axis: actual, value: 1, max: 0 }
                            if actual == axis
                    ),
                    "cached={cached}: {error:?}"
                );
            }
        }
    }
}

#[test]
fn public_czi_reader_obeys_metadata_and_index_limits() {
    let fixture = main_fixture();
    for limits in [
        crate::SlideLimits::default()
            .with_metadata_value_bytes(32)
            .unwrap(),
        crate::SlideLimits::default()
            .with_tile_index_bytes(32)
            .unwrap(),
        crate::SlideLimits::default()
            .with_encoded_unit_bytes(1)
            .unwrap(),
    ] {
        let result = crate::Slide::open_with_options(
            fixture.path(),
            crate::SlideOpenOptions::default().with_limits(limits),
        );
        assert!(
            matches!(result, Err(WsiError::ResourceLimit { .. })),
            "expected configured CZI resource limit: {result:?}"
        );
    }
}

#[test]
fn public_czi_reader_does_not_overlay_multiple_planes() {
    let fixture = write_fixture(
        &[SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3])],
        &[],
        &metadata_xml(1, 1).replace("<SizeS>1</SizeS>", "<SizeS>1</SizeS><SizeZ>2</SizeZ>"),
    );
    let error = crate::Slide::open(fixture.path()).unwrap_err();
    assert!(error.to_string().contains("single-plane"), "{error}");
}

#[test]
fn jpeg_attachment_probe_obeys_the_encoded_unit_limit() {
    let fixture = write_fixture(
        &[SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3])],
        &[AttachmentSpec {
            name: "Label",
            file_type: "JPG",
            data: jpeg_rgb(1, 1, &[10, 20, 30]),
        }],
        &metadata_xml(1, 1),
    );
    let limits = crate::SlideLimits::default()
        .with_encoded_unit_bytes(100)
        .unwrap();
    let result = crate::Slide::open_with_options(
        fixture.path(),
        crate::SlideOpenOptions::default().with_limits(limits),
    );
    assert!(
        matches!(result, Err(WsiError::ResourceLimit { .. })),
        "{result:?}"
    );
}
