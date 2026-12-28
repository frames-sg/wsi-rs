use super::fixtures::*;
use super::*;
use wsi_dicom_core::{tags as core_tags, Dataset as DicomDataset, Tag as DicomTag, Vr as DicomVr};

fn test_metadata_object() -> DicomDataset {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata-helpers.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));
    parse_metadata_object_full(&path)
        .expect("parse generated metadata")
        .obj
}

fn edit_test_dicom(path: &Path, edit: impl FnOnce(&mut DicomDataset)) {
    let mut object = wsi_dicom_core::open_file(path).expect("open generated DICOM");
    edit(&mut object);
    object.write_to_file(path).expect("rewrite generated DICOM");
}

fn optical_path_with_objective_power(power: &'static str) -> DataElement {
    let mut optical_path = DicomDataset::new();
    optical_path.put(DataElement::new(tags::OBJECTIVE_LENS_POWER, VR::DS, power));
    DataElement::new(
        tags::OPTICAL_PATH_SEQUENCE,
        VR::SQ,
        DataSetSequence::from(vec![optical_path]),
    )
}

fn single_frame_position(column: u32, row: u32) -> DataElement {
    let mut position = DicomDataset::new();
    position.put(DataElement::new(
        tags::COLUMN_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX,
        VR::SL,
        PrimitiveValue::from(i32::try_from(column).unwrap()),
    ));
    position.put(DataElement::new(
        tags::ROW_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX,
        VR::SL,
        PrimitiveValue::from(i32::try_from(row).unwrap()),
    ));
    let mut frame = DicomDataset::new();
    frame.put(DataElement::new(
        tags::PLANE_POSITION_SLIDE_SEQUENCE,
        VR::SQ,
        DataSetSequence::from(vec![position]),
    ));
    DataElement::new(
        tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE,
        VR::SQ,
        DataSetSequence::from(vec![frame]),
    )
}

/// Lets one value fill the whole aggregate, which `retained_metadata_bytes` relies on.
fn limits_with_aggregate_metadata(bytes: u64) -> SlideLimits {
    SlideLimits::default()
        .with_aggregate_metadata_bytes(bytes)
        .unwrap()
        .with_metadata_value_bytes(bytes)
        .unwrap()
}

/// Overfills `budget` so the error reveals how much it already held.
fn retained_metadata_bytes(budget: &OpenBudget) -> u64 {
    let limit = budget.limits().aggregate_metadata_bytes();
    match budget.retain_metadata(limit) {
        Err(WsiError::ResourceLimit {
            resource: "aggregate metadata",
            requested,
            ..
        }) => requested - limit,
        other => panic!("expected the aggregate metadata limit, got {other:?}"),
    }
}

fn single_pass_metadata_bytes(path: &Path) -> u64 {
    let budget = OpenBudget::new(limits_with_aggregate_metadata(
        SlideLimits::default().aggregate_metadata_bytes(),
    ));
    let mut file = File::open(path).unwrap();
    preflight_dicom_metadata_with_budget(&mut file, path, &budget).expect("metadata preflight");
    retained_metadata_bytes(&budget)
}

fn parse_with_limits(path: &Path, limits: SlideLimits) -> Result<DicomSlide, WsiError> {
    DicomSlide::parse_with_config(
        path,
        BackendOpenConfig::new(CacheConfig::deterministic(), limits),
    )
}

#[test]
fn metadata_budget_counts_empty_optical_path_items() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty-paths.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));
    edit_test_dicom(&path, |object| {
        object.put(DataElement::new(
            tags::OPTICAL_PATH_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(vec![DicomDataset::new(); 512]),
        ));
    });
    let budget = OpenBudget::new(limits_with_aggregate_metadata(4096));
    assert!(matches!(
        parse_metadata_object_with_budget(&path, &budget),
        Err(WsiError::ResourceLimit {
            resource: "aggregate metadata",
            ..
        })
    ));
}

#[test]
fn latin1_text_is_inherited_by_items_and_budgeted_as_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("latin1.dcm");
    let mut options = TestDicomOptions::native(test_rgb_pixel_data());
    options.barcode_value = Some("CafX");
    options
        .optical_path_icc_profiles
        .push(TestOpticalPathIccProfile {
            optical_path_identifier: Some("LinsX"),
            bytes: vec![1, 2],
        });
    write_test_dicom(&path, options);
    edit_test_dicom(&path, |object| {
        object.put(DataElement::new(
            tags::SPECIFIC_CHARACTER_SET,
            VR::CS,
            "ISO_IR 100",
        ));
    });
    let encoded = single_pass_metadata_bytes(&path);
    let mut bytes = std::fs::read(&path).unwrap();
    for marker in [b"CafX".as_slice(), b"LinsX"] {
        let offset = bytes
            .windows(marker.len())
            .position(|w| w == marker)
            .unwrap();
        bytes[offset + marker.len() - 1] = 0xe9;
    }
    std::fs::write(&path, bytes).unwrap();
    let budget = OpenBudget::new(limits_with_aggregate_metadata(encoded + 2));
    let meta = parse_metadata_object_with_budget(&path, &budget).unwrap();
    assert_eq!(meta.barcode_value.as_deref(), Some("Café"));
    let item = &meta.obj[&core_tags::OPTICAL_PATH_SEQUENCE].items().unwrap()[0];
    assert_eq!(
        item[&core_tags::OPTICAL_PATH_IDENTIFIER].as_str().unwrap(),
        "Linsé"
    );
    let budget = OpenBudget::new(limits_with_aggregate_metadata(encoded + 1));
    assert!(matches!(
        parse_metadata_object_with_budget(&path, &budget),
        Err(WsiError::ResourceLimit {
            resource: "aggregate metadata",
            ..
        })
    ));
}

#[test]
fn sparse_open_charges_metadata_for_one_pass() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sparse-budget.dcm");
    let mut options = TestDicomOptions::native(test_rgb_pixel_data());
    options.total_pixel_matrix_columns = 4;
    options.pixel_spacing = None;
    options.shared_pixel_spacing = Some("0.0005\\0.00025");
    write_test_dicom(&path, options);
    edit_test_dicom(&path, |object| {
        object.put(DataElement::new(
            tags::DIMENSION_ORGANIZATION_TYPE,
            VR::CS,
            "TILED_SPARSE",
        ));
        object.put(single_frame_position(3, 1));
    });
    let single_pass = single_pass_metadata_bytes(&path);

    let budget = OpenBudget::new(limits_with_aggregate_metadata(single_pass * 2));
    let meta = parse_metadata_object_with_budget(&path, &budget).expect("sparse metadata");
    assert!(meta
        .obj
        .get(core_tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE)
        .is_some());
    assert_eq!(retained_metadata_bytes(&budget), single_pass);

    let slide = parse_with_limits(&path, limits_with_aggregate_metadata(single_pass))
        .expect("sparse metadata fits the aggregate limit once");
    let image = &slide.levels[0].parts[0];
    assert_eq!(image.frame_index(0, 0), None);
    assert_eq!(image.frame_index(1, 0), Some(0));
    assert_eq!(
        slide.dataset.properties.get("openslide.mpp-x"),
        Some("0.25")
    );

    assert!(matches!(
        parse_with_limits(&path, limits_with_aggregate_metadata(single_pass - 1)),
        Err(WsiError::ResourceLimit {
            resource: "aggregate metadata",
            ..
        })
    ));
}

#[test]
fn level0_properties_honor_raised_limits_without_a_second_charge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("raised-limits.dcm");
    let mut options = TestDicomOptions::native(test_rgb_pixel_data());
    options.pixel_spacing = None;
    options.shared_pixel_spacing = Some("0.0005\\0.00025");
    write_test_dicom(&path, options);
    let default_value_limit = SlideLimits::default().metadata_value_bytes();
    let oversized_len = usize::try_from(default_value_limit).unwrap() + 2;
    edit_test_dicom(&path, |object| {
        object.put(optical_path_with_objective_power("40"));
        object.put(DataElement::new(
            wsi_dicom_core::Tag(0x7777, 0x0010),
            VR::OB,
            PrimitiveValue::from(vec![0u8; oversized_len]),
        ));
    });

    assert!(matches!(
        parse_with_limits(&path, SlideLimits::default()),
        Err(WsiError::ResourceLimit {
            resource: "individual metadata value",
            ..
        })
    ));

    let single_pass = single_pass_metadata_bytes(&path);
    let slide = parse_with_limits(&path, limits_with_aggregate_metadata(single_pass))
        .expect("raised limits admit the metadata once");
    let properties = &slide.dataset.properties;
    assert_eq!(properties.get("openslide.mpp-x"), Some("0.25"));
    assert_eq!(properties.get("openslide.mpp-y"), Some("0.5"));
    assert_eq!(properties.get("openslide.objective-power"), Some("40"));
}

#[test]
fn metadata_reread_rejects_a_changed_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed-source.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));
    let mut meta = parse_metadata_object_full(&path).expect("parse generated metadata");
    edit_test_dicom(&path, |object| {
        object.put(DataElement::new(tags::BARCODE_VALUE, VR::LT, "CHANGED"));
    });

    for error in [
        reread_pixel_spacing(&path, &meta.source_identity, SlideLimits::default()).unwrap_err(),
        meta.read_functional_groups().unwrap_err(),
    ] {
        assert!(
            error.to_string().contains("DICOM source changed"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn nested_icon_pixel_data_does_not_replace_the_slide_pixel_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("icon-image.dcm");
    let expected = test_rgb_pixel_data();
    write_test_dicom(&path, TestDicomOptions::native(expected.clone()));
    edit_test_dicom(&path, |object| {
        let mut icon = DicomDataset::new();
        icon.put(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            PrimitiveValue::from(vec![7u8; expected.len()]),
        ));
        object.put(DataElement::new(
            tags::ICON_IMAGE_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(vec![icon]),
        ));
    });

    let slide = Slide::open(&path).expect("open DICOM slide with an icon image");
    let tile = slide
        .read_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0))
        .expect("read the slide's top-level Pixel Data");
    assert_eq!(tile.data.as_u8(), Some(expected.as_slice()));
}

#[test]
fn metadata_parse_rejects_oversized_declared_value_before_allocation() {
    const METADATA_ELEMENT_LIMIT: u64 = 16 * 1024 * 1024;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oversized-metadata.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));

    let mut bytes = std::fs::read(&path).unwrap();
    let pixel_header = [0xE0, 0x7F, 0x10, 0x00, b'O', b'B', 0, 0];
    let pixel_offset = bytes
        .windows(pixel_header.len())
        .position(|candidate| candidate == pixel_header)
        .expect("test DICOM should contain explicit-VR Pixel Data");
    let mut hostile_header = vec![0x77, 0x77, 0x10, 0x00, b'O', b'B', 0, 0];
    hostile_header.extend_from_slice(
        &u32::try_from(METADATA_ELEMENT_LIMIT + 2)
            .unwrap()
            .to_le_bytes(),
    );
    bytes.splice(pixel_offset..pixel_offset, hostile_header);
    std::fs::write(&path, bytes).unwrap();

    let error = match parse_metadata_object_full(&path) {
        Ok(_) => panic!("oversized metadata value must be rejected before allocation"),
        Err(error) => error,
    };

    assert!(matches!(
        error,
        WsiError::ResourceLimit {
            resource: "individual metadata value",
            requested,
            limit,
        } if requested == METADATA_ELEMENT_LIMIT + 2
            && limit == METADATA_ELEMENT_LIMIT
    ));
}

#[test]
fn metadata_preflight_rejects_short_file_meta_encoding_for_long_vr() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid-file-meta-vr.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));
    let original = std::fs::read(&path).unwrap();
    let sop_class_header = [0x02, 0x00, 0x02, 0x00, b'U', b'I'];
    let header_offset = original
        .windows(sop_class_header.len())
        .position(|candidate| candidate == sop_class_header)
        .expect("test DICOM should contain Media Storage SOP Class UID");

    for vr in [b"SV", b"UV"] {
        // Accepting nonzero reserved bytes as a short length would let the object
        // parser read the UID's first four bytes as a multi-gigabyte length.
        let mut bytes = original.clone();
        bytes[header_offset + 4..header_offset + 6].copy_from_slice(vr);
        std::fs::write(&path, bytes).unwrap();
        let mut file = File::open(&path).unwrap();
        let error = preflight_dicom_metadata(&mut file, &path)
            .expect_err("long file-meta VR must be rejected before object parsing");
        assert!(
            error.to_string().contains("invalid reserved bytes"),
            "unexpected error for {vr:?}: {error}"
        );
    }
}

#[test]
fn metadata_preflight_rejects_odd_value_length_before_parser_desynchronization() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("odd-metadata-length.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));

    let mut bytes = std::fs::read(&path).unwrap();
    let bits_stored_header = [0x28, 0x00, 0x01, 0x01, b'U', b'S', 0x02, 0x00];
    let header_offset = bytes
        .windows(bits_stored_header.len())
        .position(|candidate| candidate == bits_stored_header)
        .expect("test DICOM should contain explicit-VR Bits Stored");
    bytes[header_offset + 6] = 3;
    std::fs::write(&path, bytes).unwrap();

    let mut file = File::open(&path).unwrap();
    let error = preflight_dicom_metadata(&mut file, &path)
        .expect_err("odd DICOM value lengths must be rejected before object parsing");

    assert!(
        error.to_string().contains("must be even"),
        "unexpected error: {error}"
    );
}

#[test]
fn metadata_preflight_rejects_misaligned_fixed_width_value_before_object_parse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("misaligned-fixed-width-value.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));

    let mut bytes = std::fs::read(&path).unwrap();
    let samples_per_pixel_header = [0x28, 0x00, 0x02, 0x00, b'U', b'S', 0x02, 0x00];
    let header_offset = bytes
        .windows(samples_per_pixel_header.len())
        .position(|candidate| candidate == samples_per_pixel_header)
        .expect("test DICOM should contain explicit-VR Samples Per Pixel");
    bytes[header_offset + 4..header_offset + 6].copy_from_slice(b"SL");
    std::fs::write(&path, bytes).unwrap();

    let mut file = File::open(&path).unwrap();
    let error = preflight_dicom_metadata(&mut file, &path)
        .expect_err("misaligned fixed-width values must be rejected before object parsing");

    assert!(
        error.to_string().contains("fixed-width VR SL"),
        "unexpected error: {error}"
    );
}

#[test]
fn metadata_parse_rejects_zero_geometry_and_frame_count() {
    type ZeroDimensionCase = (&'static str, fn(&mut TestDicomOptions), &'static str);
    let cases: [ZeroDimensionCase; 5] = [
        (
            "zero-rows.dcm",
            |options: &mut TestDicomOptions| options.rows = 0,
            "Rows",
        ),
        (
            "zero-columns.dcm",
            |options: &mut TestDicomOptions| options.columns = 0,
            "Columns",
        ),
        (
            "zero-total-rows.dcm",
            |options: &mut TestDicomOptions| options.total_pixel_matrix_rows = 0,
            "TotalPixelMatrixRows",
        ),
        (
            "zero-total-columns.dcm",
            |options: &mut TestDicomOptions| options.total_pixel_matrix_columns = 0,
            "TotalPixelMatrixColumns",
        ),
        (
            "zero-frames.dcm",
            |options: &mut TestDicomOptions| options.number_of_frames = 0,
            "NumberOfFrames",
        ),
    ];
    for (file_name, mutate, expected_field) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(file_name);
        let mut options = TestDicomOptions::native(test_rgb_pixel_data());
        mutate(&mut options);
        write_test_dicom(&path, options);

        let error = match parse_metadata_object_full(&path) {
            Ok(_) => panic!("zero DICOM image dimensions must be rejected"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains(expected_field),
            "unexpected error for {expected_field}: {error}"
        );
    }
}

#[test]
fn top_level_pixel_spacing_is_mpp_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spacing.dcm");
    let mut options = TestDicomOptions::native(vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    options.pixel_spacing = Some("0.0005\\0.00025");
    write_test_dicom(&path, options);

    let slide = Slide::open(&path).expect("open DICOM slide");
    assert_eq!(
        slide.dataset().properties.get("openslide.mpp-x"),
        Some("0.25")
    );
    assert_eq!(
        slide.dataset().properties.get("openslide.mpp-y"),
        Some("0.5")
    );
}

#[test]
fn shared_functional_group_pixel_spacing_is_mpp_for_start_instance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared-spacing.dcm");
    let mut options = TestDicomOptions::native(vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    options.pixel_spacing = Some("0.001\\0.001");
    options.shared_pixel_spacing = Some("0.0005\\0.00025");
    write_test_dicom(&path, options);

    let slide = Slide::open(&path).expect("open DICOM slide");
    assert_eq!(
        slide.dataset().properties.get("openslide.mpp-x"),
        Some("0.25")
    );
    assert_eq!(
        slide.dataset().properties.get("openslide.mpp-y"),
        Some("0.5")
    );
}

#[test]
fn required_metadata_helpers_preserve_field_context() {
    let mut obj = test_metadata_object();
    let missing_tag = DicomTag(0x7777, 0x0010);
    let invalid_integer_tag = DicomTag(0x7777, 0x0011);
    let invalid_string_tag = DicomTag(0x7777, 0x0012);
    obj.put(DataElement::new(
        invalid_integer_tag,
        DicomVr::LO,
        "not-an-integer",
    ));
    obj.put(DataElement::new(
        invalid_string_tag,
        DicomVr::SQ,
        DataSetSequence::from(vec![DicomDataset::new()]),
    ));

    let missing_string = required_string(&obj, missing_tag, "MissingString").unwrap_err();
    assert!(missing_string.to_string().contains("missing MissingString"));
    let missing_integer = required_u32(&obj, missing_tag, "MissingInteger").unwrap_err();
    assert!(missing_integer
        .to_string()
        .contains("missing MissingInteger"));
    let invalid_integer = required_u32(&obj, invalid_integer_tag, "InvalidInteger").unwrap_err();
    assert!(invalid_integer
        .to_string()
        .contains("invalid InvalidInteger"));
    let invalid_string = required_string(&obj, invalid_string_tag, "InvalidString").unwrap_err();
    assert!(invalid_string.to_string().contains("invalid InvalidString"));

    let mut item = DicomDataset::new();
    item.put(DataElement::new(
        invalid_integer_tag,
        DicomVr::LO,
        "not-an-integer",
    ));
    obj.put(DataElement::new(
        core_tags::OPTICAL_PATH_SEQUENCE,
        DicomVr::SQ,
        DataSetSequence::from(vec![item]),
    ));
    let missing_nested = required_u32_at(
        &obj,
        &[core_tags::OPTICAL_PATH_SEQUENCE, missing_tag],
        "MissingNestedInteger",
    )
    .unwrap_err();
    assert!(missing_nested
        .to_string()
        .contains("missing MissingNestedInteger"));
    let invalid_nested = required_u32_at(
        &obj,
        &[core_tags::OPTICAL_PATH_SEQUENCE, invalid_integer_tag],
        "InvalidNestedInteger",
    )
    .unwrap_err();
    assert!(invalid_nested
        .to_string()
        .contains("invalid InvalidNestedInteger"));
}

#[test]
fn optional_metadata_helpers_reject_invalid_numeric_values() {
    let mut obj = test_metadata_object();
    let integer_tag = DicomTag(0x7777, 0x0020);
    let float_tag = DicomTag(0x7777, 0x0021);
    let pair_tag = DicomTag(0x7777, 0x0022);
    let string_tag = DicomTag(0x7777, 0x0023);
    obj.put(DataElement::new(integer_tag, DicomVr::LO, "not-an-integer"));
    obj.put(DataElement::new(float_tag, DicomVr::LO, "not-a-float"));
    obj.put(DataElement::new(pair_tag, DicomVr::DS, "not-a-float\\2"));
    obj.put(DataElement::new(
        string_tag,
        DicomVr::LO,
        "optional-value\0",
    ));

    assert!(optional_u32(&obj, integer_tag)
        .unwrap_err()
        .to_string()
        .contains("invalid DICOM integer"));
    assert!(optional_f64_at(&obj, &[float_tag])
        .unwrap_err()
        .to_string()
        .contains("invalid DICOM float"));
    assert!(optional_pair_f64_at(&obj, &[pair_tag])
        .unwrap_err()
        .to_string()
        .contains("invalid DICOM float pair"));
    assert_eq!(
        optional_string(&obj, string_tag).expect("valid optional string"),
        Some("optional-value".into())
    );

    obj.put(DataElement::new(pair_tag, DicomVr::DS, "1\\not-a-float"));
    assert!(optional_pair_f64_at(&obj, &[pair_tag])
        .unwrap_err()
        .to_string()
        .contains("invalid DICOM float pair"));

    obj.put(DataElement::new(float_tag, DicomVr::DS, "NaN"));
    assert!(optional_f64_at(&obj, &[float_tag])
        .unwrap_err()
        .to_string()
        .contains("finite"));

    for value in ["0", "-1"] {
        obj.put(DataElement::new(float_tag, DicomVr::DS, value));
        assert!(optional_f64_at(&obj, &[float_tag])
            .unwrap_err()
            .to_string()
            .contains("positive"));
    }

    for pair in ["NaN\\2", "1e308\\2"] {
        obj.put(DataElement::new(pair_tag, DicomVr::DS, pair));
        assert!(optional_pair_f64_at(&obj, &[pair_tag])
            .unwrap_err()
            .to_string()
            .contains("finite"));
    }
    for pair in ["0\\2", "-1\\2", "1\\0", "1\\-2"] {
        obj.put(DataElement::new(pair_tag, DicomVr::DS, pair));
        assert!(optional_pair_f64_at(&obj, &[pair_tag])
            .unwrap_err()
            .to_string()
            .contains("positive"));
    }

    obj.put(DataElement::new(
        pair_tag,
        DicomVr::SQ,
        DataSetSequence::from(vec![DicomDataset::new()]),
    ));
    assert!(optional_pair_f64_at(&obj, &[pair_tag])
        .unwrap_err()
        .to_string()
        .contains("invalid DICOM string pair"));
}

#[test]
fn sparse_tile_map_validates_sequence_shape_and_one_based_positions() {
    let mut obj = test_metadata_object();
    let missing = parse_sparse_tile_map(&obj, 2, 2).unwrap_err();
    assert!(missing
        .to_string()
        .contains("missing PerFrameFunctionalGroupsSequence"));

    obj.put(DataElement::new(
        core_tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE,
        DicomVr::LO,
        "not-a-sequence",
    ));
    let wrong_kind = parse_sparse_tile_map(&obj, 2, 2).unwrap_err();
    assert!(wrong_kind.to_string().contains("is not a sequence"));

    let mut position = DicomDataset::new();
    position.put(DataElement::new(
        core_tags::COLUMN_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX,
        DicomVr::UL,
        3u32,
    ));
    position.put(DataElement::new(
        core_tags::ROW_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX,
        DicomVr::UL,
        1u32,
    ));
    let mut frame = DicomDataset::new();
    frame.put(DataElement::new(
        core_tags::PLANE_POSITION_SLIDE_SEQUENCE,
        DicomVr::SQ,
        DataSetSequence::from(vec![position]),
    ));
    obj.put(DataElement::new(
        core_tags::PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE,
        DicomVr::SQ,
        DataSetSequence::from(vec![frame]),
    ));

    let map = parse_sparse_tile_map(&obj, 2, 2).expect("valid sparse frame position");
    assert_eq!(map.get(&(1, 0)), Some(&0));
}

#[test]
fn optical_path_profiles_require_sequence_and_byte_values() {
    let mut obj = test_metadata_object();
    obj.put(DataElement::new(
        core_tags::OPTICAL_PATH_SEQUENCE,
        DicomVr::LO,
        "not-a-sequence",
    ));
    let wrong_sequence = optical_path_icc_profiles(&obj, "1.2.3").unwrap_err();
    assert!(wrong_sequence
        .to_string()
        .contains("OpticalPathSequence is not a sequence"));

    let mut optical_path = DicomDataset::new();
    optical_path.put(DataElement::new(
        core_tags::ICC_PROFILE,
        DicomVr::SQ,
        DataSetSequence::from(vec![DicomDataset::new()]),
    ));
    obj.put(DataElement::new(
        core_tags::OPTICAL_PATH_SEQUENCE,
        DicomVr::SQ,
        DataSetSequence::from(vec![optical_path]),
    ));
    let wrong_profile = optical_path_icc_profiles(&obj, "1.2.3").unwrap_err();
    assert!(wrong_profile
        .to_string()
        .contains("invalid DICOM OpticalPathSequence ICCProfile"));

    let mut optical_path = DicomDataset::new();
    optical_path.put(DataElement::new(
        core_tags::ICC_PROFILE,
        DicomVr::OB,
        PrimitiveValue::from(vec![1u8, 2, 3, 4]),
    ));
    optical_path.put(DataElement::new(
        core_tags::OPTICAL_PATH_IDENTIFIER,
        DicomVr::SQ,
        DataSetSequence::from(vec![DicomDataset::new()]),
    ));
    obj.put(DataElement::new(
        core_tags::OPTICAL_PATH_SEQUENCE,
        DicomVr::SQ,
        DataSetSequence::from(vec![optical_path]),
    ));
    let wrong_identifier = optical_path_icc_profiles(&obj, "1.2.3").unwrap_err();
    assert!(
        wrong_identifier
            .to_string()
            .contains("invalid DICOM OpticalPathIdentifier"),
        "{wrong_identifier}"
    );
}

#[test]
fn metadata_parse_rejects_values_outside_u16_fields() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("valid.dcm");
    write_test_dicom(&source, TestDicomOptions::native(test_rgb_pixel_data()));

    for (tag, name) in [
        (tags::SAMPLES_PER_PIXEL, "SamplesPerPixel"),
        (tags::PLANAR_CONFIGURATION, "PlanarConfiguration"),
    ] {
        let mut object = wsi_dicom_core::open_file(&source).expect("open generated DICOM");
        object.put(DataElement::new(
            tag,
            VR::UL,
            PrimitiveValue::from(u32::from(u16::MAX) + 1),
        ));
        let path = dir.path().join(format!("out-of-range-{name}.dcm"));
        object
            .write_to_file_structural(&path)
            .expect("write hostile DICOM");

        let error = match parse_metadata_object_full(&path) {
            Ok(_) => panic!("out-of-range {name} should fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("out of range"), "{error}");
        assert!(error.to_string().contains(name), "{error}");
    }
}

#[test]
fn metadata_identity_helpers_cover_equality_and_missing_path_fallback() {
    let path = Path::new("missing/metadata/fallback.dcm");
    assert_eq!(canonicalize_or_fallback(path), path);
    ensure_same_sop(path, "1.2.3", "1.2.3").expect("matching SOP instances");
    let mismatch = ensure_same_sop(path, "1.2.4", "1.2.3").unwrap_err();
    assert!(mismatch.to_string().contains("1.2.4 vs. 1.2.3"));
}

#[test]
fn public_progressive_fixture_metadata_parses() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/public_dicom/progressive-sof2.dcm");
    let metadata = parse_metadata_object_full(&path).expect("parse real progressive metadata");
    assert_eq!(
        metadata.transfer_syntax_uid,
        JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX
    );
}
