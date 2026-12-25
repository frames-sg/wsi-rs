use super::*;
use std::io::Write;
use tempfile::NamedTempFile;

#[test]
fn dataset_id_uses_first_128_quickhash_bits() {
    let path = Path::new("slide.svs");
    let id = dataset_id_from_quickhash(
        path,
        "00112233445566778899aabbccddeefffedcba9876543210",
        "quickhash",
    )
    .expect("valid quickhash prefix");

    assert_eq!(id, DatasetId::new(0x00112233445566778899aabbccddeeff));
}

#[test]
fn dataset_id_preserves_path_and_hash_label_in_errors() {
    let path = Path::new("fixtures/broken.zvi");

    assert!(matches!(
        dataset_id_from_quickhash(path, "abcd", "ZVI quickhash"),
        Err(WsiError::InvalidSlide { path: error_path, message })
            if error_path == path && message == "ZVI quickhash too short"
    ));
    assert!(matches!(
        dataset_id_from_quickhash(
            path,
            "gggggggggggggggggggggggggggggggg",
            "ZVI quickhash",
        ),
        Err(WsiError::InvalidSlide { path: error_path, message })
            if error_path == path && message == "ZVI quickhash is not valid hex"
    ));
}

#[test]
fn hash_string_includes_null_terminator() {
    let mut h1 = Quickhash1::new();
    h1.hash_string("abc");
    let r1 = h1.finish().unwrap();

    let mut h2 = Quickhash1::new();
    h2.update(b"abc\0");
    let r2 = h2.finish().unwrap();

    assert_eq!(r1, r2);
}

#[test]
fn disabled_hash_returns_none() {
    let mut h = Quickhash1::new();
    h.update(b"data");
    h.disable();
    assert!(h.finish().is_none());
}

#[test]
fn hash_file_part() {
    let mut tmp = NamedTempFile::new().unwrap();
    tmp.write_all(b"0123456789").unwrap();
    tmp.flush().unwrap();

    let mut h1 = Quickhash1::new();
    h1.hash_file_part(tmp.path(), 2, Some(5)).unwrap();
    let r1 = h1.finish().unwrap();

    let mut h2 = Quickhash1::new();
    h2.update(b"23456");
    let r2 = h2.finish().unwrap();

    assert_eq!(r1, r2);
}

#[test]
fn hash_file_part_offset_past_eof_errors() {
    let mut tmp = NamedTempFile::new().unwrap();
    tmp.write_all(b"0123456789").unwrap();
    tmp.flush().unwrap();

    let mut h = Quickhash1::new();
    let err = h.hash_file_part(tmp.path(), 20, Some(1)).unwrap_err();
    assert!(err.to_string().contains("offset 20 exceeds file length 10"));
}

#[test]
fn hash_file_part_range_past_eof_errors() {
    let mut tmp = NamedTempFile::new().unwrap();
    tmp.write_all(b"0123456789").unwrap();
    tmp.flush().unwrap();

    let mut h = Quickhash1::new();
    let err = h.hash_file_part(tmp.path(), 8, Some(5)).unwrap_err();
    assert!(err.to_string().contains("only 2 bytes remain"));
}

#[test]
fn hash_exact_consumes_only_the_requested_bytes() {
    let mut hash = Quickhash1::new();
    hash.update(b"prefix");
    let mut reader: &[u8] = b"abcdefg";

    hash.hash_exact(&mut reader, 5, &mut [0; 2], |unread| {
        format!("{unread} bytes unread")
    })
    .unwrap();

    assert_eq!(reader, b"fg");
    let mut expected = Quickhash1::new();
    expected.update(b"prefixabcde");
    assert_eq!(hash.finish(), expected.finish());
}

#[test]
fn hash_exact_rejects_early_eof_without_changing_state() {
    // The second length has zero low 32 bits, so a truncating cast would read nothing.
    for len in [8, 1_u64 << 32] {
        let mut hash = Quickhash1::new();
        hash.update(b"prefix");
        let mut reader: &[u8] = b"abcde";

        let error = hash
            .hash_exact(&mut reader, len, &mut [0; 2], |unread| {
                format!("{unread} bytes unread")
            })
            .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
        assert_eq!(error.to_string(), format!("{} bytes unread", len - 5));
        let mut expected = Quickhash1::new();
        expected.update(b"prefix");
        assert_eq!(hash.finish(), expected.finish());
    }
}

#[test]
fn quickhash_matches_independent_vectors_across_padding_and_file_boundaries() {
    // Expected values were generated independently with Python hashlib/OpenSSL.
    let input: Vec<_> = (0..4097).map(|i| (i % 251) as u8).collect();
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&input).unwrap();
    file.flush().unwrap();
    for (len, expected) in [
        (
            0,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            55,
            "463eb28e72f82e0a96c0a4cc53690c571281131f672aa229e0d45ae59b598b59",
        ),
        (
            56,
            "da2ae4d6b36748f2a318f23e7ab1dfdf45acdc9d049bd80e59de82a60895f562",
        ),
        (
            63,
            "29af2686fd53374a36b0846694cc342177e428d1647515f078784d69cdb9e488",
        ),
        (
            64,
            "fdeab9acf3710362bd2658cdc9a29e8f9c757fcf9811603a8c447cd1d9151108",
        ),
        (
            65,
            "4bfd2c8b6f1eec7a2afeb48b934ee4b2694182027e6d0fc075074f2fabb31781",
        ),
        (
            4097,
            "a16560d668b843fb3be99ace41dbd18471f342bd3255a1d21204b35e43f74436",
        ),
    ] {
        for chunk_bytes in [1, 17, 64, 4096] {
            let mut hash = Quickhash1::new();
            for chunk in input[..len].chunks(chunk_bytes) {
                hash.update(chunk);
            }
            assert_eq!(hash.finish().unwrap(), expected);
        }
        let mut hash = Quickhash1::new();
        hash.hash_file_part(file.path(), 0, Some(len as u64))
            .unwrap();
        assert_eq!(hash.finish().unwrap(), expected);
    }
}
