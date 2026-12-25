use super::super::*;
use super::fixtures::*;
use crate::formats::tiff_family::test_support::{
    build_ndpi, build_ndpi_with_strips, build_tiff, SyntheticTag,
};

#[test]
fn detect_ndpi_container() {
    let file = build_ndpi(
        &[],
        vec![vec![
            long_tag(tags::IMAGE_WIDTH, 1024),
            long_tag(tags::IMAGE_LENGTH, 768),
        ]],
    );

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    assert!(interpreter.detect(&container));
}

#[test]
fn reject_non_ndpi_container() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 768),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    assert!(!interpreter.detect(&container));
}

#[test]
fn interpret_no_pyramid_levels_returns_error() {
    // Only a macro IFD (SOURCELENS -1).
    let file = build_ndpi(
        &[],
        vec![vec![
            long_tag(tags::IMAGE_WIDTH, 800),
            long_tag(tags::IMAGE_LENGTH, 600),
            float_tag(tags::NDPI_SOURCELENS, -1.0),
            long_tag(tags::STRIP_OFFSETS, 100),
            long_tag(tags::STRIP_BYTE_COUNTS, 500),
        ]],
    );

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let result = interpreter.interpret(&container);
    assert!(result.is_err());
    let err_msg = result.unwrap_err().to_string();
    assert!(
        err_msg.contains("No pyramid levels"),
        "expected 'No pyramid levels', got: {}",
        err_msg,
    );
}

#[test]
fn interpret_single_level() {
    let file = build_ndpi_with_jpeg_strips(&[(1024, 768, 40.0, 0)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    assert_eq!(layout.dataset.scenes.len(), 1);
    let series = &layout.dataset.scenes[0].series[0];
    assert_eq!(series.levels.len(), 9);
    assert_eq!(series.levels[0].dimensions, (1024, 768));
    assert_eq!(series.levels[1].dimensions, (512, 384));
    assert_eq!(series.levels[2].dimensions, (256, 192));
    assert_eq!(series.levels[8].dimensions, (4, 3));
    assert!((series.levels[0].downsample - 1.0).abs() < 0.001);
    assert_eq!(series.axes.z, 1);

    let key = TileSourceKey::plane0(0);
    assert!(layout.tile_sources.contains_key(&key));
}

#[test]
fn interpret_multi_level_sorted() {
    let file = build_ndpi_with_jpeg_strips(&[
        (512, 384, 20.0, 0), // Level 2 after the missing 2x level is synthesized.
        (2048, 1536, 40.0, 0),
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    let series = &layout.dataset.scenes[0].series[0];
    assert_eq!(series.levels.len(), 10);

    assert_eq!(series.levels[0].dimensions, (2048, 1536));
    assert!((series.levels[0].downsample - 1.0).abs() < 0.001);

    // Missing 2x level is synthesized, 4x level stays physical.
    assert_eq!(series.levels[1].dimensions, (1024, 768));
    assert_eq!(series.levels[2].dimensions, (512, 384));
    assert_eq!(series.levels[9].dimensions, (4, 3));
}

#[test]
fn interpret_z_stack() {
    let file = build_ndpi_with_jpeg_strips(&[
        (1024, 768, 40.0, 0), // z=0
        (1024, 768, 40.0, 1), // z=1
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    let series = &layout.dataset.scenes[0].series[0];
    assert_eq!(series.levels.len(), 9);
    assert_eq!(series.axes.z, 2);

    let key_z0 = TileSourceKey::plane0(0);
    let key_z1 = TileSourceKey {
        scene: 0usize,
        series: 0usize,
        level: 0u32,
        z: 1,
        c: 0,
        t: 0,
    };
    assert!(layout.tile_sources.contains_key(&key_z0));
    assert!(layout.tile_sources.contains_key(&key_z1));
}

#[test]
fn interpret_sizes_restart_tiles_for_the_level_and_each_plane() {
    let file = build_ndpi_with_dri_planes(&[0.0, 1.0], &[]);
    let container = TiffContainer::open(file.path()).unwrap();
    let layout = NdpiInterpreter.interpret(&container).unwrap();

    // Ten 16x16 MCUs per restart interval.
    let series = &layout.dataset.scenes[0].series[0];
    assert_eq!(series.axes.z, 2);
    assert!(matches!(
        series.levels[0].tile_layout,
        TileLayout::WholeLevel {
            width: 256,
            height: 128,
            virtual_tile_width: 160,
            virtual_tile_height: 16,
        }
    ));
    for (z, plane_ifd) in container.top_ifds().iter().enumerate() {
        let key = TileSourceKey {
            z: z as u32,
            ..TileSourceKey::plane0(0)
        };
        let TileSource::NdpiJpeg {
            ifd_id,
            tiles_across,
            tiles_down,
            restart_interval,
            ..
        } = &layout.tile_sources[&key]
        else {
            panic!("plane {z} has restart markers");
        };
        assert_eq!(ifd_id, plane_ifd);
        assert_eq!((*tiles_across, *tiles_down, *restart_interval), (2, 8, 10));
    }
}

#[test]
fn interpret_macro_associated_image() {
    let file = build_ndpi_with_jpeg_strips(&[
        (2048, 1536, 40.0, 0), // pyramid
        (800, 600, -1.0, 0),   // macro
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    assert!(layout.dataset.associated_images.contains_key("macro"));
    let macro_img = &layout.dataset.associated_images["macro"];
    assert_eq!(macro_img.dimensions, (800, 600));

    assert!(layout.associated_sources.contains_key("macro"));

    assert_eq!(layout.dataset.scenes[0].series[0].levels.len(), 10);
}

#[test]
fn interpret_preserves_jpeg_tables_for_macro_image() {
    let jpeg_tables = [0xFF, 0xD8, 0xFF, 0xD9];
    let file = build_ndpi_with_strips(
        &[
            (2048, 1536, 40.0, 0, Some(7)), // pyramid
            (800, 600, -1.0, 0, Some(7)),   // JPEG macro
        ],
        Some(jpeg_tables),
    );

    let container = TiffContainer::open(file.path()).unwrap();
    let layout = NdpiInterpreter.interpret(&container).unwrap();

    match layout.associated_sources.get("macro").unwrap() {
        TileSource::Stripped {
            compression,
            jpeg_tables: Some(actual),
            ..
        } => {
            assert_eq!(*compression, Compression::Jpeg);
            assert_eq!(actual, &jpeg_tables);
        }
        other => panic!("expected JPEG macro strip source with tables, got: {other:?}"),
    }
}

#[test]
fn interpret_skips_macro_with_missing_or_unequal_strip_arrays() {
    let two_short_offsets = (tags::STRIP_OFFSETS, 3, 2, [100, 0, 200, 0]);
    for strips in [
        vec![long_tag(tags::STRIP_OFFSETS, 100)],
        vec![long_tag(tags::STRIP_BYTE_COUNTS, 500)],
        vec![two_short_offsets, long_tag(tags::STRIP_BYTE_COUNTS, 500)],
    ] {
        let mut macro_ifd = vec![
            long_tag(tags::IMAGE_WIDTH, 800),
            long_tag(tags::IMAGE_LENGTH, 600),
            float_tag(tags::NDPI_SOURCELENS, -1.0),
        ];
        macro_ifd.extend(strips);
        let file = build_ndpi_with_dri_planes(&[0.0], &[macro_ifd]);

        let container = TiffContainer::open(file.path()).unwrap();
        let layout = NdpiInterpreter.interpret(&container).unwrap();
        assert!(layout.dataset.associated_images.is_empty());
        assert!(layout.associated_sources.is_empty());
    }
}

#[test]
fn negative_two_sourcelens_is_not_exposed_as_public_thumbnail() {
    let file = build_ndpi_with_strips(
        &[
            (2048, 1536, 40.0, 0, Some(7)), // pyramid
            (196, 572, -2.0, 0, Some(1)),   // thumbnail
        ],
        None,
    );

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    assert!(!layout.dataset.associated_images.contains_key("thumbnail"));
    assert!(!layout.associated_sources.contains_key("thumbnail"));
    assert!(layout.dataset.associated_images.is_empty());
    assert!(layout.associated_sources.is_empty());
}

#[test]
fn interpret_properties_parsed() {
    let file = build_ndpi_with_jpeg_strips(&[(1024, 768, 40.0, 0)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    assert_eq!(layout.dataset.properties.vendor(), Some("hamamatsu"));
}

#[test]
fn interpret_mcu_geometry_determines_tile_source() {
    // The fixture JPEG has no DRI marker, so its level needs a full decode.
    let file = build_ndpi_with_jpeg_strips(&[(1024, 768, 40.0, 0)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    match &layout.tile_sources[&TileSourceKey::plane0(0)] {
        TileSource::NdpiFullDecode { .. } => {}
        other => panic!("expected NdpiFullDecode, got: {:?}", other),
    }
}

#[test]
fn interpret_adds_synthetic_power_of_two_levels_between_sparse_physical_ifds() {
    let file = build_ndpi_with_jpeg_strips(&[(1024, 768, 40.0, 0), (256, 192, 20.0, 0)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    assert!(
        matches!(
            layout.dataset.scenes[0].series[0].levels[1].tile_layout,
            TileLayout::WholeLevel {
                virtual_tile_width: 256,
                virtual_tile_height: 256,
                ..
            }
        ),
        "synthetic source tiles must remain bounded independently of level size"
    );

    match &layout.tile_sources[&TileSourceKey::plane0(1)] {
        TileSource::SyntheticDownsample { base_level, factor } => {
            assert_eq!(*base_level, 0);
            assert_eq!(*factor, 2);
        }
        other => panic!("expected SyntheticDownsample, got: {:?}", other),
    }

    match &layout.tile_sources[&TileSourceKey::plane0(2)] {
        TileSource::NdpiFullDecode { .. } => {}
        other => panic!("expected physical NDPI level, got: {:?}", other),
    }

    match &layout.tile_sources[&TileSourceKey::plane0(3)] {
        TileSource::SyntheticDownsample { base_level, factor } => {
            assert_eq!(*base_level, 2);
            assert_eq!(*factor, 2);
        }
        other => panic!("expected SyntheticDownsample, got: {:?}", other),
    }
}

#[test]
fn interpret_points_consecutive_synthetic_levels_at_nearest_physical_base() {
    let file = build_ndpi_with_jpeg_strips(&[(1024, 768, 40.0, 0), (128, 96, 5.0, 0)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = NdpiInterpreter;
    let layout = interpreter.interpret(&container).unwrap();

    match &layout.tile_sources[&TileSourceKey::plane0(2)] {
        TileSource::SyntheticDownsample { base_level, factor } => {
            assert_eq!(*base_level, 0);
            assert_eq!(*factor, 4);
        }
        other => panic!("expected SyntheticDownsample, got: {:?}", other),
    }

    match &layout.tile_sources[&TileSourceKey::plane0(3)] {
        TileSource::NdpiFullDecode { .. } => {}
        other => panic!("expected physical NDPI level, got: {:?}", other),
    }
}
