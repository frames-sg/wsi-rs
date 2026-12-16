use super::super::common::compression_from_tag;
use super::*;
use crate::formats::tiff_family::test_support::{build_bigtiff, build_tiff, SyntheticTag};

fn philips_description() -> &'static str {
    r#"<DataObject ObjectType="DPUfsImport">
        <Attribute Name="DICOM_PIXEL_SPACING">"0.000226891" "0.000226907"</Attribute>
        <Attribute Name="DICOM_ACQUISITION_DATETIME">20200101120000</Attribute>
        <Attribute Name="PIM_DP_SCANNER_OPERATOR_ID">user@example.com</Attribute>
        <Attribute Name="EmptyAttr"></Attribute>
        <Attribute Name="PIIM_PIXEL_DATA_REPRESENTATION_SEQUENCE">
            <DataObject ObjectType="PixelDataRepresentation">
                <Attribute Name="DICOM_PIXEL_SPACING">0.000227273 0.000227273</Attribute>
            </DataObject>
            <DataObject ObjectType="PixelDataRepresentation">
                <Attribute Name="DICOM_PIXEL_SPACING">0.000454545 0.000454545</Attribute>
            </DataObject>
        </Attribute>
    </DataObject>"#
}

#[test]
fn interpret_builds_corrected_pyramid_properties_and_associated_images() {
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, philips_description()),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 510),
            SyntheticTag::long(tags::IMAGE_LENGTH, 254),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 33004),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 120),
            SyntheticTag::long(tags::IMAGE_LENGTH, 80),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::long(tags::STRIP_OFFSETS, 0),
            SyntheticTag::long(tags::STRIP_BYTE_COUNTS, 0),
            SyntheticTag::bytes(tags::JPEG_TABLES, vec![0xFF, 0xD8, 0xFF, 0xD9]),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "Philips label image"),
        ],
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = PhilipsInterpreter;

    assert!(interpreter.detect(&container));
    assert_eq!(interpreter.vendor_name(), "philips");
    let layout = interpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels.len(), 2);
    assert_eq!(levels[0].dimensions, (1024, 512));
    assert_eq!(levels[1].dimensions, (512, 256));
    assert_eq!(levels[1].downsample, 2.0);
    assert!(layout.dataset.associated_images.contains_key("label"));
    assert!(layout.associated_sources.contains_key("label"));
    let TileSource::Stripped { jpeg_tables, .. } = &layout.associated_sources["label"] else {
        panic!(
            "Philips label must use stripped storage, got {:?}",
            layout.associated_sources["label"]
        );
    };
    assert_eq!(
        jpeg_tables.as_deref(),
        Some([0xFF, 0xD8, 0xFF, 0xD9].as_slice())
    );
    assert_eq!(
        layout.dataset.properties.get("openslide.mpp-x"),
        Some("0.226907")
    );
    assert_eq!(
        layout.dataset.properties.get("openslide.mpp-y"),
        Some("0.226891")
    );
    assert_eq!(
        layout
            .dataset
            .properties
            .get("philips.DICOM_ACQUISITION_DATETIME"),
        Some("20200101120000")
    );
    assert_eq!(layout.tile_sources.len(), 2);
}

#[test]
fn interpret_sorts_levels_whose_area_overflows_u64() {
    // BigTIFF LONG8 sizes: the 2^32 x 2^32 level's area does not fit in u64.
    let level = |side: u64| {
        vec![
            SyntheticTag::long8(tags::IMAGE_WIDTH, side),
            SyntheticTag::long8(tags::IMAGE_LENGTH, side),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 7),
        ]
    };
    let mut small = level(1 << 31);
    small.push(SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"));
    small.push(SyntheticTag::ascii(
        tags::IMAGE_DESCRIPTION,
        philips_description(),
    ));
    let file = build_bigtiff(&[small, level(1 << 32)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let layout = PhilipsInterpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels[0].dimensions, (1 << 32, 1 << 32));
    assert_eq!(levels[1].dimensions, (1 << 31, 1 << 31));
}

#[test]
fn interpret_rejects_zero_tiles_and_missing_pyramid() {
    let zero_tile = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 64),
        SyntheticTag::long(tags::IMAGE_LENGTH, 64),
        SyntheticTag::long(tags::TILE_WIDTH, 0),
        SyntheticTag::long(tags::TILE_LENGTH, 32),
        SyntheticTag::ascii(tags::SOFTWARE, "Philips"),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, philips_description()),
    ]]);
    let container = TiffContainer::open(zero_tile.path()).unwrap();
    assert!(PhilipsInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("tile dimensions must be > 0"));

    let stripped = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 64),
        SyntheticTag::long(tags::IMAGE_LENGTH, 64),
        SyntheticTag::ascii(tags::SOFTWARE, "Philips"),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, philips_description()),
    ]]);
    let container = TiffContainer::open(stripped.path()).unwrap();
    assert!(PhilipsInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("No tiled pyramid levels"));
}

#[test]
fn detect_and_associated_classification_cover_negative_cases() {
    let empty = build_tiff(&[vec![]]);
    assert!(!PhilipsInterpreter.detect(&TiffContainer::open(empty.path()).unwrap()));

    let file = build_tiff(&[
        vec![
            SyntheticTag::ascii(tags::SOFTWARE, "Other"),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, philips_description()),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 8),
            SyntheticTag::long(tags::IMAGE_LENGTH, 8),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "MACRO overview"),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 8),
            SyntheticTag::long(tags::IMAGE_LENGTH, 8),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "unclassified"),
        ],
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    assert!(!PhilipsInterpreter.detect(&container));
    assert_eq!(
        classify_associated(&container, container.top_ifds()[1]),
        Some("macro")
    );
    assert_eq!(
        classify_associated(&container, container.top_ifds()[2]),
        None
    );
}

#[test]
fn compression_from_tag_values() {
    assert_eq!(compression_from_tag(1), Compression::None);
    assert_eq!(compression_from_tag(6), Compression::Jpeg);
    assert_eq!(compression_from_tag(7), Compression::Jpeg);
    assert_eq!(compression_from_tag(33003), Compression::Jp2kYcbcr);
    assert_eq!(compression_from_tag(33004), Compression::Jp2kRgb);
    assert_eq!(compression_from_tag(33005), Compression::Jp2kYcbcr);
    assert_eq!(compression_from_tag(99), Compression::Other(99));
    assert_eq!(compression_from_tag(50000), Compression::Zstd);
}

#[test]
fn parse_spacing_accepts_valid_and_rejects_invalid_values() {
    assert_eq!(parse_spacing("0.000243 0.000243"), Some(0.000243));
    assert_eq!(parse_spacing("  0.5 0.5  "), Some(0.5));
    assert_eq!(parse_spacing("0.001"), Some(0.001));
    assert_eq!(parse_spacing("\"0.000243\" \"0.000250\""), Some(0.000243));
    for invalid in ["", "   ", "abc", "0.0 0.0", "-1.0 -1.0"] {
        assert_eq!(parse_spacing(invalid), None);
    }
}

#[test]
fn parse_spacing_pair_preserves_distinct_axes() {
    assert_eq!(
        parse_spacing_pair("\"0.000226891\" \"0.000226907\""),
        Some((0.000226891, 0.000226907))
    );
    assert_eq!(parse_spacing_pair("0.001"), Some((0.001, 0.001)));
}

#[test]
fn interpret_preserves_high_precision_entity_quoted_spacing_in_xy_order() {
    let description = r#"<DataObject ObjectType="DPUfsImport">
        <Attribute Name="DICOM_PIXEL_SPACING">&quot;0.000226891234&quot; &quot;0.000226907654&quot;</Attribute>
    </DataObject>"#;
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 512),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::short(tags::COMPRESSION, 7),
        SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, description),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let layout = PhilipsInterpreter.interpret(&container).unwrap();

    assert_eq!(
        layout.dataset.properties.mpp(),
        Some((0.000226907654 * 1000.0, 0.000226891234 * 1000.0))
    );
}

#[test]
fn collect_pixel_spacings_recurses_and_handles_empty_xml() {
    let root = xml::parse_xml(philips_description()).unwrap();
    let mut spacings = Vec::new();
    collect_pixel_spacings(&root, &mut spacings);
    assert_eq!(spacings, vec![0.000226891, 0.000227273, 0.000454545]);

    let root = xml::parse_xml(
        r#"<DataObject ObjectType="DPUfsImport"><Attribute Name="Other">value</Attribute></DataObject>"#,
    )
    .unwrap();
    spacings.clear();
    collect_pixel_spacings(&root, &mut spacings);
    assert!(spacings.is_empty());
}

#[test]
fn extraction_and_property_helpers_preserve_metadata() {
    let root = xml::parse_xml(philips_description()).unwrap();
    assert_eq!(
        extract_representation_spacings(&root),
        Some(vec![0.000227273, 0.000454545])
    );
    assert_eq!(
        find_first_pixel_spacing(&root),
        Some("\"0.000226891\" \"0.000226907\"")
    );
    let mut props = Properties::new();
    collect_xml_properties(&root, &mut props);
    assert_eq!(
        props.get("philips.DICOM_ACQUISITION_DATETIME"),
        Some("20200101120000")
    );
    assert_eq!(
        props.get("philips.PIM_DP_SCANNER_OPERATOR_ID"),
        Some("user@example.com")
    );
    assert_eq!(props.get("philips.EmptyAttr"), None);
    assert_eq!(
        resolve_mpp_pair(Some("\"0.000226891\" \"0.000226907\""), Some(0.123)),
        Some((0.226907, 0.226891))
    );
    assert_eq!(resolve_mpp_pair(None, Some(0.000243)), Some((0.243, 0.243)));
}

#[test]
fn public_level_dimensions_follow_exact_power_of_two_chain() {
    assert_eq!(
        philips_public_level_dimensions((45056, 35840), 0),
        (45056, 35840)
    );
    assert_eq!(
        philips_public_level_dimensions((45056, 35840), 2),
        (11264, 8960)
    );
    assert_eq!(
        philips_public_level_dimensions((131072, 100352), 8),
        (512, 392)
    );
    assert_eq!(100352_u64.div_ceil(512), 196);
}

#[test]
fn tile_grid_covers_padded_ifd_dimensions_and_tile_size_defaults_to_256() {
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::bytes(tags::JPEG_TABLES, vec![0xFF, 0xD8, 0xFF, 0xD9, 0x00]),
            SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, philips_description()),
        ],
        // Padded beyond the 512x256 the public pyramid reports; TileLength
        // is absent.
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 600),
            SyntheticTag::long(tags::IMAGE_LENGTH, 300),
            SyntheticTag::long(tags::TILE_WIDTH, 128),
        ],
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let layout = PhilipsInterpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels[1].dimensions, (512, 256));
    assert_eq!(levels[1].downsample, 2.0);
    assert!(matches!(
        levels[1].tile_layout,
        TileLayout::Regular {
            tile_width: 128,
            tile_height: 256,
            tiles_across: 5,
            tiles_down: 2,
        }
    ));
    let source = |level| match &layout.tile_sources[&TileSourceKey::plane0(level)] {
        TileSource::TiledIfd {
            jpeg_tables,
            compression,
            ..
        } => (jpeg_tables.clone(), *compression),
        other => panic!("expected TiledIfd, got: {other:?}"),
    };
    assert_eq!(
        source(0),
        (Some(vec![0xFF, 0xD8, 0xFF, 0xD9, 0x00]), Compression::Jpeg)
    );
    assert_eq!(source(1), (None, Compression::None));
}

#[test]
fn associated_images_keep_jpeg_tables_only_for_jpeg_and_tolerate_missing_strips() {
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, philips_description()),
        ],
        // LZW label with stray JPEG tables and no strip tables.
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 120),
            SyntheticTag::long(tags::IMAGE_LENGTH, 80),
            SyntheticTag::short(tags::COMPRESSION, 5),
            SyntheticTag::bytes(tags::JPEG_TABLES, vec![0xFF, 0xD8, 0xFF, 0xD9, 0x00]),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "Label"),
        ],
        // A macro without a height is not listed.
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 120),
            SyntheticTag::long(tags::IMAGE_LENGTH, 0),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "Macro"),
        ],
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let layout = PhilipsInterpreter.interpret(&container).unwrap();

    assert_eq!(layout.dataset.associated_images.len(), 1);
    let label = &layout.dataset.associated_images["label"];
    assert_eq!((label.dimensions, label.channels), ((120, 80), 3));
    match &layout.associated_sources["label"] {
        TileSource::Stripped {
            ifd_id,
            jpeg_tables,
            compression,
            strip_offsets,
            strip_byte_counts,
        } => {
            assert_eq!(*ifd_id, container.top_ifds()[1]);
            assert_eq!(*jpeg_tables, None);
            assert_eq!(*compression, Compression::Lzw);
            assert!(strip_offsets.is_empty());
            assert!(strip_byte_counts.is_empty());
        }
        other => panic!("expected Stripped, got: {other:?}"),
    }
}

#[test]
fn barcode_is_decoded_from_base64_without_trailing_nuls() {
    let barcode = |encoded: &str| {
        let description = format!(
            r#"<DataObject ObjectType="DPUfsImport"><Attribute Name="PIM_DP_UFS_BARCODE">{encoded}</Attribute></DataObject>"#
        );
        let file = build_tiff(&[vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"),
            SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, &description),
        ]]);
        let container = TiffContainer::open(file.path()).unwrap();
        let layout = PhilipsInterpreter.interpret(&container).unwrap();
        assert_eq!(
            layout.dataset.properties.get("philips.PIM_DP_UFS_BARCODE"),
            Some(encoded)
        );
        layout
            .dataset
            .properties
            .get("openslide.barcode")
            .map(str::to_owned)
    };

    // "SLIDE123" followed by one NUL.
    assert_eq!(barcode("U0xJREUxMjMA").as_deref(), Some("SLIDE123"));
    // Only NULs, bytes that are not UTF-8, and text that is not base64.
    for encoded in ["AAAA", "/w==", "not base64!"] {
        assert_eq!(barcode(encoded), None, "{encoded}");
    }
}

#[test]
fn mpp_falls_back_to_the_base_level_spacing_when_the_first_spacing_is_unreadable() {
    let mpp = |attributes: &str| {
        let description =
            format!(r#"<DataObject ObjectType="DPUfsImport">{attributes}</DataObject>"#);
        let file = build_tiff(&[
            vec![
                SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
                SyntheticTag::long(tags::IMAGE_LENGTH, 512),
                SyntheticTag::long(tags::TILE_WIDTH, 256),
                SyntheticTag::long(tags::TILE_LENGTH, 256),
                SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"),
                SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, &description),
            ],
            vec![
                SyntheticTag::long(tags::IMAGE_WIDTH, 512),
                SyntheticTag::long(tags::IMAGE_LENGTH, 256),
                SyntheticTag::long(tags::TILE_WIDTH, 256),
                SyntheticTag::long(tags::TILE_LENGTH, 256),
            ],
        ]);
        let container = TiffContainer::open(file.path()).unwrap();
        let properties = PhilipsInterpreter
            .interpret(&container)
            .unwrap()
            .dataset
            .properties;
        ["openslide.mpp-x", "openslide.mpp-y"].map(|name| properties.get(name).map(str::to_owned))
    };
    let spacing =
        |text: &str| format!(r#"<Attribute Name="DICOM_PIXEL_SPACING">{text}</Attribute>"#);
    let representation = |text: &str| {
        format!(
            r#"<DataObject ObjectType="PixelDataRepresentation">{}</DataObject>"#,
            spacing(text)
        )
    };
    let both = |value: f64| [Some(value.to_string()), Some(value.to_string())];

    // The first PixelDataRepresentation is the base level, whatever its size.
    let sequence = format!(
        r#"{}<Attribute Name="PIIM_PIXEL_DATA_REPRESENTATION_SEQUENCE">{}{}</Attribute>"#,
        spacing("unknown"),
        representation("0.0005 0.0005"),
        representation("0.00025 0.00025"),
    );
    assert_eq!(mpp(&sequence), both(0.0005 * 1000.0));

    // Without the sequence the smallest readable spacing is the base level's.
    let loose = format!(
        "{}{}{}",
        spacing("unknown"),
        spacing("0.0005 0.0005"),
        spacing("0.00025 0.0003")
    );
    assert_eq!(mpp(&loose), both(0.00025 * 1000.0));

    assert_eq!(mpp(&spacing("unknown")), [None, None]);
    assert_eq!(mpp(""), [None, None]);
}

#[test]
fn interpret_rejects_more_levels_than_power_of_two_downsamples() {
    let level = || {
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 512),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
        ]
    };
    let pyramid = |levels: usize| {
        let mut ifds = (0..levels).map(|_| level()).collect::<Vec<_>>();
        ifds[0].push(SyntheticTag::ascii(tags::SOFTWARE, "Philips DPUfsImport"));
        ifds[0].push(SyntheticTag::ascii(
            tags::IMAGE_DESCRIPTION,
            philips_description(),
        ));
        let file = build_tiff(&ifds);
        let container = TiffContainer::open(file.path()).unwrap();
        PhilipsInterpreter.interpret(&container)
    };

    let deepest = pyramid(64).unwrap();
    let levels = &deepest.dataset.scenes[0].series[0].levels;
    assert_eq!(levels[63].dimensions, (1, 1));
    assert_eq!(levels[63].downsample, (1u64 << 63) as f64);

    let error = pyramid(65).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Philips: level 64 downsample overflows"),
        "{error}"
    );
}
