use super::super::common::compression_from_tag;
use super::metadata::{extract_encode_info_bytes, extract_iscan_fragment_bytes};
use super::stitching::{joint_delta, ventana_snake_coords, BifArea, BifTile};
use super::*;
use crate::formats::tiff_family::test_support::{build_tiff, SyntheticTag};

fn encode_info() -> &'static str {
    r#"<EncodeInfo>
        <SlideStitchInfo>
            <ImageInfo AOIScanned="1" NumCols="3" NumRows="2" Width="748" Height="504"
                       Pos-X="100" Pos-Y="200">
                <TileJointInfo Direction="RIGHT" OverlapX="10" OverlapY="0" Confidence="100"
                               Tile1="1" Tile2="2"/>
                <TileJointInfo Direction="UP" OverlapX="0" OverlapY="8" Confidence="100"
                               Tile1="1" Tile2="4"/>
            </ImageInfo>
        </SlideStitchInfo>
    </EncodeInfo>"#
}

#[test]
fn interpret_builds_stitched_pyramid_associated_images_and_properties() {
    let level0_description = format!("level=0;{}", encode_info());
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 768),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, &level0_description),
            SyntheticTag::ascii(
                tags::XMP,
                r#"<xmp><iScan Magnification="40" ScanRes="0.25" Scanner="DP200"/></xmp>"#,
            ),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 384),
            SyntheticTag::long(tags::IMAGE_LENGTH, 256),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 33004),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "level=1"),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 96),
            SyntheticTag::long(tags::IMAGE_LENGTH, 64),
            SyntheticTag::long(tags::TILE_WIDTH, 32),
            SyntheticTag::long(tags::TILE_LENGTH, 32),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "thumbnail"),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 120),
            SyntheticTag::long(tags::IMAGE_LENGTH, 80),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::long(tags::STRIP_OFFSETS, 0),
            SyntheticTag::long(tags::STRIP_BYTE_COUNTS, 0),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "label image"),
        ],
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = VentanaInterpreter;

    assert!(interpreter.detect(&container));
    assert_eq!(interpreter.vendor_name(), "ventana");
    let layout = interpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels.len(), 2);
    assert_eq!(levels[0].dimensions, (748, 504));
    assert_eq!(levels[1].dimensions, (374, 252));
    assert!(matches!(
        levels[0].tile_layout,
        TileLayout::Irregular { .. }
    ));
    let TileLayout::Irregular { tiles, .. } = &levels[0].tile_layout else {
        unreachable!("level 0 was already characterized as irregular");
    };
    assert!(tiles.values().all(|entry| entry.dimensions == (256, 256)));
    assert!(tiles.values().all(|entry| entry.tiff_tile_index.is_none()));
    let TileLayout::Irregular {
        tile_advance: level0_advance,
        ..
    } = &levels[0].tile_layout
    else {
        unreachable!("level 0 was already characterized as irregular");
    };
    // Level 1 is the level-0 tilemap at half scale: each 256x256 stored tile
    // supplies 2x2 cells of 128x128, placed at the halved stitched advance.
    let TileLayout::Irregular {
        tile_advance,
        tiles: level1_tiles,
        ..
    } = &levels[1].tile_layout
    else {
        panic!("reduced Ventana levels use the stitched tilemap");
    };
    assert_eq!(
        *tile_advance,
        (level0_advance.0 / 2.0, level0_advance.1 / 2.0)
    );
    assert_eq!(level1_tiles.len(), tiles.len());
    assert!(level1_tiles
        .values()
        .all(|entry| entry.dimensions == (128, 128) && !entry.has_explicit_extent()));
    assert!(matches!(
        layout.tile_sources[&TileSourceKey {
            scene: 0,
            series: 0,
            level: 1,
            z: 0,
            c: 0,
            t: 0,
        }],
        TileSource::TiledIfdSubtiles {
            subtiles_per_tile: 2,
            ..
        }
    ));
    assert_eq!(layout.tile_sources.len(), 2);
    assert_eq!(
        layout.dataset.associated_images["thumbnail"].dimensions,
        (96, 64)
    );
    assert_eq!(
        layout.dataset.associated_images["macro"].dimensions,
        (120, 80)
    );
    assert!(matches!(
        layout.associated_sources["thumbnail"],
        TileSource::TiledIfd { .. }
    ));
    assert!(matches!(
        layout.associated_sources["macro"],
        TileSource::Stripped { .. }
    ));
    let properties = &layout.dataset.properties;
    assert_eq!(properties.get("openslide.objective-power"), Some("40"));
    assert_eq!(properties.get("openslide.mpp-x"), Some("0.25"));
    assert_eq!(properties.get("openslide.mpp-y"), Some("0.25"));
    assert_eq!(properties.get("ventana.Scanner"), Some("DP200"));
    assert!(properties
        .get("openslide.comment")
        .is_some_and(|value| value.starts_with("level=0")));
}

#[test]
fn interpret_rejects_reduced_levels_with_a_different_tile_size() {
    // OpenSlide's subtile arithmetic assumes level-0 tile sizes at every level
    // and refuses such slides as "Inconsistent TIFF tile sizes".
    let level0_description = format!("level=0;{}", encode_info());
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 768),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, &level0_description),
            SyntheticTag::ascii(tags::XMP, "<xmp><iScan/></xmp>"),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 384),
            SyntheticTag::long(tags::IMAGE_LENGTH, 256),
            SyntheticTag::long(tags::TILE_WIDTH, 128),
            SyntheticTag::long(tags::TILE_LENGTH, 128),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "level=1"),
        ],
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let error = VentanaInterpreter.interpret(&container).unwrap_err();
    assert!(
        error.to_string().contains("differs from level 0"),
        "{error}"
    );
}

#[test]
fn reduced_tilemap_keeps_fractional_subtile_extents_and_skips_clipped_cells() {
    let bif = BifInfo {
        areas: vec![BifArea {
            x: 0,
            y: 0,
            start_col: 0,
            start_row: 0,
            tiles_across: 2,
            tiles_down: 3,
        }],
        tiles: Vec::new(),
        tile_advance_x: 1000.0,
        tile_advance_y: 1300.0,
    };
    // At 32x the 1024x1360 stored tile yields 32 x 42.5 subtiles; Cairo
    // paints each from a ceil-sized 32x43 surface. Rows 0..3 map to stored
    // offsets 0, 42.5 and 85; a 100-row stored image clips the third.
    let stored = VentanaStoredLevel {
        width: 4000,
        height: 100,
        tile_width: 1024,
        tile_height: 1360,
    };
    let TileLayout::Irregular {
        tile_advance,
        tiles,
        ..
    } = ventana_tilemap_layout(&bif, 32, &stored).unwrap()
    else {
        panic!("Ventana tilemaps are irregular");
    };
    assert_eq!(tile_advance, (1000.0 / 32.0, 1300.0 / 32.0));
    assert_eq!(tiles.len(), 6);
    for entry in tiles.values() {
        assert_eq!(entry.dimensions, (32, 43));
        assert_eq!(entry.extent(), (32.0, 42.5));
    }

    let clipped = VentanaStoredLevel {
        height: 85,
        ..stored
    };
    let TileLayout::Irregular { tiles, .. } = ventana_tilemap_layout(&bif, 32, &clipped).unwrap()
    else {
        panic!("Ventana tilemaps are irregular");
    };
    let mut kept: Vec<_> = tiles.keys().copied().collect();
    kept.sort_unstable();
    assert_eq!(kept, vec![(0, 0), (0, 1), (1, 0), (1, 1)]);
}

#[test]
fn interpret_requires_pyramid_encode_info_and_scanned_areas() {
    let no_pyramid = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 64),
        SyntheticTag::long(tags::IMAGE_LENGTH, 64),
        SyntheticTag::ascii(tags::XMP, "<iScan/>"),
    ]]);
    let container = TiffContainer::open(no_pyramid.path()).unwrap();
    assert!(VentanaInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("no tiled pyramid IFDs"));

    let missing_xml = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 64),
        SyntheticTag::long(tags::IMAGE_LENGTH, 64),
        SyntheticTag::long(tags::TILE_WIDTH, 32),
        SyntheticTag::long(tags::TILE_LENGTH, 32),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "level=0"),
    ]]);
    let container = TiffContainer::open(missing_xml.path()).unwrap();
    assert!(VentanaInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("no EncodeInfo XML"));

    let description = "level=0;<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned=\"0\" NumCols=\"1\" NumRows=\"1\"/></SlideStitchInfo></EncodeInfo>";
    let unscanned = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 64),
        SyntheticTag::long(tags::IMAGE_LENGTH, 64),
        SyntheticTag::long(tags::TILE_WIDTH, 32),
        SyntheticTag::long(tags::TILE_LENGTH, 32),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, description),
    ]]);
    let container = TiffContainer::open(unscanned.path()).unwrap();
    assert!(VentanaInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("no scanned areas"));
}

// ── parse_level0_xml ────────────────────────────────────────────

#[test]
fn parse_level0_xml_basic() {
    let xml = r#"<EncodeInfo>
            <SlideStitchInfo>
                <ImageInfo AOIScanned="1" NumCols="3" NumRows="2" Width="256" Height="256"
                           Pos-X="0" Pos-Y="0">
                    <TileJointInfo Direction="RIGHT" OverlapX="10" OverlapY="0" Confidence="100"
                                   Tile1="1" Tile2="2"/>
                    <TileJointInfo Direction="UP" OverlapX="0" OverlapY="8" Confidence="100"
                                   Tile1="1" Tile2="4"/>
                </ImageInfo>
            </SlideStitchInfo>
        </EncodeInfo>"#;

    let bif = parse_level0_xml(xml, 256, 256).unwrap();
    assert_eq!(bif.areas.len(), 1);
    assert_eq!(bif.areas[0].tiles_across, 3);
    assert_eq!(bif.areas[0].tiles_down, 2);
    // X: 256 + (-10 * 100) / 100 = 246
    assert!((bif.tile_advance_x - 246.0).abs() < 1e-6);
    // Y: 256 + (-8 * 100) / 100 = 248
    assert!((bif.tile_advance_y - 248.0).abs() < 1e-6);
}

#[test]
fn parse_level0_xml_skips_unscanned() {
    let xml = r#"<EncodeInfo>
            <SlideStitchInfo>
                <ImageInfo AOIScanned="0" NumCols="3" NumRows="2"
                           Pos-X="0" Pos-Y="0"/>
                <ImageInfo AOIScanned="1" NumCols="2" NumRows="1"
                           Pos-X="100" Pos-Y="100"/>
            </SlideStitchInfo>
        </EncodeInfo>"#;

    let bif = parse_level0_xml(xml, 256, 256).unwrap();
    assert_eq!(bif.areas.len(), 1);
    assert_eq!(bif.areas[0].tiles_across, 2);
    assert_eq!(bif.areas[0].tiles_down, 1);
}

#[test]
fn parse_level0_xml_no_joints_uses_tile_size() {
    let xml = r#"<EncodeInfo>
            <SlideStitchInfo>
                <ImageInfo AOIScanned="1" NumCols="2" NumRows="2"
                           Pos-X="0" Pos-Y="0"/>
            </SlideStitchInfo>
        </EncodeInfo>"#;

    let bif = parse_level0_xml(xml, 256, 256).unwrap();
    assert!((bif.tile_advance_x - 256.0).abs() < 1e-6);
    assert!((bif.tile_advance_y - 256.0).abs() < 1e-6);
}

#[test]
fn parse_level0_xml_missing_slide_stitch_info_errors() {
    let xml = r#"<EncodeInfo>
            <SomeOtherElement/>
        </EncodeInfo>"#;

    let result = parse_level0_xml(xml, 256, 256);
    assert!(result.is_err());
    let msg = match result {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected error"),
    };
    assert!(msg.contains("SlideStitchInfo"), "got: {}", msg);
}

#[test]
fn parse_level0_xml_rejects_invalid_or_overflowing_tile_grids() {
    for (num_cols, num_rows) in [
        ("0", "1"),
        ("1", "0"),
        ("1000001", "1"),
        ("9223372036854775807", "2"),
    ] {
        let xml = format!(
            r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="{num_cols}" NumRows="{num_rows}" Pos-X="0" Pos-Y="0"/></SlideStitchInfo></EncodeInfo>"#
        );

        let error = match parse_level0_xml(&xml, 256, 256) {
            Ok(_) => panic!("invalid Ventana tile grids must be rejected"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("tile grid"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn cve_2026_48977_negative_row_count_is_rejected() {
    let xml = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="11" NumRows="-17" Pos-X="0" Pos-Y="0"/></SlideStitchInfo></EncodeInfo>"#;

    let error = match parse_level0_xml(xml, 256, 256) {
        Err(error) => error,
        Ok(_) => panic!("CVE-2026-48977 negative tile count must be rejected"),
    };
    assert!(error.to_string().contains("tile grid dimensions"));
}

#[test]
fn parse_level0_xml_rejects_coordinate_and_confidence_overflow() {
    let coordinate = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="1" NumRows="1" Pos-X="0" Pos-Y="9223372036854775807"/></SlideStitchInfo></EncodeInfo>"#;
    let error = match parse_level0_xml(coordinate, 256, 256) {
        Err(error) => error,
        Ok(_) => panic!("out-of-range Ventana coordinate must fail"),
    };
    assert!(error.to_string().contains("Pos-Y"));

    let confidence = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="2" NumRows="1" Pos-X="0" Pos-Y="0"><TileJointInfo Direction="RIGHT" OverlapX="1" OverlapY="0" Confidence="9223372036854775807" Tile1="1" Tile2="2"/><TileJointInfo Direction="RIGHT" OverlapX="1" OverlapY="0" Confidence="9223372036854775807" Tile1="1" Tile2="2"/></ImageInfo></SlideStitchInfo></EncodeInfo>"#;
    let error = match parse_level0_xml(confidence, 256, 256) {
        Err(error) => error,
        Ok(_) => panic!("overflowing Ventana confidence total must fail"),
    };
    assert!(error.to_string().contains("Confidence"));
}

#[test]
fn parse_level0_xml_names_the_axis_whose_overlap_total_overflows() {
    let area = |grid: &str, joints: &str| {
        format!(
            r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" {grid} Pos-X="0" Pos-Y="0">{joints}</ImageInfo></SlideStitchInfo></EncodeInfo>"#
        )
    };
    let joint = |direction: &str, overlap: &str, confidence: i64| {
        format!(
            r#"<TileJointInfo Direction="{direction}" OverlapX="{overlap}" OverlapY="{overlap}" Confidence="{confidence}" Tile1="1" Tile2="2"/>"#
        )
    };
    let row = r#"NumCols="2" NumRows="1""#;
    let column = r#"NumCols="1" NumRows="2""#;
    for (xml, expected) in [
        (
            area(row, &joint("RIGHT", "1", i64::MAX).repeat(2)),
            "Ventana BIF: aggregate X Confidence overflows",
        ),
        (
            area(column, &joint("UP", "1", i64::MAX).repeat(2)),
            "Ventana BIF: aggregate Y Confidence overflows",
        ),
        (
            area(row, &joint("LEFT", "1e300", i64::MAX)),
            "Ventana BIF: Confidence-weighted X overlap is out of range",
        ),
        (
            area(column, &joint("UP", "1e300", i64::MAX)),
            "Ventana BIF: Confidence-weighted Y overlap is out of range",
        ),
        (
            area(row, &joint("RIGHT", "1", -1)),
            "Ventana BIF: Confidence must be non-negative",
        ),
    ] {
        let Err(error) = parse_level0_xml(&xml, 256, 256) else {
            panic!("overflowing Ventana overlap totals must fail: {xml}")
        };
        assert!(error.to_string().contains(expected), "{error}");
    }

    // Confidence weights each axis separately: only UP joints move rows.
    let xml = area(
        r#"NumCols="2" NumRows="2""#,
        &format!(
            "{}{}{}",
            joint("RIGHT", "10", 3),
            joint("DOWN", "30", 1),
            joint("UP", "8", 5)
        ),
    );
    let bif = parse_level0_xml(&xml, 256, 256).unwrap();
    assert_eq!(bif.tile_advance_x, 256.0 - (10.0 * 3.0 + 30.0) / 4.0);
    assert_eq!(bif.tile_advance_y, 248.0);
}

#[test]
fn parse_level0_xml_reads_unparsable_integers_as_zero() {
    let area = |attributes: &str| {
        format!(
            r#"<EncodeInfo><SlideStitchInfo><ImageInfo {attributes} Pos-X="0" Pos-Y="0"/></SlideStitchInfo><AoiOrigin><AOI0 OriginX="left" OriginY="512"/></AoiOrigin></EncodeInfo>"#
        )
    };

    let Err(error) = parse_level0_xml(
        &area(r#"AOIScanned="1" NumCols="many" NumRows="1""#),
        256,
        256,
    ) else {
        panic!("an unparsable column count must be read as zero and rejected")
    };
    assert!(error.to_string().contains("(got 0x1)"), "{error}");

    let unscanned = parse_level0_xml(
        &area(r#"AOIScanned="yes" NumCols="2" NumRows="1""#),
        256,
        256,
    )
    .unwrap();
    assert!(unscanned.areas.is_empty());

    let bif =
        parse_level0_xml(&area(r#"AOIScanned="1" NumCols="2" NumRows="1""#), 256, 256).unwrap();
    assert_eq!((bif.areas[0].start_col, bif.areas[0].start_row), (0, 2));
    assert_eq!(bif.tiles.len(), 2);
}

#[test]
fn parse_level0_xml_rejects_non_finite_or_non_positive_geometry() {
    for attribute in [r#"Pos-X="NaN""#, r#"OverlapX="inf""#] {
        let xml = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="2" NumRows="1" Pos-X="0" Pos-Y="0"><TileJointInfo Direction="RIGHT" OverlapX="0" OverlapY="0" Confidence="1" Tile1="1" Tile2="2"/></ImageInfo></SlideStitchInfo></EncodeInfo>"#
        .to_string()
        .replacen(
            if attribute.starts_with("Pos-X") {
                r#"Pos-X="0""#
            } else {
                r#"OverlapX="0""#
            },
            attribute,
            1,
        );
        let Err(error) = parse_level0_xml(&xml, 256, 256) else {
            panic!("non-finite geometry unexpectedly parsed")
        };
        assert!(error.to_string().contains("finite"));
    }

    let non_positive_advance = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="2" NumRows="1" Pos-X="0" Pos-Y="0"><TileJointInfo Direction="RIGHT" OverlapX="300" OverlapY="0" Confidence="1" Tile1="1" Tile2="2"/></ImageInfo></SlideStitchInfo></EncodeInfo>"#;
    let Err(error) = parse_level0_xml(non_positive_advance, 256, 256) else {
        panic!("non-positive tile advance unexpectedly parsed")
    };
    assert!(error.to_string().contains("greater than zero"));
}

#[test]
fn ventana_level0_dimensions_normalize_to_minimum_scanned_origin() {
    let bif = BifInfo {
        areas: vec![
            BifArea {
                x: 12_000,
                y: 9_000,
                start_col: 0,
                start_row: 0,
                tiles_across: 2,
                tiles_down: 2,
            },
            BifArea {
                x: 12_500,
                y: 9_250,
                start_col: 2,
                start_row: 1,
                tiles_across: 1,
                tiles_down: 1,
            },
        ],
        tiles: vec![],
        tile_advance_x: 250.0,
        tile_advance_y: 248.0,
    };

    let dims = ventana_level0_dimensions(&bif, 256, 256).unwrap();
    assert_eq!(dims, (756, 506));
}

#[test]
fn ventana_level0_dimensions_prefers_exact_tile_positions() {
    let bif = BifInfo {
        areas: vec![],
        tiles: vec![
            BifTile {
                x: 5.0,
                y: 7.0,
                width: 251,
                height: 249,
            },
            BifTile {
                x: 261.0,
                y: 7.0,
                width: 240,
                height: 249,
            },
        ],
        tile_advance_x: 256.0,
        tile_advance_y: 256.0,
    };

    let dims = ventana_level0_dimensions(&bif, 256, 256).unwrap();
    assert_eq!(dims, (496, 249));
}

#[test]
fn ventana_level0_dimensions_prefers_area_model_when_present() {
    let bif = BifInfo {
        areas: vec![BifArea {
            x: 0,
            y: 0,
            start_col: 0,
            start_row: 0,
            tiles_across: 3,
            tiles_down: 2,
        }],
        tiles: vec![
            BifTile {
                x: 0.0,
                y: 0.0,
                width: 256,
                height: 256,
            },
            BifTile {
                x: 300.0,
                y: 0.0,
                width: 256,
                height: 256,
            },
        ],
        tile_advance_x: 240.0,
        tile_advance_y: 248.0,
    };

    let dims = ventana_level0_dimensions(&bif, 256, 256).unwrap();
    assert_eq!(dims, (736, 504));
}

#[test]
fn ventana_public_level_dimensions_rejects_invalid_shift() {
    let error = ventana_public_level_dimensions((1024, 768), 64)
        .expect_err("level index beyond u64 shift width must fail");
    assert!(error.to_string().contains("downsample"));
}

#[test]
fn joint_delta_supports_left_and_down() {
    assert_eq!(
        joint_delta("LEFT", 256.0, 256.0, 12.0, 8.0),
        Some((-244.0, 8.0))
    );
    assert_eq!(
        joint_delta("DOWN", 256.0, 256.0, 12.0, 8.0),
        Some((12.0, -248.0))
    );
}

#[test]
fn joint_delta_rejects_non_finite_geometry() {
    assert_eq!(joint_delta("RIGHT", 256.0, 256.0, f64::NAN, 0.0), None);
    assert_eq!(joint_delta("UP", 256.0, 256.0, 0.0, f64::INFINITY), None);
}

#[test]
fn exact_tile_dimensions_use_neighbor_positions() {
    let mut positions = HashMap::new();
    positions.insert((0, 0), (5.0, 7.0));
    positions.insert((1, 0), (261.0, 7.0));
    positions.insert((0, 1), (5.0, 256.0));

    assert_eq!(
        ventana_exact_tile_dimensions(0, 0, 2, 2, &positions, 496.0, 256.0, 256.0, 256.0),
        (256, 249)
    );
    assert_eq!(
        ventana_exact_tile_dimensions(1, 0, 2, 2, &positions, 496.0, 256.0, 256.0, 256.0),
        (235, 249)
    );
}

#[test]
fn exact_tile_dimensions_use_previous_after_invalid_candidates() {
    let positions = HashMap::from([
        ((0, 1), (70.0, 200.0)),
        ((1, 0), (100.0, 160.0)),
        ((1, 1), (100.0, 200.0)),
        ((2, 1), (100.5, 200.0)),
        ((1, 2), (100.0, 200.5)),
    ]);

    // A delta or remaining edge of exactly 0.5 is invalid, so both axes
    // fall back to the previous neighbor before using the nominal size.
    assert_eq!(
        ventana_exact_tile_dimensions(1, 1, 3, 3, &positions, 100.5, 200.5, 256.0, 256.0),
        (30, 40)
    );
}

#[test]
fn exact_tile_dimensions_keep_single_tile_fallbacks() {
    let positions = HashMap::from([((0, 0), (10.0, 20.0))]);
    assert_eq!(
        ventana_exact_tile_dimensions(0, 0, 1, 1, &positions, 500.0, 500.0, 11.6, 9.4),
        (12, 9)
    );
}

// ── Tile grid building ──────────────────────────────────────────

fn test_tiles_from_bif_areas(bif: &BifInfo) -> HashMap<(i64, i64), TileEntry> {
    let mut tiles: HashMap<(i64, i64), TileEntry> = HashMap::new();
    let mut tiff_idx: usize = 0;
    for area in &bif.areas {
        let offset_x = area.x as f64 - area.start_col as f64 * bif.tile_advance_x;
        let offset_y = area.y as f64 - area.start_row as f64 * bif.tile_advance_y;
        for row in area.start_row..area.start_row + area.tiles_down {
            for col in area.start_col..area.start_col + area.tiles_across {
                tiles.insert(
                    (col, row),
                    TileEntry {
                        offset: (offset_x, offset_y),
                        dimensions: (256, 256),
                        tiff_tile_index: Some(tiff_idx),
                        extent: Default::default(),
                    },
                );
                tiff_idx += 1;
            }
        }
    }
    tiles
}

#[test]
fn tile_grid_single_area() {
    let bif = BifInfo {
        areas: vec![BifArea {
            x: 0,
            y: 0,
            start_col: 0,
            start_row: 0,
            tiles_across: 3,
            tiles_down: 2,
        }],
        tiles: vec![],
        tile_advance_x: 250.0,
        tile_advance_y: 248.0,
    };

    let tiles = test_tiles_from_bif_areas(&bif);

    assert_eq!(tiles.len(), 6);
    assert_eq!(tiles[&(0, 0)].tiff_tile_index, Some(0));
    assert_eq!(tiles[&(1, 0)].tiff_tile_index, Some(1));
    assert_eq!(tiles[&(2, 0)].tiff_tile_index, Some(2));
    assert_eq!(tiles[&(0, 1)].tiff_tile_index, Some(3));
    assert_eq!(tiles[&(1, 1)].tiff_tile_index, Some(4));
    assert_eq!(tiles[&(2, 1)].tiff_tile_index, Some(5));
}

#[test]
fn tile_grid_two_areas_sequential_indices() {
    let bif = BifInfo {
        areas: vec![
            BifArea {
                x: 0,
                y: 0,
                start_col: 0,
                start_row: 0,
                tiles_across: 2,
                tiles_down: 1,
            },
            BifArea {
                x: 500,
                y: 0,
                start_col: 2,
                start_row: 0,
                tiles_across: 2,
                tiles_down: 1,
            },
        ],
        tiles: vec![],
        tile_advance_x: 256.0,
        tile_advance_y: 256.0,
    };

    let tiles = test_tiles_from_bif_areas(&bif);

    assert_eq!(tiles.len(), 4);
    // First area: (0,0)=0, (1,0)=1
    assert_eq!(tiles[&(0, 0)].tiff_tile_index, Some(0));
    assert_eq!(tiles[&(1, 0)].tiff_tile_index, Some(1));
    // Second area: (2,0)=2, (3,0)=3
    assert_eq!(tiles[&(2, 0)].tiff_tile_index, Some(2));
    assert_eq!(tiles[&(3, 0)].tiff_tile_index, Some(3));

    // Second area has a different offset due to Pos-X=500 vs col*advance=512
    assert_eq!(tiles[&(2, 0)].offset.0, -12.0); // 500 - 2*256 = -12
}

#[test]
fn ventana_snake_coords_reverse_odd_rows() {
    assert_eq!(ventana_snake_coords(1, 4), (0, 0));
    assert_eq!(ventana_snake_coords(4, 4), (3, 0));
    assert_eq!(ventana_snake_coords(5, 4), (3, 1));
    assert_eq!(ventana_snake_coords(8, 4), (0, 1));
}

// ── compression_from_tag ────────────────────────────────────────

#[test]
fn compression_tag_mapping() {
    assert_eq!(compression_from_tag(1), Compression::None);
    assert_eq!(compression_from_tag(6), Compression::Jpeg);
    assert_eq!(compression_from_tag(7), Compression::Jpeg);
    assert_eq!(compression_from_tag(33003), Compression::Jp2kYcbcr);
    assert_eq!(compression_from_tag(33004), Compression::Jp2kRgb);
    assert_eq!(compression_from_tag(33005), Compression::Jp2kYcbcr);
    assert_eq!(compression_from_tag(9999), Compression::Other(9999));
}

// ── extract_encode_info ─────────────────────────────────────────

#[test]
fn extract_encode_info_found() {
    let input = "prefix<EncodeInfo><SlideStitchInfo/></EncodeInfo>suffix";
    let result = extract_encode_info_bytes(input.as_bytes());
    assert_eq!(
        result.as_deref(),
        Some("<EncodeInfo><SlideStitchInfo/></EncodeInfo>")
    );
}

#[test]
fn extract_encode_info_with_attributes_found() {
    let input = "prefix<?xml version=\"1.0\"?><EncodeInfo Ver='2'><SlideStitchInfo/></EncodeInfo>";
    let result = extract_encode_info_bytes(input.as_bytes());
    assert_eq!(
        result.as_deref(),
        Some("<EncodeInfo Ver='2'><SlideStitchInfo/></EncodeInfo>")
    );
}

#[test]
fn extract_encode_info_not_found() {
    let input = "no encode info here";
    assert!(extract_encode_info_bytes(input.as_bytes()).is_none());
}

#[test]
fn extract_encode_info_from_bytes_with_binary_wrapper() {
    let input = b"\xff\xd9<?xml version=\"1.0\"?>\n<EncodeInfo Ver='2'><SlideStitchInfo/></EncodeInfo>\0tail";
    let result = extract_encode_info_bytes(input);
    assert_eq!(
        result.as_deref(),
        Some("<EncodeInfo Ver='2'><SlideStitchInfo/></EncodeInfo>")
    );
}

// ── iScan property parsing ──────────────────────────────────────

#[test]
fn extract_iscan_fragment_from_bytes_with_binary_wrapper() {
    let input = b"\xff\x00<x:xmpmeta><iScan Magnification=\"40\" ScanRes=\"0.2528\"/></x:xmpmeta>";
    let result = extract_iscan_fragment_bytes(input);
    assert_eq!(
        result.as_deref(),
        Some("<iScan Magnification=\"40\" ScanRes=\"0.2528\"/>")
    );
}

#[test]
fn iscan_properties_come_from_text_or_binary_xmp_tags() {
    let level0_description = format!("level=0;{}", encode_info());
    let iscan_properties = |xmp: SyntheticTag| {
        let file = build_tiff(&[vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 768),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, &level0_description),
            xmp,
        ]]);
        let container = TiffContainer::open(file.path()).unwrap();
        assert!(VentanaInterpreter.detect(&container));
        let properties = VentanaInterpreter
            .interpret(&container)
            .unwrap()
            .dataset
            .properties;
        ["ventana.Scanner", "openslide.objective-power"]
            .map(|name| properties.get(name).map(str::to_owned))
    };
    let expected = [Some("DP200".to_owned()), Some("20".to_owned())];

    let element = r#"<iScan Magnification="20" Scanner="DP200"></iScan>"#;
    for xmp in [
        SyntheticTag::ascii(tags::XMP, &format!("<xmp>{element}</xmp>")),
        // Text after the terminating NUL does not change the element read.
        SyntheticTag::ascii(tags::XMP, &format!("{element}\0<iScan Scanner=\"other\"/>")),
        SyntheticTag::bytes(
            tags::XMP,
            [b"\xff\x00".as_slice(), element.as_bytes(), b"\0/>"].concat(),
        ),
    ] {
        assert_eq!(iscan_properties(xmp), expected);
    }
}

#[test]
fn parse_iscan_properties_basic() {
    let xmp = r#"<iScan Magnification="40" ScanRes="0.2528" SlideID="ABC123"/>"#;
    let mut props = Properties::new();
    parse_iscan_properties(xmp, &mut props);

    assert_eq!(props.get("ventana.Magnification"), Some("40"));
    assert_eq!(props.get("ventana.ScanRes"), Some("0.2528"));
    assert_eq!(props.get("ventana.SlideID"), Some("ABC123"));
    assert_eq!(props.get("openslide.objective-power"), Some("40"));
    assert_eq!(props.get("openslide.mpp-x"), Some("0.2528"));
    assert_eq!(props.get("openslide.mpp-y"), Some("0.2528"));
}

#[test]
fn parse_iscan_properties_no_iscan() {
    let xmp = "<SomeOther attr=\"val\"/>";
    let mut props = Properties::new();
    parse_iscan_properties(xmp, &mut props);
    assert!(props.is_empty());
}

#[test]
fn parse_iscan_properties_does_not_publish_invalid_physical_metadata() {
    for invalid in ["0", "-1", "NaN", "inf", "not-a-number"] {
        let xmp = format!(r#"<iScan Magnification="{invalid}" ScanRes="{invalid}"/>"#);
        let mut props = Properties::new();
        parse_iscan_properties(&xmp, &mut props);

        assert_eq!(props.get("ventana.Magnification"), Some(invalid));
        assert_eq!(props.get("ventana.ScanRes"), Some(invalid));
        assert_eq!(props.get("openslide.objective-power"), None);
        assert_eq!(props.get("openslide.mpp-x"), None);
        assert_eq!(props.get("openslide.mpp-y"), None);
    }
}
