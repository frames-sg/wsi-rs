use super::metadata::{extract_encode_info_bytes, extract_iscan_fragment_bytes};
use super::stitching::BifArea;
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

/// Interprets a slide with one pyramid IFD per `stored` image size.
fn interpret_levels(
    encode_info: &str,
    (tile_width, tile_height): (u32, u32),
    stored: &[(u32, u32)],
) -> Result<Vec<Level>, TiffParseError> {
    let ifds = stored
        .iter()
        .enumerate()
        .map(|(level, &(width, height))| {
            let xml = if level == 0 { encode_info } else { "" };
            vec![
                SyntheticTag::long(tags::IMAGE_WIDTH, width),
                SyntheticTag::long(tags::IMAGE_LENGTH, height),
                SyntheticTag::long(tags::TILE_WIDTH, tile_width),
                SyntheticTag::long(tags::TILE_LENGTH, tile_height),
                SyntheticTag::short(tags::COMPRESSION, 7),
                SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, &format!("level={level};{xml}")),
            ]
        })
        .collect::<Vec<_>>();
    let file = build_tiff(&ifds);
    let container = TiffContainer::open(file.path()).unwrap();
    let mut layout = VentanaInterpreter.interpret(&container)?;
    Ok(layout.dataset.scenes.remove(0).series.remove(0).levels)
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
fn reduced_levels_keep_fractional_subtile_extents_and_skip_clipped_cells() {
    let encode_info = r#"<EncodeInfo><SlideStitchInfo>
        <ImageInfo AOIScanned="1" NumCols="2" NumRows="3">
            <TileJointInfo Direction="RIGHT" OverlapX="24" Confidence="1"/>
            <TileJointInfo Direction="UP" OverlapY="60" Confidence="1"/>
        </ImageInfo>
    </SlideStitchInfo></EncodeInfo>"#;
    // At 32x each stored tile yields 32x42.5 subtiles, which Cairo paints from
    // 32x43 surfaces. The third row starts at stored row 85, so a 100-row image
    // keeps it and an 85-row image omits it.
    for (stored_height, expected_cells) in [
        (100, vec![(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2)]),
        (85, vec![(0, 0), (0, 1), (1, 0), (1, 1)]),
    ] {
        let levels = interpret_levels(
            encode_info,
            (1024, 1360),
            &[
                (2048, 4080),
                (1024, 2040),
                (512, 1020),
                (256, 510),
                (128, 255),
                (64, stored_height),
            ],
        )
        .unwrap();
        let TileLayout::Irregular {
            tile_advance,
            tiles,
            ..
        } = &levels[5].tile_layout
        else {
            panic!("Ventana tilemaps are irregular");
        };
        assert_eq!(*tile_advance, (1000.0 / 32.0, 1300.0 / 32.0));
        for entry in tiles.values() {
            assert_eq!(entry.dimensions, (32, 43));
            assert_eq!(entry.extent(), (32.0, 42.5));
        }
        let mut cells: Vec<_> = tiles.keys().copied().collect();
        cells.sort_unstable();
        assert_eq!(cells, expected_cells, "stored height {stored_height}");
    }
}

#[test]
fn interpret_places_each_scanned_area_from_its_origin_and_position() {
    let levels = interpret_levels(
        r#"<EncodeInfo>
            <SlideStitchInfo>
                <ImageInfo AOIScanned="1" NumCols="2" NumRows="2" Pos-X="100" Pos-Y="200">
                    <TileJointInfo Direction="RIGHT" OverlapX="6" Confidence="1"/>
                    <TileJointInfo Direction="UP" OverlapY="8" Confidence="1"/>
                </ImageInfo>
                <ImageInfo AOIScanned="0" NumCols="1" NumRows="1" Pos-X="0" Pos-Y="5000"/>
                <ImageInfo AOIScanned="1" NumCols="1" NumRows="1" Pos-X="900" Pos-Y="300"/>
            </SlideStitchInfo>
            <AoiOrigin>
                <AOI0 OriginX="0" OriginY="0"/>
                <AOI1 OriginX="512" OriginY="0"/>
                <AOI2 OriginX="768" OriginY="256"/>
            </AoiOrigin>
        </EncodeInfo>"#,
        (256, 256),
        &[(1024, 512), (512, 256)],
    )
    .unwrap();

    assert_eq!(levels[0].dimensions, (1056, 504));
    assert_eq!(levels[1].dimensions, (528, 252));
    for (level, scale) in levels.iter().zip([1.0, 2.0]) {
        let TileLayout::Irregular {
            tile_advance,
            extra_tiles,
            tiles,
        } = &level.tile_layout
        else {
            panic!("Ventana tilemaps are irregular");
        };
        assert_eq!(*tile_advance, (250.0 / scale, 248.0 / scale));
        assert_eq!(*extra_tiles, (1, 1, 1, 0));

        // Pos-Y is measured from the bottom. The areas end at 704 and 556, so
        // the second starts 148 below the first, less one row of 248.
        let first = (100.0 / scale, 0.0);
        let second = ((900.0 - 3.0 * 250.0) / scale, (148.0 - 248.0) / scale);
        let mut offsets: Vec<_> = tiles
            .iter()
            .map(|(&cell, entry)| (cell, entry.offset))
            .collect();
        offsets.sort_unstable_by_key(|&(cell, _)| cell);
        assert_eq!(
            offsets,
            vec![
                ((0, 0), first),
                ((0, 1), first),
                ((1, 0), first),
                ((1, 1), first),
                ((3, 1), second),
            ]
        );
    }
}

#[test]
fn interpret_averages_joint_overlaps_instead_of_placing_each_tile() {
    let levels = interpret_levels(
        r#"<EncodeInfo><SlideStitchInfo>
            <ImageInfo AOIScanned="1" NumCols="3" NumRows="2" Width="900" Height="900">
                <TileJointInfo Direction="RIGHT" OverlapX="10" Confidence="1" Tile1="1" Tile2="2"/>
                <TileJointInfo Direction="RIGHT" OverlapX="22" Confidence="1" Tile1="2" Tile2="3"/>
                <TileJointInfo Direction="UP" OverlapY="8" Confidence="1" Tile1="3" Tile2="4"/>
            </ImageInfo>
        </SlideStitchInfo></EncodeInfo>"#,
        (256, 256),
        &[(768, 512)],
    )
    .unwrap();

    assert_eq!(levels[0].dimensions, (736, 504));
    let TileLayout::Irregular {
        tile_advance,
        tiles,
        ..
    } = &levels[0].tile_layout
    else {
        panic!("Ventana tilemaps are irregular");
    };
    assert_eq!(*tile_advance, (240.0, 248.0));
    assert_eq!(tiles.len(), 6);
    assert!(tiles
        .values()
        .all(|entry| entry.offset == (0.0, 0.0) && entry.dimensions == (256, 256)));
}

#[test]
fn interpret_rejects_malformed_tile_grids_and_origins() {
    let area = |cols: i64, rows: i64| {
        format!(r#"<ImageInfo AOIScanned="1" NumCols="{cols}" NumRows="{rows}"/>"#)
    };
    for (images, origins, expected) in [
        (area(0, 1), "", "must be positive (got 0x1)"),
        (area(1, 0), "", "must be positive (got 1x0)"),
        (area(1001, 1000), "", "tile grid declares 1001000 tiles"),
        (area(i64::MAX, 3), "", "tile grid size overflow"),
        // Each area is within the limit that their total exceeds.
        (
            area(1000, 1000) + &area(1, 1),
            "",
            "tile grid declares 1000001 tiles",
        ),
        (
            area(1, 1),
            r#"<AOI0 OriginX="100" OriginY="0"/>"#,
            "area origin not divisible by tile size",
        ),
        (
            area(1, 1),
            "<AOI0/><AOI1/>",
            "mismatched AOI/ImageInfo counts (2 vs 1)",
        ),
    ] {
        let encode_info = format!(
            "<EncodeInfo><SlideStitchInfo>{images}</SlideStitchInfo><AoiOrigin>{origins}</AoiOrigin></EncodeInfo>"
        );
        let error = interpret_levels(&encode_info, (256, 256), &[(256, 256)]).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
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
    assert!((bif.tile_advance_x - 246.0).abs() < 1e-6);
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
fn cve_2026_48977_negative_row_count_is_rejected() {
    let xml = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="11" NumRows="-17" Pos-X="0" Pos-Y="0"/></SlideStitchInfo></EncodeInfo>"#;

    let error = match parse_level0_xml(xml, 256, 256) {
        Err(error) => error,
        Ok(_) => panic!("CVE-2026-48977 negative tile count must be rejected"),
    };
    assert!(error.to_string().contains("tile grid dimensions"));
}

#[test]
fn parse_level0_xml_rejects_coordinate_overflow() {
    let coordinate = r#"<EncodeInfo><SlideStitchInfo><ImageInfo AOIScanned="1" NumCols="1" NumRows="1" Pos-X="0" Pos-Y="9223372036854775807"/></SlideStitchInfo></EncodeInfo>"#;
    let error = match parse_level0_xml(coordinate, 256, 256) {
        Err(error) => error,
        Ok(_) => panic!("out-of-range Ventana coordinate must fail"),
    };
    assert!(error.to_string().contains("Pos-Y"));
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

    // DOWN overlap counts toward the column advance.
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
    assert_eq!(bif.tile_count, 2);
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
        tile_count: 5,
        tile_advance_x: 250.0,
        tile_advance_y: 248.0,
    };

    let dims = ventana_level0_dimensions(&bif, 256, 256).unwrap();
    assert_eq!(dims, (756, 506));
}

#[test]
fn interpret_rejects_more_levels_than_the_downsample_can_represent() {
    let error = interpret_levels(encode_info(), (256, 256), &[(256, 256); 33]).unwrap_err();
    assert!(
        error.to_string().contains("level 32 downsample overflows"),
        "{error}"
    );
}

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
