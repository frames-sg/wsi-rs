use wsi_dicom_core::PrimitiveValue;
use wsi_dicom_core::{Encoding, Error, Tag, Vr};

#[test]
fn bytes_decode_by_vr_and_round_trip_canonical_little_endian() {
    let value = PrimitiveValue::from_bytes(
        Vr::AT,
        [0x00, 0x48, 0x02, 0x1A].to_vec(),
        Encoding::ExplicitBig,
    )
    .unwrap();
    assert_eq!(value, PrimitiveValue::Tags(vec![Tag(0x0048, 0x021A)]));
    assert_eq!(
        value.to_bytes().unwrap().as_ref(),
        &[0x48, 0x00, 0x1A, 0x02]
    );

    let values = PrimitiveValue::from_bytes(
        Vr::SS,
        [0xFF, 0xFF, 0x00, 0x02].to_vec(),
        Encoding::ExplicitBig,
    )
    .unwrap();
    assert_eq!(values.to_multi_int::<i64>().unwrap(), [-1, 2]);
    assert!(matches!(
        values.to_multi_int::<u32>(),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn text_padding_multiplicity_and_numeric_conversion_are_checked() {
    assert_eq!(PrimitiveValue::Empty.to_str().unwrap(), "");
    assert!(PrimitiveValue::Empty.to_multi_str().unwrap().is_empty());

    let text = PrimitiveValue::from_bytes(Vr::DS, b"0.5\\2.25 ".to_vec(), Encoding::ExplicitLittle)
        .unwrap();
    assert_eq!(text.multiplicity(), 2);
    assert_eq!(text.calculate_byte_len(), 10);
    assert_eq!(text.to_multi_str().unwrap().as_ref(), &["0.5", "2.25"]);
    assert_eq!(text.to_multi_float64().unwrap(), [0.5, 2.25]);
    assert_eq!(text.to_float64().unwrap(), 0.5);
    assert_eq!(text.to_bytes().unwrap().as_ref(), b"0.5\\2.25 ");

    let large = PrimitiveValue::U64(vec![u64::MAX]);
    assert!(large.to_int::<u32>().is_err());
    assert_eq!(large.to_int::<u64>().unwrap(), u64::MAX);

    let barcode =
        PrimitiveValue::from_bytes(Vr::LT, b"CASE\\BLOCK ".to_vec(), Encoding::ExplicitLittle)
            .unwrap();
    assert_eq!(barcode.multiplicity(), 1);
    assert_eq!(barcode.to_str().unwrap(), "CASE\\BLOCK");
    assert_eq!(barcode.to_bytes().unwrap().as_ref(), b"CASE\\BLOCK ");

    let multi =
        PrimitiveValue::from_bytes(Vr::LO, b"LEFT\\RIGHT".to_vec(), Encoding::ExplicitLittle)
            .unwrap();
    assert_eq!(multi.multiplicity(), 2);
}

#[test]
fn binary_bytes_are_borrowed_and_bad_widths_are_rejected() {
    let bytes = PrimitiveValue::U8(vec![1, 2, 3]);
    assert_eq!(bytes.calculate_byte_len(), 4);
    assert_eq!(PrimitiveValue::from("abc").calculate_byte_len(), 4);
    assert!(matches!(
        bytes.to_bytes().unwrap(),
        std::borrow::Cow::Borrowed(_)
    ));
    assert!(PrimitiveValue::from_bytes(Vr::FD, vec![0; 7], Encoding::ExplicitLittle,).is_err());
}
