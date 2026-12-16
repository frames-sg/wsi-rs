use super::super::TileSource;
use super::*;
use crate::formats::tiff_family::test_support::{build_bigtiff, build_tiff, SyntheticTag};

fn tiled(width: u32, height: u32, compression: u16) -> Vec<SyntheticTag> {
    vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, width),
        SyntheticTag::long(tags::IMAGE_LENGTH, height),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::short(tags::COMPRESSION, compression),
        SyntheticTag::long(tags::TILE_OFFSETS, 8),
        SyntheticTag::long(tags::TILE_BYTE_COUNTS, 1),
    ]
}

fn stripped(width: u32, height: u32, subfile_type: Option<u32>) -> Vec<SyntheticTag> {
    let mut tags = vec![
        SyntheticTag::long(
            crate::formats::tiff_family::container::tags::IMAGE_WIDTH,
            width,
        ),
        SyntheticTag::long(
            crate::formats::tiff_family::container::tags::IMAGE_LENGTH,
            height,
        ),
        SyntheticTag::short(crate::formats::tiff_family::container::tags::COMPRESSION, 1),
        SyntheticTag::long(
            crate::formats::tiff_family::container::tags::STRIP_OFFSETS,
            8,
        ),
        SyntheticTag::long(
            crate::formats::tiff_family::container::tags::STRIP_BYTE_COUNTS,
            1,
        ),
    ];
    if let Some(value) = subfile_type {
        tags.push(SyntheticTag::long(tags::SUBFILE_TYPE, value));
    }
    tags
}

#[test]
fn interpret_preserves_pyramid_order_properties_and_associated_images() {
    let mut first = tiled(1024, 512, 7);
    first.push(SyntheticTag::ascii(tags::MAKE, "Huron LE176"));
    first.push(SyntheticTag::ascii(
        tags::IMAGE_DESCRIPTION,
        "Scanner = LE176\nObjective = 20\nValue = left=right\nEmpty = ",
    ));
    let file = build_tiff(&[
        first,
        stripped(100, 50, None),
        tiled(512, 256, 1),
        stripped(80, 40, Some(1)),
        stripped(120, 60, Some(9)),
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let layout = HuronInterpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels.len(), 2);
    assert_eq!(levels[0].dimensions, (1024, 512));
    assert_eq!(levels[1].dimensions, (512, 256));
    assert_eq!(levels[1].downsample, 2.0);
    assert_eq!(layout.dataset.properties.vendor(), Some("huron"));
    assert_eq!(
        layout.dataset.properties.get("huron.Scanner"),
        Some("LE176")
    );
    assert_eq!(
        layout.dataset.properties.get("huron.Value"),
        Some("left=right")
    );
    assert_eq!(layout.dataset.properties.get("huron.Empty"), Some(""));
    assert_eq!(
        layout.dataset.associated_images["thumbnail"].dimensions,
        (100, 50)
    );
    assert_eq!(
        layout.dataset.associated_images["label"].dimensions,
        (80, 40)
    );
    assert_eq!(
        layout.dataset.associated_images["macro"].dimensions,
        (120, 60)
    );
}

#[test]
fn image_depth_and_compression_validation_fail_closed() {
    let mut depth = tiled(64, 32, 7);
    depth.push(SyntheticTag::ascii(tags::MAKE, "Huron"));
    depth.push(SyntheticTag::ascii(
        tags::IMAGE_DESCRIPTION,
        "Scanner=LE176",
    ));
    depth.push(SyntheticTag::long(tags::IMAGE_DEPTH, 2));
    let file = build_tiff(&[depth]);
    let container = TiffContainer::open(file.path()).unwrap();
    assert!(HuronInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("ImageDepth=2"));

    let mut unsupported = tiled(64, 32, 99);
    unsupported.push(SyntheticTag::ascii(tags::MAKE, "Huron"));
    unsupported.push(SyntheticTag::ascii(
        tags::IMAGE_DESCRIPTION,
        "Scanner=LE176",
    ));
    let file = build_tiff(&[unsupported]);
    let container = TiffContainer::open(file.path()).unwrap();
    assert!(HuronInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("unsupported TIFF compression"));
}

#[test]
fn missing_description_and_zero_tile_dimensions_are_rejected() {
    let mut missing = tiled(64, 32, 7);
    missing.push(SyntheticTag::ascii(tags::MAKE, "Huron"));
    let file = build_tiff(&[missing]);
    let container = TiffContainer::open(file.path()).unwrap();
    assert!(HuronInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("ImageDescription"));

    let mut zero = tiled(64, 32, 7);
    zero.push(SyntheticTag::long(tags::TILE_WIDTH, 0));
    zero.push(SyntheticTag::ascii(tags::MAKE, "Huron"));
    zero.push(SyntheticTag::ascii(
        tags::IMAGE_DESCRIPTION,
        "Scanner=LE176",
    ));
    let file = build_tiff(&[zero]);
    let container = TiffContainer::open(file.path()).unwrap();
    assert!(HuronInterpreter
        .interpret(&container)
        .unwrap_err()
        .to_string()
        .contains("tile dimensions must be > 0"));
}

#[test]
fn associated_images_reject_oversized_ifds_and_skip_empty_ones() {
    let first = || {
        let mut first = tiled(1024, 512, 7);
        first.push(SyntheticTag::ascii(tags::MAKE, "Huron LE176"));
        first.push(SyntheticTag::ascii(
            tags::IMAGE_DESCRIPTION,
            "Scanner = LE176",
        ));
        first
    };
    let oversized = |width: u64, height: u64, subfile_type: u32| {
        vec![
            SyntheticTag::long8(tags::IMAGE_WIDTH, width),
            SyntheticTag::long8(tags::IMAGE_LENGTH, height),
            SyntheticTag::short(tags::COMPRESSION, 1),
            SyntheticTag::long(tags::STRIP_OFFSETS, 8),
            SyntheticTag::long(tags::STRIP_BYTE_COUNTS, 1),
            SyntheticTag::long(tags::SUBFILE_TYPE, subfile_type),
        ]
    };
    for (ifds, expected) in [
        (
            vec![first(), oversized(1 << 32, 16, 0)],
            "Huron thumbnail width exceeds u32",
        ),
        (
            vec![first(), stripped(100, 50, None), oversized(16, 1 << 32, 1)],
            "Huron label height exceeds u32",
        ),
    ] {
        let file = build_bigtiff(&ifds);
        let container = TiffContainer::open(file.path()).unwrap();
        let error = HuronInterpreter.interpret(&container).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }

    // Empty and unnamed stripped images are not listed.
    let file = build_tiff(&[
        first(),
        stripped(0, 50, None),
        stripped(80, 40, Some(9)),
        stripped(60, 30, None),
    ]);
    let container = TiffContainer::open(file.path()).unwrap();
    let layout = HuronInterpreter.interpret(&container).unwrap();
    assert_eq!(layout.dataset.associated_images.len(), 1);
    assert_eq!(layout.associated_sources.len(), 1);
    let macro_image = &layout.dataset.associated_images["macro"];
    assert_eq!(
        (
            macro_image.dimensions,
            macro_image.sample_type,
            macro_image.channels
        ),
        ((80, 40), SampleType::Uint8, 3)
    );
    assert!(matches!(
        &layout.associated_sources["macro"],
        TileSource::Stripped {
            jpeg_tables: None,
            compression: Compression::None,
            strip_offsets,
            strip_byte_counts,
            ..
        } if strip_offsets == &[8] && strip_byte_counts == &[1]
    ));
}
