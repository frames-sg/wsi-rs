use wsi_dicom_core::{
    read_file_meta, tags, uids, write_dataset, write_dataset_structural,
    write_dataset_with_encoding, write_file_meta, write_meta, write_primitive_element, Dataset,
    Element, Encoding, Error, FileMeta, Length, PixelSequence, Preamble, Sequence, Tag, Value, Vr,
};

#[test]
fn writes_padded_primitives_and_undefined_length_sequence_items() {
    let mut item = Dataset::new();
    item.put(Element::new(Tag(0x0008, 0x1155), Vr::UI, "1.2.3"));
    let mut dataset = Dataset::new();
    dataset.put(Element::new(
        Tag(0x0008, 0x1110),
        Vr::SQ,
        Sequence::from(vec![item]),
    ));
    dataset.put(Element::new(Tag(0x0010, 0x0010), Vr::PN, "A^B"));

    let mut bytes = Vec::new();
    write_dataset(&mut bytes, &dataset).unwrap();
    assert_eq!(
        bytes,
        [
            b"\x08\x00\x10\x11SQ\x00\x00\xFF\xFF\xFF\xFF".as_slice(),
            b"\xFE\xFF\x00\xE0\xFF\xFF\xFF\xFF",
            b"\x08\x00\x55\x11UI\x06\x001.2.3\x00",
            b"\xFE\xFF\x0D\xE0\x00\x00\x00\x00",
            b"\xFE\xFF\xDD\xE0\x00\x00\x00\x00",
            b"\x10\x00\x10\x00PN\x04\x00A^B ",
        ]
        .concat()
    );
}

#[test]
fn character_set_rules_are_inherited_without_silent_conversion() {
    let mut item = Dataset::new();
    item.put(Element::new(Tag(0x0008, 0x0080), Vr::LO, "蛍光"));
    let mut dataset = Dataset::new();
    dataset.put(Element::new(
        Tag(0x0008, 0x1110),
        Vr::SQ,
        Sequence::from(vec![item]),
    ));
    assert!(matches!(
        write_dataset(&mut Vec::new(), &dataset),
        Err(Error::InvalidData(_))
    ));

    dataset.put(Element::new(
        tags::SPECIFIC_CHARACTER_SET,
        Vr::CS,
        "ISO_IR 192",
    ));
    write_dataset(&mut Vec::new(), &dataset).unwrap();

    dataset.put(Element::new(
        tags::PHOTOMETRIC_INTERPRETATION,
        Vr::CS,
        "蛍光",
    ));
    assert!(matches!(
        write_dataset(&mut Vec::new(), &dataset),
        Err(Error::InvalidData(_))
    ));
    dataset.remove_element(tags::PHOTOMETRIC_INTERPRETATION);

    dataset.put(Element::new(
        tags::SPECIFIC_CHARACTER_SET,
        Vr::CS,
        "ISO_IR 100",
    ));
    assert!(write_dataset(&mut Vec::new(), &dataset).is_err());
}

#[test]
fn encodes_big_endian_implicit_and_pixel_sequence_forms() {
    let dataset = Dataset::from_element_iter([Element::new(tags::ROWS, Vr::US, 0x1234_u16)]);
    let mut big = Vec::new();
    write_dataset_with_encoding(&mut big, &dataset, Encoding::ExplicitBig).unwrap();
    assert_eq!(big, b"\x00\x28\x00\x10US\x00\x02\x12\x34");

    let mut implicit = Vec::new();
    write_dataset_with_encoding(&mut implicit, &dataset, Encoding::ImplicitLittle).unwrap();
    assert_eq!(implicit, b"\x28\x00\x10\x00\x02\x00\x00\x004\x12");

    let pixels = Dataset::from_element_iter([Element::new(
        tags::PIXEL_DATA,
        Vr::OB,
        PixelSequence::new([0], vec![vec![1, 2, 3]]),
    )]);
    let mut encapsulated = Vec::new();
    write_dataset_with_encoding(&mut encapsulated, &pixels, Encoding::ImplicitLittle).unwrap();
    assert_eq!(
        encapsulated,
        [
            b"\xE0\x7F\x10\x00\xFF\xFF\xFF\xFF".as_slice(),
            b"\xFE\xFF\x00\xE0\x04\x00\x00\x00\x00\x00\x00\x00",
            b"\xFE\xFF\x00\xE0\x04\x00\x00\x00\x01\x02\x03\x00",
            b"\xFE\xFF\xDD\xE0\x00\x00\x00\x00",
        ]
        .concat()
    );
}

#[test]
fn defined_sequence_length_is_recomputed_from_undefined_items() {
    let item = Dataset::from_element_iter([Element::new(Tag(0x0008, 0x1155), Vr::UI, "1.2.3")]);
    let sequence = Sequence::new(vec![item], Length(1));
    let dataset = Dataset::from_element_iter([Element::new_with_len(
        Tag(0x0008, 0x1110),
        Vr::SQ,
        Length(1),
        Value::from(sequence),
    )]);
    let mut bytes = Vec::new();
    write_dataset(&mut bytes, &dataset).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 30);
    assert_eq!(
        &bytes[bytes.len() - 8..],
        b"\xFE\xFF\x0D\xE0\x00\x00\x00\x00"
    );
}

#[test]
fn integer_and_decimal_strings_accept_typed_numbers() {
    let dataset = Dataset::from_element_iter([
        Element::new(tags::NUMBER_OF_FRAMES, Vr::IS, 42_u32),
        Element::new(tags::PIXEL_SPACING, Vr::DS, [0.5_f64, 0.25]),
    ]);
    let mut bytes = Vec::new();
    write_dataset(&mut bytes, &dataset).unwrap();
    assert!(bytes
        .windows(b"IS\x02\x0042".len())
        .any(|window| window == b"IS\x02\x0042"));
    assert!(bytes
        .windows(b"DS\x08\x000.5\\0.25".len())
        .any(|window| window == b"DS\x08\x000.5\\0.25"));
}

#[test]
fn structural_writer_preserves_invalid_vr_and_declared_length() {
    let malformed = Dataset::from_element_iter([
        Element::new(tags::MEDIA_STORAGE_SOP_CLASS_UID, Vr::UI, "not.a.uid"),
        Element::new(tags::SPECIFIC_CHARACTER_SET, Vr::CS, "BROKEN"),
        Element::new_with_len(tags::ROWS, Vr::LO, Length(6), Value::from("bad")),
    ]);
    assert!(write_dataset(&mut Vec::new(), &malformed).is_err());
    let mut bytes = Vec::new();
    write_dataset_structural(&mut bytes, &malformed, Encoding::ExplicitLittle).unwrap();
    assert!(bytes.ends_with(b"\x28\x00\x10\x00LO\x06\x00bad "));
}

#[test]
fn text_padding_is_specific_to_the_value_representation() {
    let mut output = Vec::new();
    write_primitive_element(&mut output, Tag(0x0008, 0x0080), Vr::LO, b"AB ").unwrap();
    assert_eq!(&output[8..], b"AB  ");
    for (tag, vr, bytes) in [
        (Tag(0x0008, 0x0080), Vr::LO, b"A\0".as_slice()),
        (tags::SOP_INSTANCE_UID, Vr::UI, b"1.2 "),
        (tags::SOP_INSTANCE_UID, Vr::UI, b"1.22\0\0"),
    ] {
        let mut invalid = Vec::new();
        assert!(write_primitive_element(&mut invalid, tag, vr, bytes).is_err());
        assert!(invalid.is_empty());
    }
}

#[test]
fn primitive_validation_finishes_before_writing_a_header() {
    let mut output = Vec::new();
    assert!(matches!(
        write_primitive_element(
            &mut output,
            Tag(0x0008, 0x0080),
            Vr::LO,
            &vec![b'A'; u16::MAX as usize + 1],
        ),
        Err(Error::InvalidData(_))
    ));
    assert!(output.is_empty());

    assert!(matches!(
        write_primitive_element(&mut output, Tag(0x0008, 0x1110), Vr::SQ, &[]),
        Err(Error::InvalidData(_))
    ));
    assert!(output.is_empty());
}

#[test]
fn file_meta_accepts_frame_compression_and_rejects_a_layout_mismatch() {
    let mut bytes = Vec::new();
    write_file_meta(
        &mut bytes,
        uids::VL_WHOLE_SLIDE_MICROSCOPY_IMAGE_STORAGE,
        "2.25.1",
        uids::JPEG2000_LOSSLESS,
        "2.25.2",
    )
    .unwrap();
    assert_eq!(&bytes[128..132], b"DICM");

    assert!(matches!(
        write_file_meta(
            &mut Vec::new(),
            uids::VL_WHOLE_SLIDE_MICROSCOPY_IMAGE_STORAGE,
            "2.25.1",
            uids::IMPLICIT_VR_LITTLE_ENDIAN,
            "2.25.2",
        ),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn full_file_meta_round_trips_optional_identification() {
    let expected = FileMeta {
        information_version: [0, 1],
        media_storage_sop_class_uid: uids::VL_WHOLE_SLIDE_MICROSCOPY_IMAGE_STORAGE.into(),
        media_storage_sop_instance_uid: "2.25.1".into(),
        transfer_syntax_uid: uids::DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN.into(),
        implementation_class_uid: "2.25.2".into(),
        implementation_version_name: Some("FRAMES_1".into()),
        source_application_entity_title: Some("FRAMES".into()),
    };
    let mut bytes = Vec::new();
    write_meta(&mut bytes, &expected).unwrap();
    let actual = read_file_meta(&mut std::io::Cursor::new(bytes), Preamble::Required).unwrap();
    assert_eq!(actual, expected);

    let mut invalid = expected;
    invalid.implementation_version_name = Some("SEVENTEEN_BYTE_VER".into());
    let mut output = Vec::new();
    assert!(write_meta(&mut output, &invalid).is_err());
    assert!(output.is_empty());
}
