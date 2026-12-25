use super::*;

#[test]
fn parse_classic_le_header() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_WIDTH,
        tiff_type: 4, // LONG
        count: 1,
        inline_data: Some(vec![0, 4, 0, 0]),
        out_of_line_data: None,
    }];
    let data = make_classic_tiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    assert_eq!(container.endian(), Endian::Little);
    assert!(!container.is_bigtiff());
    assert!(!container.is_ndpi());
}

#[test]
fn parse_classic_be_header() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_WIDTH,
        tiff_type: 4,
        count: 1,
        inline_data: Some(vec![0, 0, 4, 0]),
        out_of_line_data: None,
    }];
    let data = make_classic_tiff_single(Endian::Big, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    assert_eq!(container.endian(), Endian::Big);
    assert!(!container.is_bigtiff());
}

#[test]
fn parse_bigtiff_le_header() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_WIDTH,
        tiff_type: 16, // LONG8
        count: 1,
        inline_data: Some(vec![0, 4, 0, 0, 0, 0, 0, 0]),
        out_of_line_data: None,
    }];
    let data = make_bigtiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    assert_eq!(container.endian(), Endian::Little);
    assert!(container.is_bigtiff());
}

#[test]
fn parse_bigtiff_be_header() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_WIDTH,
        tiff_type: 16,
        count: 1,
        inline_data: Some(vec![0, 0, 0, 0, 0, 0, 4, 0]),
        out_of_line_data: None,
    }];
    let data = make_bigtiff_single(Endian::Big, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    assert_eq!(container.endian(), Endian::Big);
    assert!(container.is_bigtiff());
}

#[test]
fn reject_invalid_magic() {
    let mut data = vec![b'I', b'I'];
    data.extend_from_slice(&99u16.to_le_bytes());
    data.extend_from_slice(&8u32.to_le_bytes());
    let tmp = write_tiff_tempfile(&data);
    let result = TiffContainer::open(tmp.path());
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, TiffParseError::Structure(_)),
        "got: {:?}",
        err
    );
}

#[test]
fn reject_bad_bigtiff_offset_size() {
    let mut data = Vec::new();
    data.extend_from_slice(b"II");
    data.extend_from_slice(&43u16.to_le_bytes()); // BigTIFF magic
    data.extend_from_slice(&4u16.to_le_bytes()); // wrong offset size (should be 8)
    data.extend_from_slice(&0u16.to_le_bytes()); // reserved
    data.extend_from_slice(&16u64.to_le_bytes()); // first IFD offset
    let tmp = write_tiff_tempfile(&data);
    let result = TiffContainer::open(tmp.path());
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), TiffParseError::Structure(_)));
}

#[test]
fn pread_bounds_check_rejects_out_of_bounds() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_WIDTH,
        tiff_type: 4,
        count: 1,
        inline_data: Some(vec![0, 1, 0, 0]),
        out_of_line_data: None,
    }];
    let data = make_classic_tiff_single(Endian::Little, &entries);
    let file_len = data.len() as u64;
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    let result = container.pread(file_len - 2, 10);
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), TiffParseError::Bounds { .. }));
}

#[test]
fn pread_offset_overflow_rejected() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_WIDTH,
        tiff_type: 4,
        count: 1,
        inline_data: Some(vec![0, 1, 0, 0]),
        out_of_line_data: None,
    }];
    let data = make_classic_tiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    let result = container.pread(u64::MAX, 10);
    assert!(result.is_err());
    assert!(matches!(result.unwrap_err(), TiffParseError::Bounds { .. }));
}

#[test]
fn pread_of_a_truncated_file_reports_eof_with_its_path() {
    let data = make_classic_tiff_single(Endian::Little, &[]);
    let file_len = data.len() as u64;
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    tmp.as_file().set_len(8).unwrap();

    let Err(TiffParseError::Io { kind, path, .. }) = container.pread(0, file_len) else {
        panic!("expected an I/O error");
    };
    assert_eq!(kind, std::io::ErrorKind::UnexpectedEof);
    assert_eq!(path.unwrap().as_path(), tmp.path());
}

#[test]
fn pread_keeps_reading_the_opened_file_after_its_path_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slide.tif");
    let data = make_classic_tiff_single(Endian::Little, &[]);
    std::fs::write(&path, &data).unwrap();
    let container = TiffContainer::open(&path).unwrap();

    std::fs::rename(&path, dir.path().join("moved.tif")).unwrap();
    std::fs::write(&path, vec![0u8; data.len()]).unwrap();

    assert_eq!(container.pread(0, data.len() as u64).unwrap(), data);
}

#[test]
fn concurrent_preads_return_their_own_ranges() {
    const BLOCK: usize = 64;
    let mut data = make_classic_tiff_single(Endian::Little, &[]);
    let blocks_start = data.len() as u64;
    for value in 0..8u8 {
        data.extend_from_slice(&[value; BLOCK]);
    }
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();

    std::thread::scope(|scope| {
        for value in 0..8u8 {
            let container = &container;
            scope.spawn(move || {
                let offset = blocks_start + u64::from(value) * BLOCK as u64;
                for _ in 0..200 {
                    let bytes = container.pread(offset, BLOCK as u64).unwrap();
                    assert_eq!(bytes, [value; BLOCK]);
                }
            });
        }
    });
}
