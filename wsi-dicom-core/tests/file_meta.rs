use std::io::Cursor;

use wsi_dicom_core::{read_transfer_syntax, Error, Preamble};

const PREFIX: &[u8] = b"DICM\x02\0\0\0UL\x04\0";
const SYNTAX: &[u8] = b"\x02\0\x10\0UI\x14\x001.2.840.10008.1.2.1\0";

fn file_meta(group: &[u8]) -> Vec<u8> {
    let mut bytes = PREFIX.to_vec();
    bytes.extend_from_slice(&(group.len() as u32).to_le_bytes());
    bytes.extend_from_slice(group);
    bytes
}

#[test]
fn required_preamble_keeps_the_first_dataset_byte_unread() {
    let meta = file_meta(SYNTAX);
    let mut file = Cursor::new([&[0; 128][..], &meta, b"dataset"].concat());
    assert_eq!(
        read_transfer_syntax(&mut file, Preamble::Required).unwrap(),
        "1.2.840.10008.1.2.1"
    );
    assert_eq!(file.position(), (128 + meta.len()) as u64);
    assert!(matches!(
        read_transfer_syntax(&mut Cursor::new(meta), Preamble::Required),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn conflicting_transfer_syntaxes_cannot_override_each_other() {
    let mut group = SYNTAX.to_vec();
    group.extend_from_slice(b"\x02\0\x10\0UI\x12\x001.2.840.10008.1.2\0");
    let mut file = Cursor::new(file_meta(&group));
    assert!(matches!(
        read_transfer_syntax(&mut file, Preamble::Auto),
        Err(Error::InvalidData(_))
    ));
}
