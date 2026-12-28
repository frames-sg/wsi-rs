use std::io::{BufReader, Cursor};

use wsi_dicom_core::{
    read_dataset, tags, Dataset, Encoding, Error, Length, PrimitiveValue, ReadLimits, Tag, Vr,
};

const UNDEFINED: u32 = u32::MAX;

#[test]
fn reads_nested_text_with_inherited_charset_and_raw_lengths() {
    let mut bytes = Vec::new();
    short(
        &mut bytes,
        tags::SPECIFIC_CHARACTER_SET,
        Vr::CS,
        b"ISO_IR 100",
    );
    short(&mut bytes, tags::BARCODE_VALUE, Vr::LT, b"A\\B ");
    long_header(&mut bytes, Tag(0x0008, 0x1111), Vr::SQ, UNDEFINED);
    item(&mut bytes, UNDEFINED);
    short(&mut bytes, Tag(0x0008, 0x0080), Vr::LO, b"caf\xe9");
    delimiter(&mut bytes, Tag(0xFFFE, 0xE00D));
    item(&mut bytes, UNDEFINED);
    short(
        &mut bytes,
        tags::SPECIFIC_CHARACTER_SET,
        Vr::CS,
        b"ISO_IR 192",
    );
    short(&mut bytes, Tag(0x0008, 0x0080), Vr::LO, "蛍光".as_bytes());
    delimiter(&mut bytes, Tag(0xFFFE, 0xE00D));
    delimiter(&mut bytes, Tag(0xFFFE, 0xE0DD));

    let dataset = parse(bytes, Encoding::ExplicitLittle, None, ReadLimits::default()).unwrap();
    assert_eq!(
        dataset
            .element(tags::BARCODE_VALUE)
            .unwrap()
            .to_str()
            .unwrap(),
        "A\\B"
    );
    let sequence = dataset.element(Tag(0x0008, 0x1111)).unwrap();
    assert_eq!(sequence.length(), Length::UNDEFINED);
    let item = &sequence.value().items().unwrap()[0];
    assert_eq!(
        item.element(Tag(0x0008, 0x0080)).unwrap().to_str().unwrap(),
        "café"
    );
    let item = &sequence.value().items().unwrap()[1];
    assert_eq!(
        item.element(Tag(0x0008, 0x0080)).unwrap().to_str().unwrap(),
        "蛍光"
    );
}

#[test]
fn stops_before_top_level_bulk_data_and_checks_limits_before_allocation() {
    let mut bytes = Vec::new();
    short(&mut bytes, Tag(0x0010, 0x0010), Vr::PN, b"A^B ");
    long_header(&mut bytes, tags::PIXEL_DATA, Vr::OB, 4);
    bytes.extend_from_slice(&[1, 2, 3, 4]);
    let dataset = parse(
        bytes,
        Encoding::ExplicitLittle,
        Some(tags::PIXEL_DATA),
        ReadLimits::default(),
    )
    .unwrap();
    assert_eq!(dataset.len(), 1);
    assert!(dataset.get(tags::PIXEL_DATA).is_none());

    let mut hostile = Vec::new();
    long_header(&mut hostile, Tag(0x7776, 0x0010), Vr::OB, 1024);
    let limits = ReadLimits {
        max_value_bytes: 16,
        ..ReadLimits::default()
    };
    let error = parse(hostile, Encoding::ExplicitLittle, None, limits).unwrap_err();
    assert!(error.to_string().contains("max_value_bytes=16"));

    let mut multi = Vec::new();
    short(&mut multi, Tag(0x0008, 0x0080), Vr::LO, b"a\\b\\c\\d ");
    let limits = ReadLimits {
        max_total_bytes: 9,
        ..ReadLimits::default()
    };
    assert!(parse(multi, Encoding::ExplicitLittle, None, limits).is_err());
}

#[test]
fn keeps_pixel_offsets_fragments_and_contextual_implicit_values() {
    let mut pixels = Vec::new();
    long_header(&mut pixels, tags::PIXEL_DATA, Vr::OB, UNDEFINED);
    item(&mut pixels, 4);
    pixels.extend_from_slice(&0u32.to_le_bytes());
    item(&mut pixels, 2);
    pixels.extend_from_slice(&[7, 9]);
    delimiter(&mut pixels, Tag(0xFFFE, 0xE0DD));
    let dataset = parse(
        pixels,
        Encoding::ExplicitLittle,
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let pixel = dataset.element(tags::PIXEL_DATA).unwrap().value();
    assert_eq!(pixel.offset_table().unwrap(), &[0]);
    assert_eq!(pixel.fragments().unwrap(), &[vec![7, 9]]);

    let mut implicit = Vec::new();
    implicit_element(&mut implicit, Tag(0x0028, 0), &20u32.to_le_bytes());
    implicit_element(
        &mut implicit,
        tags::PIXEL_REPRESENTATION,
        &1u16.to_le_bytes(),
    );
    implicit_element(&mut implicit, Tag(0x0028, 0x0120), &(-1i16).to_le_bytes());
    implicit_header(&mut implicit, Tag(0x0008, 0x1111), UNDEFINED);
    item(&mut implicit, UNDEFINED);
    let descriptor = [1i16, -1, 8]
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect::<Vec<_>>();
    implicit_element(&mut implicit, Tag(0x0028, 0x3002), &descriptor);
    delimiter(&mut implicit, Tag(0xFFFE, 0xE00D));
    delimiter(&mut implicit, Tag(0xFFFE, 0xE0DD));
    implicit_element(&mut implicit, Tag(0x5400, 0x1010), &[1, 0, 2, 0]);
    let dataset = parse(
        implicit,
        Encoding::ImplicitLittle,
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let group_length = dataset.element(Tag(0x0028, 0)).unwrap();
    assert_eq!(group_length.vr(), Vr::UL);
    assert_eq!(group_length.to_u32().unwrap(), 20);
    let padding = dataset.element(Tag(0x0028, 0x0120)).unwrap();
    assert_eq!(padding.vr(), Vr::SS);
    assert_eq!(
        padding.value().primitive(),
        Some(&PrimitiveValue::I16(vec![-1]))
    );
    let item = &dataset
        .element(Tag(0x0008, 0x1111))
        .unwrap()
        .items()
        .unwrap()[0];
    let descriptor = item.element(Tag(0x0028, 0x3002)).unwrap();
    assert_eq!(descriptor.vr(), Vr::SS);
    assert_eq!(
        descriptor.value().primitive(),
        Some(&PrimitiveValue::I16(vec![1, -1, 8]))
    );
    let waveform = dataset.element(Tag(0x5400, 0x1010)).unwrap();
    assert_eq!(waveform.vr(), Vr::OW);
    assert_eq!(
        waveform.value().primitive(),
        Some(&PrimitiveValue::U16(vec![1, 2]))
    );

    let mut native = Vec::new();
    implicit_element(&mut native, tags::BITS_ALLOCATED, &16u16.to_le_bytes());
    implicit_element(&mut native, tags::PIXEL_DATA, &[1, 0, 2, 0]);
    let dataset = parse(
        native,
        Encoding::ImplicitLittle,
        None,
        ReadLimits::default(),
    )
    .unwrap();
    let pixel = dataset.element(tags::PIXEL_DATA).unwrap();
    assert_eq!(pixel.vr(), Vr::OW);
    assert_eq!(
        pixel.value().primitive(),
        Some(&PrimitiveValue::U16(vec![1, 2]))
    );
}

#[test]
fn empty_items_are_bounded_by_the_element_limit() {
    let mut bytes = Vec::new();
    long_header(&mut bytes, Tag(0x0008, 0x1111), Vr::SQ, UNDEFINED);
    for _ in 0..4 {
        item(&mut bytes, 0);
    }
    delimiter(&mut bytes, Tag(0xFFFE, 0xE0DD));
    let limits = ReadLimits {
        max_elements: 3,
        ..ReadLimits::default()
    };
    assert!(matches!(
        parse(bytes, Encoding::ExplicitLittle, None, limits),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn defined_length_items_do_not_consume_the_following_sequence() {
    let mut bytes = Vec::new();
    for tag in [Tag(0x0008, 0x1110), Tag(0x0008, 0x1115)] {
        long_header(&mut bytes, tag, Vr::SQ, 8);
        item(&mut bytes, 0);
    }
    let dataset = parse(bytes, Encoding::ExplicitLittle, None, ReadLimits::default()).unwrap();
    for tag in [Tag(0x0008, 0x1110), Tag(0x0008, 0x1115)] {
        let element = dataset.element(tag).unwrap();
        assert_eq!(element.length(), Length(8));
        assert_eq!(element.items().unwrap(), &[Dataset::new()]);
    }
}

fn parse(
    bytes: Vec<u8>,
    encoding: Encoding,
    stop: Option<Tag>,
    limits: ReadLimits,
) -> Result<Dataset, Error> {
    read_dataset(BufReader::new(Cursor::new(bytes)), encoding, stop, limits)
}

fn short(output: &mut Vec<u8>, tag: Tag, vr: Vr, value: &[u8]) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&vr.to_bytes());
    output.extend_from_slice(&(value.len() as u16).to_le_bytes());
    output.extend_from_slice(value);
}

fn long_header(output: &mut Vec<u8>, tag: Tag, vr: Vr, len: u32) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&vr.to_bytes());
    output.extend_from_slice(&[0, 0]);
    output.extend_from_slice(&len.to_le_bytes());
}

fn item(output: &mut Vec<u8>, len: u32) {
    output.extend_from_slice(&Tag(0xFFFE, 0xE000).to_le_bytes());
    output.extend_from_slice(&len.to_le_bytes());
}

fn delimiter(output: &mut Vec<u8>, tag: Tag) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&0u32.to_le_bytes());
}

fn implicit_element(output: &mut Vec<u8>, tag: Tag, value: &[u8]) {
    implicit_header(output, tag, value.len() as u32);
    output.extend_from_slice(value);
}

fn implicit_header(output: &mut Vec<u8>, tag: Tag, len: u32) {
    output.extend_from_slice(&tag.to_le_bytes());
    output.extend_from_slice(&len.to_le_bytes());
}
