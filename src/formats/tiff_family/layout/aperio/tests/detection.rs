use super::super::*;
use crate::formats::tiff_family::test_support::{build_tiff, SyntheticTag};

#[test]
fn detect_aperio_svs() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 4096),
        SyntheticTag::long(tags::IMAGE_LENGTH, 3072),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "Aperio Image Library v1.0"),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = AperioInterpreter;
    assert!(interpreter.detect(&container));
}

#[test]
fn reject_non_aperio_tiled() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 4096),
        SyntheticTag::long(tags::IMAGE_LENGTH, 3072),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "Generic TIFF"),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = AperioInterpreter;
    assert!(!interpreter.detect(&container));
}

#[test]
fn reject_stripped_aperio_description() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 4096),
        SyntheticTag::long(tags::IMAGE_LENGTH, 3072),
        SyntheticTag::ascii(tags::IMAGE_DESCRIPTION, "Aperio Image Library v1.0"),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = AperioInterpreter;
    assert!(!interpreter.detect(&container));
}

#[test]
fn reject_no_description() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 4096),
        SyntheticTag::long(tags::IMAGE_LENGTH, 3072),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interpreter = AperioInterpreter;
    assert!(!interpreter.detect(&container));
}
