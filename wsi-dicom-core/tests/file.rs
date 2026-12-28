use wsi_dicom_core::{
    tags, uids, Dataset, DicomFile, Element, FileMetaBuilder, OpenFileOptions, ReadLimits, Vr,
};

fn file(uid: &str) -> DicomFile {
    Dataset::from_element_iter([
        Element::new(
            tags::SOP_CLASS_UID,
            Vr::UI,
            uids::VL_WHOLE_SLIDE_MICROSCOPY_IMAGE_STORAGE,
        ),
        Element::new(tags::SOP_INSTANCE_UID, Vr::UI, "2.25.19"),
    ])
    .with_meta(FileMetaBuilder::new().transfer_syntax(uid))
    .unwrap()
}

#[test]
fn invalid_dataset_or_mismatched_uids_leave_the_destination_untouched() {
    let mut object = file(uids::EXPLICIT_VR_LITTLE_ENDIAN);
    let mut destination = Vec::new();
    object.put(Element::new(tags::ROWS, Vr::LO, "wrong VR"));
    assert!(object.write_all(&mut destination).is_err());
    assert!(destination.is_empty());
    object.remove_element(tags::ROWS);
    object.meta_mut().media_storage_sop_instance_uid = "2.25.20".into();
    assert!(object.write_all(&mut destination).is_err());
    assert!(destination.is_empty());
}

#[test]
fn inspection_keeps_implicit_items_when_length_bytes_look_like_a_vr() {
    let mut bytes = Vec::new();
    file(uids::EXPLICIT_VR_LITTLE_ENDIAN)
        .write_all(&mut bytes)
        .unwrap();
    bytes.extend_from_slice(b"\x08\x00\x11\x11UN\0\0\xff\xff\xff\xff");
    bytes.extend_from_slice(b"\xfe\xff\x00\xe0\xff\xff\xff\xff");
    bytes.extend_from_slice(b"\x10\x00\x20\x00LO\0\0");
    bytes.resize(bytes.len() + 0x4f4c, b'A');
    bytes.extend_from_slice(b"\xfe\xff\x0d\xe0\0\0\0\0\xfe\xff\xdd\xe0\0\0\0\0");
    bytes.push(0);
    assert!(OpenFileOptions::new().from_bytes(&bytes).is_err());
    let recovered = OpenFileOptions::new()
        .inspect_invalid_encoding()
        .from_bytes(&bytes)
        .unwrap();
    let items = recovered
        .element(wsi_dicom_core::Tag(8, 0x1111))
        .unwrap()
        .items()
        .unwrap();
    assert_eq!(
        items[0]
            .element(tags::PATIENT_ID)
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        0x4f4c
    );
}

#[test]
fn deflated_metadata_reads_can_stop_before_large_bulk_values() {
    let mut object = file(uids::DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN);
    object.put(Element::new(tags::PIXEL_DATA, Vr::OB, vec![0u8; 1 << 20]));
    let mut encoded = Vec::new();
    object.write_all(&mut encoded).unwrap();
    let options = OpenFileOptions::new().limits(ReadLimits {
        max_total_bytes: 4096,
        ..ReadLimits::default()
    });
    assert!(options.from_bytes(&encoded).is_err());
    let header = options
        .read_until(tags::PIXEL_DATA)
        .from_bytes(&encoded)
        .unwrap();
    assert_eq!(
        header
            .element(tags::SOP_INSTANCE_UID)
            .unwrap()
            .as_str()
            .unwrap(),
        "2.25.19"
    );
    assert!(header.get(tags::PIXEL_DATA).is_none());
}
