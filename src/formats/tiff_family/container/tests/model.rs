use super::*;

#[test]
fn tiff_type_from_u16_known_types() {
    assert_eq!(TiffType::from_u16(1), Some(TiffType::Byte));
    assert_eq!(TiffType::from_u16(2), Some(TiffType::Ascii));
    assert_eq!(TiffType::from_u16(3), Some(TiffType::Short));
    assert_eq!(TiffType::from_u16(4), Some(TiffType::Long));
    assert_eq!(TiffType::from_u16(5), Some(TiffType::Rational));
    assert_eq!(TiffType::from_u16(6), Some(TiffType::SByte));
    assert_eq!(TiffType::from_u16(7), Some(TiffType::Undefined));
    assert_eq!(TiffType::from_u16(8), Some(TiffType::SShort));
    assert_eq!(TiffType::from_u16(9), Some(TiffType::SLong));
    assert_eq!(TiffType::from_u16(10), Some(TiffType::SRational));
    assert_eq!(TiffType::from_u16(11), Some(TiffType::Float));
    assert_eq!(TiffType::from_u16(12), Some(TiffType::Double));
    assert_eq!(TiffType::from_u16(13), Some(TiffType::Ifd));
    assert_eq!(TiffType::from_u16(16), Some(TiffType::Long8));
    assert_eq!(TiffType::from_u16(17), Some(TiffType::SLong8));
    assert_eq!(TiffType::from_u16(18), Some(TiffType::Ifd8));
}

#[test]
fn tiff_type_from_u16_unknown() {
    assert_eq!(TiffType::from_u16(0), None);
    assert_eq!(TiffType::from_u16(14), None);
    assert_eq!(TiffType::from_u16(15), None);
    assert_eq!(TiffType::from_u16(19), None);
    assert_eq!(TiffType::from_u16(255), None);
}

#[test]
fn tiff_type_byte_sizes() {
    assert_eq!(TiffType::Byte.byte_size(), 1);
    assert_eq!(TiffType::Ascii.byte_size(), 1);
    assert_eq!(TiffType::Short.byte_size(), 2);
    assert_eq!(TiffType::Long.byte_size(), 4);
    assert_eq!(TiffType::Rational.byte_size(), 8);
    assert_eq!(TiffType::SByte.byte_size(), 1);
    assert_eq!(TiffType::Undefined.byte_size(), 1);
    assert_eq!(TiffType::SShort.byte_size(), 2);
    assert_eq!(TiffType::SLong.byte_size(), 4);
    assert_eq!(TiffType::SRational.byte_size(), 8);
    assert_eq!(TiffType::Float.byte_size(), 4);
    assert_eq!(TiffType::Double.byte_size(), 8);
    assert_eq!(TiffType::Long8.byte_size(), 8);
    assert_eq!(TiffType::SLong8.byte_size(), 8);
    assert_eq!(TiffType::Ifd.byte_size(), 4);
    assert_eq!(TiffType::Ifd8.byte_size(), 8);
}

#[test]
fn inline_value_construction_and_access() {
    let val = InlineValue::new(&[1, 2, 3, 4]);
    assert_eq!(val.as_bytes(), &[1, 2, 3, 4]);
}

#[test]
fn inline_value_empty() {
    let val = InlineValue::new(&[]);
    assert_eq!(val.as_bytes().len(), 0);
}

#[test]
fn inline_value_max_capacity() {
    let data = [0xFFu8; 8];
    let val = InlineValue::new(&data);
    assert_eq!(val.as_bytes().len(), 8);
    assert_eq!(val.as_bytes(), &data);
}

#[test]
#[should_panic(expected = "exceeds 8 bytes")]
fn inline_value_rejects_oversized() {
    let _ = InlineValue::new(&[0u8; 9]);
}
