use super::fixtures::{
    build_czi_bytes, jpeg_rgb, main_fixture, metadata_xml, write_fixture, AttachmentSpec,
    SubblockSpec,
};
use crate::core::limits::MAX_COMPRESSED_INPUT_BYTES;
use crate::formats::zeiss::container::{CziContainer, Dimension, PixelType};
use crate::formats::zeiss::preflight::preflight_czi_open_subblock_extent;
use crate::formats::zeiss::slide::ZeissSlide;
use crate::Compression;
use std::io::Write;

#[test]
fn native_container_reads_directories_metadata_subblocks_and_attachments() {
    let fixture = main_fixture();
    let mut container = CziContainer::open(fixture.path()).expect("open native CZI container");

    assert_eq!(container.subblocks().len(), 3);
    assert_eq!(container.subblocks()[0].pixel_type, PixelType::Bgr24);
    assert_eq!(
        container.subblocks()[0].coordinate.get(Dimension::S),
        Some(0)
    );
    assert_eq!(container.statistics().bounding_box_layer0.unwrap().w, 4);

    let xml = container.metadata_xml().expect("read metadata XML");
    assert!(xml.contains("Fixture Writer"));
    let summary = container.metadata().expect("parse metadata summary");
    assert_eq!(summary.image.sizes.get(&Dimension::X), Some(&4));
    assert_eq!(summary.channels[0].name.as_deref(), Some("Brightfield"));

    let raw = container.read_subblock(0).expect("read raw subblock");
    assert_eq!(raw.data, [3, 2, 1, 6, 5, 4, 9, 8, 7, 12, 11, 10]);
    let label = container
        .attachments()
        .iter()
        .find(|attachment| attachment.name == "Label")
        .expect("label attachment")
        .clone();
    let data = container
        .read_attachment(label.index)
        .expect("read attachment payload");
    assert!(data.starts_with(&[0xff, 0xd8]));
}

#[test]
fn native_container_rejects_directory_geometry_that_overflows_signed_coordinates() {
    let bytes = build_czi_bytes(
        &[SubblockSpec::bgr24(i32::MAX, 0, 1, 1, vec![1, 2, 3])],
        &[AttachmentSpec {
            name: "Ignored",
            file_type: "TXT",
            data: Vec::new(),
        }],
        &metadata_xml(1, 1),
    );
    let mut fixture = tempfile::NamedTempFile::new().expect("create malformed CZI");
    fixture.write_all(&bytes).expect("write malformed CZI");
    let error = CziContainer::open(fixture.path()).expect_err("reject overflowing extent");
    assert!(error.to_string().contains("geometry"), "{error}");
}

#[test]
fn raw_reads_and_preflight_reject_subblock_headers_with_the_same_error() {
    // Configured limits above the format's own, so preflight reaches the latter.
    let limits = crate::SlideLimits::default()
        .with_metadata_value_bytes(u64::MAX)
        .unwrap()
        .with_encoded_unit_bytes(u64::MAX)
        .unwrap();
    let side_data_over_limit = (16_u32 * 1024 * 1024 + 1).to_le_bytes().to_vec();
    let valid = build_czi_bytes(
        &[SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3])],
        &[],
        &metadata_xml(1, 1),
    );
    let fixed_part = valid.len() - (256 + 3);
    for (offset, patch, expected) in [
        (
            0,
            side_data_over_limit.clone(),
            "subblock metadata declares",
        ),
        (4, side_data_over_limit, "subblock attachment declares"),
        (
            8,
            (MAX_COMPRESSED_INPUT_BYTES + 1).to_le_bytes().to_vec(),
            "subblock data declares",
        ),
        (16, b"DE".to_vec(), "subblock schema"),
        (
            44,
            1_025_u32.to_le_bytes().to_vec(),
            "dimension count 1025 exceeds",
        ),
        (
            8,
            4_u64.to_le_bytes().to_vec(),
            "requires 260 bytes, exceeding its 259-byte segment",
        ),
    ] {
        let mut bytes = valid.clone();
        bytes[fixed_part + offset..][..patch.len()].copy_from_slice(&patch);
        let mut fixture = tempfile::NamedTempFile::new().expect("create malformed CZI");
        fixture.write_all(&bytes).expect("write malformed CZI");

        let mut container = CziContainer::open(fixture.path()).expect("directory is intact");
        let position = container.subblocks()[0].file_position;
        let raw = container
            .read_subblock(0)
            .expect_err("raw read of a malformed header")
            .to_string();
        let mut file = std::fs::File::open(fixture.path()).expect("open malformed CZI");
        let preflight =
            preflight_czi_open_subblock_extent(fixture.path(), &mut file, position, limits)
                .expect_err("preflight of a malformed header")
                .to_string();
        assert!(raw.contains(expected), "{raw}");
        assert!(preflight.ends_with(&raw), "{preflight} != {raw}");
    }
}

#[test]
fn level_encoding_samples_preflighted_lengths_without_rereading_the_source() {
    // Lengths 1..=65 make the sampled indexes visible in the total.
    let subblocks: Vec<_> = (0..65_i32)
        .map(|index| SubblockSpec::bgr24(index, 0, 1, 1, vec![0; index as usize + 1]))
        .collect();
    let fixture = write_fixture(&subblocks, &[], &metadata_xml(65, 1));
    let slide = ZeissSlide::parse(fixture.path()).expect("parse sampled CZI");
    fixture
        .as_file()
        .set_len(0)
        .expect("truncate the source after open");

    let encoding = slide.level_encoding(0).expect("sampled level encoding");
    assert_eq!(encoding.compression, Compression::None);
    // Every second subblock: 33 pixels of 3 bytes, stored in 1 + 3 + ... + 65 bytes.
    assert_eq!(encoding.decoded_bytes, Some(33 * 3));
    assert_eq!(encoding.encoded_bytes, Some(33 * 33));
}

#[test]
fn level_encoding_is_unknown_for_mixed_codecs() {
    let uncompressed = SubblockSpec::bgr24(0, 0, 8, 8, vec![0; 8 * 8 * 3]);
    let mut jpeg = SubblockSpec::bgr24(8, 0, 8, 8, jpeg_rgb(8, 8, &[200, 80, 20].repeat(8 * 8)));
    jpeg.compression = 1;
    let fixture = write_fixture(&[uncompressed, jpeg], &[], &metadata_xml(16, 8));
    let slide = ZeissSlide::parse(fixture.path()).expect("parse mixed-codec CZI");
    assert_eq!(slide.level_encoding(0), None);
}
