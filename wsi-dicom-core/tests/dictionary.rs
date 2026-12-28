use wsi_dicom_core::{dictionary_vrs, keyword, tag_by_keyword, tags, uids, Encoding, Tag, Vr};

#[test]
fn resolves_exact_and_repeating_attribute_keywords() {
    assert_eq!(tag_by_keyword("PixelData"), Some(tags::PIXEL_DATA));
    assert_eq!(keyword(tags::PIXEL_DATA), Some("PixelData"));
    assert_eq!(keyword(Tag(0x6002, 0x3000)), Some("OverlayData"));
    assert_eq!(tag_by_keyword("OverlayData"), Some(Tag(0x6000, 0x3000)));
    assert_eq!(keyword(Tag(0x6003, 0x3000)), None);
}

#[test]
fn only_file_data_sets_with_physical_offsets_are_seekable() {
    assert_eq!(
        Encoding::from_transfer_syntax(uids::JPEG2000),
        Some(Encoding::ExplicitLittle)
    );
    for uid in [
        uids::DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN,
        "1.2.840.10008.1.2.7.1",
        "1.2.840.10008.1.2.4.999",
    ] {
        assert_eq!(Encoding::from_transfer_syntax(uid), None, "{uid}");
    }
}

#[test]
fn implicit_vr_distinguishes_public_overlays_from_private_data() {
    assert_eq!(dictionary_vrs(Tag(0x0028, 0x0010)), &[Vr::US]);
    assert_eq!(dictionary_vrs(Tag(0x6002, 0x3000)), &[Vr::OB, Vr::OW]);
    assert!(dictionary_vrs(Tag(0x6003, 0x3000)).is_empty());
    assert!(dictionary_vrs(Tag(0x6002, 0xFFFF)).is_empty());
}
