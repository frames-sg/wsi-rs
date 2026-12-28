use std::io::{BufReader, Cursor};

use wsi_dicom_core::{Encoding, Event, FileOffset, Reader, Tag, Vr};

const UNDEFINED: [u8; 4] = u32::MAX.to_le_bytes();

#[test]
fn reads_nested_explicit_values_and_pixel_fragments() {
    let mut bytes = Vec::new();
    long_element(&mut bytes, Tag(0x0008, 0x1111), Vr::SQ, UNDEFINED);
    item(&mut bytes, u32::MAX);
    short_element(&mut bytes, Tag(0x0010, 0x0010), Vr::PN, b"A^B ");
    delimiter(&mut bytes, Tag(0xFFFE, 0xE00D));
    delimiter(&mut bytes, Tag(0xFFFE, 0xE0DD));
    long_element(&mut bytes, Tag(0x7FE0, 0x0010), Vr::OB, UNDEFINED);
    item(&mut bytes, 0);
    item(&mut bytes, 2);
    bytes.extend_from_slice(&[7, 9]);
    delimiter(&mut bytes, Tag(0xFFFE, 0xE0DD));
    let total_bytes = bytes.len() as u64;

    let mut reader = Reader::new(
        BufReader::new(Cursor::new(bytes)),
        Encoding::ExplicitLittle,
        8,
    )
    .unwrap();
    assert_eq!(reader.encoding(), Encoding::ExplicitLittle);
    assert_eq!(reader.remaining(), total_bytes);
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::SequenceStart {
            tag: Tag(0x0008, 0x1111),
            vr: Vr::SQ,
            len: u32::MAX,
        })
    );
    assert!(!reader.at_root());
    assert_eq!(reader.remaining(), total_bytes - 12);
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::ItemStart { len: u32::MAX })
    );
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::Element {
            tag: Tag(0x0010, 0x0010),
            vr: Vr::PN,
            len: 4,
            value_offset: FileOffset(28),
        })
    );
    let mut name = [0; 4];
    reader.read_value(&mut name).unwrap();
    assert_eq!(&name, b"A^B ");
    assert_eq!(reader.advance().unwrap(), Some(Event::ItemEnd));
    assert_eq!(reader.advance().unwrap(), Some(Event::SequenceEnd));
    assert!(reader.at_root());
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::PixelSequenceStart {
            vr: Vr::OB,
            value_offset: FileOffset(60)
        })
    );
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::Fragment {
            len: 0,
            value_offset: FileOffset(68),
        })
    );
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::Fragment {
            len: 2,
            value_offset: FileOffset(76),
        })
    );
    let mut fragment = [0; 2];
    reader.read_value(&mut fragment).unwrap();
    assert_eq!(fragment, [7, 9]);
    assert_eq!(reader.advance().unwrap(), Some(Event::SequenceEnd));
    assert_eq!(reader.advance().unwrap(), None);
}

#[test]
fn rejects_values_crossing_a_defined_item_boundary() {
    let mut bytes = Vec::new();
    long_element(&mut bytes, Tag(0x0008, 0x1111), Vr::SQ, 16u32.to_le_bytes());
    item(&mut bytes, 8);
    bytes.extend_from_slice(&Tag(0x0010, 0x0010).to_le_bytes());
    bytes.extend_from_slice(b"PN");
    bytes.extend_from_slice(&4u16.to_le_bytes());

    let mut reader = Reader::new(
        BufReader::new(Cursor::new(bytes)),
        Encoding::ExplicitLittle,
        8,
    )
    .unwrap();
    assert!(matches!(
        reader.advance().unwrap(),
        Some(Event::SequenceStart { .. })
    ));
    assert_eq!(reader.advance().unwrap(), Some(Event::ItemStart { len: 8 }));
    let error = reader.advance().unwrap_err();
    assert!(error.to_string().contains("enclosing DICOM container"));
}

#[test]
fn reports_a_declared_primitive_before_its_truncated_value() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&Tag(0x0010, 0x0010).to_le_bytes());
    bytes.extend_from_slice(b"PN");
    bytes.extend_from_slice(&1024u16.to_le_bytes());

    let mut reader = Reader::new(
        BufReader::new(Cursor::new(bytes)),
        Encoding::ExplicitLittle,
        8,
    )
    .unwrap();
    assert!(matches!(
        reader.advance().unwrap(),
        Some(Event::Element { len: 1024, .. })
    ));
    assert!(reader
        .read_value(&mut [0; 1024])
        .unwrap_err()
        .to_string()
        .contains("truncated DICOM value"));
    assert!(reader
        .advance()
        .unwrap_err()
        .to_string()
        .contains("cannot continue"));
}

#[test]
fn reads_explicit_big_endian_headers() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&0x0010u16.to_be_bytes());
    bytes.extend_from_slice(&0x0020u16.to_be_bytes());
    bytes.extend_from_slice(b"LO");
    bytes.extend_from_slice(&4u16.to_be_bytes());
    bytes.extend_from_slice(b"ID  ");

    let mut reader =
        Reader::new(BufReader::new(Cursor::new(bytes)), Encoding::ExplicitBig, 8).unwrap();
    assert!(matches!(
        reader.advance().unwrap(),
        Some(Event::Element {
            tag: Tag(0x0010, 0x0020),
            vr: Vr::LO,
            len: 4,
            ..
        })
    ));
    let mut value = [0; 4];
    reader.read_value(&mut value).unwrap();
    assert_eq!(&value, b"ID  ");
    assert_eq!(reader.advance().unwrap(), None);
}

#[test]
fn implicit_vr_uses_the_dictionary_and_preserves_unknown_values() {
    let mut bytes = Vec::new();
    implicit_header(&mut bytes, Tag(0x0008, 0x1111), u32::MAX);
    item(&mut bytes, u32::MAX);
    // WHY: Pixel Padding Value can be signed or unsigned depending on Pixel Representation.
    implicit_header(&mut bytes, Tag(0x0028, 0x0120), 2);
    bytes.extend_from_slice(&(-1i16).to_le_bytes());
    implicit_header(&mut bytes, Tag(0x7777, 0x0010), 2);
    bytes.extend_from_slice(&[3, 5]);
    delimiter(&mut bytes, Tag(0xFFFE, 0xE00D));
    delimiter(&mut bytes, Tag(0xFFFE, 0xE0DD));

    let mut reader = Reader::new(
        BufReader::new(Cursor::new(bytes)),
        Encoding::ImplicitLittle,
        8,
    )
    .unwrap();
    assert!(matches!(
        reader.advance().unwrap(),
        Some(Event::SequenceStart {
            tag: Tag(0x0008, 0x1111),
            vr: Vr::SQ,
            len: u32::MAX,
        })
    ));
    assert_eq!(
        reader.advance().unwrap(),
        Some(Event::ItemStart { len: u32::MAX })
    );
    assert!(matches!(
        reader.advance().unwrap(),
        Some(Event::Element {
            tag: Tag(0x0028, 0x0120),
            vr: Vr::UN,
            ..
        })
    ));
    let mut raw = [0; 2];
    reader.read_value(&mut raw).unwrap();
    assert_eq!(raw, [0xff, 0xff]);
    assert!(matches!(
        reader.advance().unwrap(),
        Some(Event::Element {
            tag: Tag(0x7777, 0x0010),
            vr: Vr::UN,
            len: 2,
            ..
        })
    ));
    assert_eq!(reader.advance().unwrap(), Some(Event::ItemEnd));
    assert_eq!(reader.advance().unwrap(), Some(Event::SequenceEnd));
    assert_eq!(reader.advance().unwrap(), None);
}

#[test]
fn a_structural_error_makes_the_reader_terminal() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&Tag(0x0010, 0x0010).to_le_bytes());
    bytes.extend_from_slice(b"??");
    bytes.extend_from_slice(&0u16.to_le_bytes());
    short_element(&mut bytes, Tag(0x0010, 0x0020), Vr::LO, b"ID  ");

    let mut reader = Reader::new(
        BufReader::new(Cursor::new(bytes)),
        Encoding::ExplicitLittle,
        8,
    )
    .unwrap();
    assert!(reader
        .advance()
        .unwrap_err()
        .to_string()
        .contains("invalid VR"));
    assert!(reader
        .advance()
        .unwrap_err()
        .to_string()
        .contains("cannot continue"));
    assert!(reader
        .read_value(&mut [])
        .unwrap_err()
        .to_string()
        .contains("cannot continue"));
}

fn short_element(output: &mut Vec<u8>, tag: Tag, vr: Vr, value: &[u8]) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&vr.to_bytes());
    output.extend_from_slice(&(value.len() as u16).to_le_bytes());
    output.extend_from_slice(value);
}

fn long_element(output: &mut Vec<u8>, tag: Tag, vr: Vr, length: [u8; 4]) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&vr.to_bytes());
    output.extend_from_slice(&[0, 0]);
    output.extend_from_slice(&length);
}

fn item(output: &mut Vec<u8>, length: u32) {
    output.extend_from_slice(&Tag(0xFFFE, 0xE000).to_le_bytes());
    output.extend_from_slice(&length.to_le_bytes());
}

fn implicit_header(output: &mut Vec<u8>, tag: Tag, length: u32) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&length.to_le_bytes());
}

fn delimiter(output: &mut Vec<u8>, tag: Tag) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&0u32.to_le_bytes());
}
