use wsi_dicom_core::{
    Dataset, Element, Length, PixelSequence, PrimitiveValue, Sequence, Tag, Value, Vr,
};

#[test]
fn dataset_replaces_elements_and_iterates_in_tag_order() {
    let mut data_set = Dataset::new();
    assert!(data_set
        .put(Element::new(Tag(2, 0), Vr::UL, 1_u32))
        .is_none());
    assert!(data_set
        .put(Element::new(Tag(1, 0), Vr::LO, "first"))
        .is_none());
    let replaced = data_set
        .put(Element::new(Tag(2, 0), Vr::UL, 2_u32))
        .unwrap();
    assert_eq!(replaced.to_int::<u32>().unwrap(), 1);
    assert_eq!(
        data_set.iter().map(Element::tag).collect::<Vec<_>>(),
        [Tag(1, 0), Tag(2, 0)]
    );
    assert_eq!(data_set.get(Tag(2, 0)).unwrap().to_int::<u32>().unwrap(), 2);
    let multiple = Element::new(Tag(3, 0), Vr::UL, vec![1_u32, 2]);
    assert!(multiple.to_u32().is_err());
}

#[test]
fn sequence_mutation_and_declared_lengths_are_preserved() {
    let item = Dataset::from_element_iter([Element::new(Tag(1, 1), Vr::SH, "A")]);
    let sequence = Sequence::new(vec![item], Length(18));
    let mut element = Element::new_with_len(Tag(1, 2), Vr::SQ, Length(18), sequence.into());
    assert_eq!(element.header().length().get(), Some(18));
    element.update_value(|value| {
        value.items_mut().unwrap().push(Dataset::new());
    });
    assert_eq!(element.items().unwrap().len(), 2);
    assert_eq!(element.length(), Length::UNDEFINED);

    let mut direct = Element::new_with_len(
        Tag(1, 3),
        Vr::SQ,
        Length(8),
        Sequence::new(Vec::new(), Length(8)).into(),
    );
    direct.items_mut().unwrap().push(Dataset::new());
    assert_eq!(direct.length(), Length::UNDEFINED);
}

#[test]
fn pixel_sequences_and_primitive_accessors_remain_distinct() {
    let pixel = Value::PixelSequence(PixelSequence::new(vec![0, 12], vec![vec![1], vec![2, 3]]));
    assert_eq!(pixel.offset_table().unwrap(), [0, 12]);
    assert_eq!(pixel.fragments().unwrap(), [vec![1], vec![2, 3]]);
    assert!(pixel.to_bytes().is_err());

    let text = Element::new(Tag(1, 1), Vr::LO, PrimitiveValue::from("text "));
    assert_eq!(text.as_str().unwrap(), "text");
    assert_eq!(text.to_str().unwrap(), "text");

    let tag = Element::new(Tag(1, 2), Vr::AT, Tag(4, 5));
    assert_eq!(tag.to_tag().unwrap(), Tag(4, 5));
}

#[test]
fn empty_primitive_is_an_empty_string_and_byte_value() {
    let empty = Element::new(Tag(1, 3), Vr::LT, PrimitiveValue::Empty);
    assert_eq!(empty.as_str().unwrap(), "");
    assert_eq!(empty.as_bytes().unwrap(), []);
}
