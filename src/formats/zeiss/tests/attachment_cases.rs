use super::fixtures::main_fixture;
use crate::formats::zeiss::attachments::{
    associated_name, decode_associated_attachment, probe_associated_attachment,
};
use crate::formats::zeiss::container::CziContainer;

#[test]
fn associated_names_match_only_the_three_supported_zeiss_roles() {
    assert_eq!(associated_name("Label"), Some("label"));
    assert_eq!(associated_name("SlidePreview"), Some("macro"));
    assert_eq!(associated_name("Thumbnail"), Some("thumbnail"));
    for unsupported in ["label", "Preview", "", "Ignored"] {
        assert_eq!(associated_name(unsupported), None);
    }
}

#[test]
fn unknown_attachments_are_ignored_and_jpeg_probe_falls_back_to_decode() {
    let fixture = main_fixture();
    let mut czi = CziContainer::open(fixture.path()).expect("open fixture with attachments");
    let unknown = czi
        .attachments()
        .iter()
        .find(|attachment| attachment.name == "Ignored")
        .expect("unknown attachment")
        .clone();
    let limits = crate::SlideLimits::default();
    assert!(
        decode_associated_attachment(fixture.path(), &mut czi, &unknown, limits)
            .expect("ignore unknown attachment")
            .is_none()
    );

    let label = czi
        .attachments()
        .iter()
        .find(|attachment| attachment.name == "Label")
        .expect("label attachment")
        .clone();
    let metadata = probe_associated_attachment(
        std::path::Path::new("missing-source.czi"),
        &mut czi,
        &label,
        limits,
    )
    .expect("fallback label decode")
    .expect("supported label metadata");
    assert_eq!(metadata.dimensions, (2, 1));
    assert_eq!(metadata.channels, 3);
}

#[test]
fn embedded_attachment_probe_preserves_typed_metadata_without_composing_pixels() {
    use super::fixtures::{
        build_czi_bytes, metadata_xml, write_fixture, AttachmentSpec, SubblockSpec,
    };
    use crate::core::execution_telemetry::{test_count, Event};

    for (pixel_type, bytes_per_pixel) in [(3, 3), (4, 6), (9, 4)] {
        let data = (1..=2 * bytes_per_pixel).map(|value| value as u8).collect();
        let mut source = SubblockSpec::bgr24(1, 2, 2, 1, data);
        source.pixel_type = pixel_type;
        let embedded = build_czi_bytes(&[source], &[], &metadata_xml(2, 1));
        let fixture = write_fixture(
            &[SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3])],
            &[AttachmentSpec {
                name: "SlidePreview",
                file_type: "CZI",
                data: embedded,
            }],
            &metadata_xml(1, 1),
        );
        let mut czi = CziContainer::open(fixture.path()).unwrap();
        let attachment = czi.attachments()[0].clone();
        let limits = crate::SlideLimits::default();
        let (expected, pixels) =
            decode_associated_attachment(fixture.path(), &mut czi, &attachment, limits)
                .unwrap()
                .unwrap();
        match pixel_type {
            3 => assert_eq!(pixels.as_u8().unwrap(), &[3, 2, 1, 6, 5, 4]),
            4 => assert_eq!(
                pixels.data.as_u16().unwrap(),
                &[0x0605, 0x0403, 0x0201, 0x0c0b, 0x0a09, 0x0807]
            ),
            9 => assert_eq!(pixels.as_u8().unwrap(), &[3, 2, 1, 7, 6, 5]),
            _ => unreachable!(),
        }
        let composed_before = test_count(Event::ZeissEmbeddedComposedPixels);
        let actual = probe_associated_attachment(fixture.path(), &mut czi, &attachment, limits)
            .unwrap()
            .unwrap();
        assert_eq!(actual.dimensions, expected.dimensions);
        assert_eq!(actual.sample_type, expected.sample_type);
        assert_eq!(actual.channels, expected.channels);
        assert_eq!(actual.icc_profile, expected.icc_profile);
        assert_eq!(
            test_count(Event::ZeissEmbeddedComposedPixels),
            composed_before,
            "metadata probing must not compose an output plane"
        );
    }
}

#[test]
fn embedded_attachment_probe_keeps_payload_and_pixel_contract_errors() {
    use super::fixtures::{
        build_czi_bytes, metadata_xml, write_fixture, AttachmentSpec, SubblockSpec,
    };

    let short = SubblockSpec::bgr24(0, 0, 2, 1, vec![1, 2]);
    let mut unsupported = SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3]);
    unsupported.compression = 5;
    let mut typed = SubblockSpec::bgr24(1, 0, 1, 1, vec![0; 6]);
    typed.pixel_type = 4;
    let overflowing = SubblockSpec::bgr24(i32::MAX, 0, 1, 1, vec![1, 2, 3]);
    for (sources, fails_preflight) in [
        (vec![short], false),
        (vec![unsupported], false),
        (
            vec![SubblockSpec::bgr24(0, 0, 1, 1, vec![0; 3]), typed],
            false,
        ),
        (vec![overflowing], true),
    ] {
        let embedded = build_czi_bytes(&sources, &[], &metadata_xml(2, 1));
        let fixture = write_fixture(
            &[SubblockSpec::bgr24(0, 0, 1, 1, vec![1, 2, 3])],
            &[AttachmentSpec {
                name: "SlidePreview",
                file_type: "CZI",
                data: embedded,
            }],
            &metadata_xml(1, 1),
        );
        let mut czi = CziContainer::open(fixture.path()).unwrap();
        let attachment = czi.attachments()[0].clone();
        let limits = crate::SlideLimits::default();
        let expected = decode_associated_attachment(fixture.path(), &mut czi, &attachment, limits)
            .unwrap_err();
        let actual =
            probe_associated_attachment(fixture.path(), &mut czi, &attachment, limits).unwrap_err();
        assert_eq!(actual.to_string(), expected.to_string());
        let names_slide = matches!(
            &actual,
            crate::WsiError::InvalidSlide { path, .. } if path == fixture.path()
        );
        assert_eq!(names_slide, fails_preflight, "{actual:?}");
    }
}

#[test]
fn source_encodings_report_level_and_attachment_codecs_with_stored_sizes() {
    let fixture = main_fixture();
    let slide = crate::Slide::open(fixture.path()).expect("open CZI fixture");

    // Level 0: two uncompressed 2x2 Bgr24 subblocks of 12 stored bytes each.
    let level0 = slide
        .level_encoding(0usize, 0usize, 0u32)
        .unwrap()
        .expect("level 0 encoding");
    assert_eq!(level0.compression, crate::Compression::None);
    assert_eq!(level0.decoded_bytes, Some(24));
    assert_eq!(level0.encoded_bytes, Some(24));
    // Level 1: one 2x1 downsampled subblock.
    let level1 = slide
        .level_encoding(0usize, 0usize, 1u32)
        .unwrap()
        .expect("level 1 encoding");
    assert_eq!(
        (level1.decoded_bytes, level1.encoded_bytes),
        (Some(6), Some(6))
    );

    let label = slide
        .associated_encoding("label")
        .unwrap()
        .expect("label encoding");
    assert_eq!(label.compression, crate::Compression::Jpeg);
    assert_eq!(label.decoded_bytes, Some(2 * 3));
    // The macro is an embedded CZI whose single subblock is uncompressed.
    let preview = slide
        .associated_encoding("macro")
        .unwrap()
        .expect("macro encoding");
    assert_eq!(preview.compression, crate::Compression::None);
    assert!(slide.associated_encoding("thumbnail").unwrap().is_none());
}
