use super::common::compression_from_tag;
use super::*;
use crate::formats::tiff_family::test_support::{build_bigtiff, build_tiff, SyntheticTag};

#[test]
fn compression_from_tag_maps_every_known_and_unknown_value() {
    for (tag, expected) in [
        (1, Compression::None),
        (5, Compression::Lzw),
        (6, Compression::Jpeg),
        (7, Compression::Jpeg),
        (8, Compression::Deflate),
        (22610, Compression::JpegXr),
        (32773, Compression::PackBits),
        (32946, Compression::Deflate),
        (33003, Compression::Jp2kYcbcr),
        (33004, Compression::Jp2kRgb),
        (33005, Compression::Jp2kYcbcr),
        (50000, Compression::Zstd),
        (99, Compression::Other(99)),
        (999, Compression::Other(999)),
        (9999, Compression::Other(9999)),
    ] {
        assert_eq!(compression_from_tag(tag), expected, "tag {tag}");
    }
}

#[test]
fn dataset_identity_uses_the_opened_tiff_when_its_path_is_replaced() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::blob_offsets(tags::TILE_OFFSETS, vec![vec![1; 65_537], vec![2; 3]]),
        SyntheticTag::long_array(tags::TILE_BYTE_COUNTS, &[65_537, 3]),
    ]]);
    let container = TiffContainer::open(file.path()).unwrap();
    let id = container.top_ifds()[0];
    let original = compute_tiff_dataset_identity(&container, id, id).unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::rename(file.path(), dir.path().join("original.tif")).unwrap();
    std::fs::write(file.path(), vec![0; container.file_len() as usize]).unwrap();

    let identity = compute_tiff_dataset_identity(&container, id, id).unwrap();
    assert_eq!(identity.quickhash1.unwrap(), original.quickhash1.unwrap());
}

#[test]
fn oversized_level_identity_is_stable_and_depends_on_tile_byte_counts() {
    let fallback_id = |byte_count: u64| {
        let file = build_bigtiff(&[vec![
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_OFFSETS, 8),
            SyntheticTag::long8(tags::TILE_BYTE_COUNTS, byte_count),
        ]]);
        let container = TiffContainer::open(file.path()).unwrap();
        let ifd_id = container.top_ifds()[0];
        let identity = compute_tiff_dataset_identity(&container, ifd_id, ifd_id).unwrap();
        assert!(identity.quickhash1.is_none());
        identity.dataset_id
    };

    let id = fallback_id(QUICKHASH_MAX_LEVEL_BYTES + 1);
    assert_eq!(fallback_id(QUICKHASH_MAX_LEVEL_BYTES + 1), id);
    assert_ne!(fallback_id(QUICKHASH_MAX_LEVEL_BYTES + 2), id);
}

#[test]
fn dataset_identity_falls_back_when_level_byte_counts_overflow_u64() {
    // A wrapping sum is zero, which would pass the quickhash size limit.
    let file = build_bigtiff(&[vec![
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long_array(tags::TILE_OFFSETS, &[0, 0]),
        SyntheticTag::long8_array(tags::TILE_BYTE_COUNTS, &[1 << 63, 1 << 63]),
    ]]);
    let container = TiffContainer::open(file.path()).unwrap();
    let ifd_id = container.top_ifds()[0];

    let identity = compute_tiff_dataset_identity(&container, ifd_id, ifd_id).unwrap();

    assert!(identity.quickhash1.is_none());
}
