use std::borrow::{Borrow, Cow};
use std::collections::btree_map::{IntoIter, Values, ValuesMut};
use std::collections::BTreeMap;
use std::ops::Index;

use crate::error::invalid;
use crate::{Encoding, Error, PrimitiveValue, Tag, Vr};

/// The encoded Value Length from an element header.
///
/// Mutating a Sequence changes both its Sequence and Element lengths to
/// Undefined Length because the original explicit length is no longer valid.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Length(pub u32);

impl Length {
    pub const UNDEFINED: Self = Self(u32::MAX);

    #[must_use]
    pub const fn get(self) -> Option<u32> {
        if self.0 == u32::MAX {
            None
        } else {
            Some(self.0)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ElementHeader {
    pub tag: Tag,
    pub vr: Vr,
    pub len: Length,
}

impl ElementHeader {
    #[must_use]
    pub const fn tag(self) -> Tag {
        self.tag
    }

    #[must_use]
    pub const fn vr(self) -> Vr {
        self.vr
    }

    #[must_use]
    pub const fn length(self) -> Length {
        self.len
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Element {
    header: ElementHeader,
    value: Value,
    pub(crate) code_extension_vm: Option<std::num::NonZeroU32>,
}

impl Element {
    pub fn new(tag: Tag, vr: Vr, value: impl Into<Value>) -> Self {
        let value = value.into();
        let len = value.inferred_length();
        Self {
            header: ElementHeader { tag, vr, len },
            value,
            code_extension_vm: None,
        }
    }

    pub fn new_with_len(tag: Tag, vr: Vr, len: Length, mut value: Value) -> Self {
        if let Value::Sequence(sequence) = &mut value {
            sequence.length = len;
        }
        Self {
            header: ElementHeader { tag, vr, len },
            value,
            code_extension_vm: None,
        }
    }

    #[must_use]
    pub const fn tag(&self) -> Tag {
        self.header.tag
    }
    #[must_use]
    pub const fn vr(&self) -> Vr {
        self.header.vr
    }
    #[must_use]
    pub const fn length(&self) -> Length {
        self.header.len
    }
    #[must_use]
    pub const fn header(&self) -> &ElementHeader {
        &self.header
    }
    #[must_use]
    pub const fn value(&self) -> &Value {
        &self.value
    }
    #[must_use]
    pub fn into_value(self) -> Value {
        self.value
    }

    /// Encoded text multiplicity before ISO 2022 decoding, when the value used
    /// escape sequences. A forbidden 5CH byte may disappear during transcoding.
    pub fn code_extension_multiplicity(&self) -> Option<u32> {
        self.code_extension_vm.map(std::num::NonZeroU32::get)
    }

    pub fn update_value(&mut self, update: impl FnOnce(&mut Value)) {
        self.code_extension_vm = None;
        update(&mut self.value);
        self.header.len = self.value.inferred_length();
    }
    #[must_use]
    pub fn items(&self) -> Option<&[Dataset]> {
        self.value.items()
    }
    #[must_use]
    pub fn items_mut(&mut self) -> Option<&mut Vec<Dataset>> {
        let items = self.value.items_mut()?;
        self.header.len = Length::UNDEFINED;
        Some(items)
    }
    #[must_use]
    pub fn primitive(&self) -> Option<&PrimitiveValue> {
        self.value.primitive()
    }
    pub fn as_bytes(&self) -> Result<&[u8], Error> {
        self.value.as_bytes()
    }
    pub fn as_str(&self) -> Result<&str, Error> {
        self.value.as_str()
    }
    pub fn to_bytes(&self) -> Result<Cow<'_, [u8]>, Error> {
        self.value.to_bytes()
    }
    pub fn to_str(&self) -> Result<Cow<'_, str>, Error> {
        self.value.to_str()
    }
    pub fn to_multi_str(&self) -> Result<Cow<'_, [String]>, Error> {
        self.value.to_multi_str()
    }
    pub fn to_int<T>(&self) -> Result<T, Error>
    where
        T: TryFrom<i128>,
    {
        self.value.to_int()
    }
    pub fn to_multi_int<T>(&self) -> Result<Vec<T>, Error>
    where
        T: TryFrom<i128>,
    {
        self.value.to_multi_int()
    }
    pub fn to_float32(&self) -> Result<f32, Error> {
        self.value.to_float32()
    }
    pub fn to_multi_float32(&self) -> Result<Vec<f32>, Error> {
        self.value.to_multi_float32()
    }
    pub fn to_float64(&self) -> Result<f64, Error> {
        self.value.to_float64()
    }
    pub fn to_u32(&self) -> Result<u32, Error> {
        if self
            .primitive()
            .is_none_or(|value| value.multiplicity() != 1)
        {
            return Err(invalid(
                "DICOM integer value must contain exactly one value",
            ));
        }
        self.to_int()
    }
    pub fn to_f64(&self) -> Result<f64, Error> {
        if self
            .primitive()
            .is_none_or(|value| value.multiplicity() != 1)
        {
            return Err(invalid(
                "DICOM numeric value must contain exactly one value",
            ));
        }
        self.to_float64()
    }
    pub fn to_multi_float64(&self) -> Result<Vec<f64>, Error> {
        self.value.to_multi_float64()
    }
    pub fn to_tag(&self) -> Result<Tag, Error> {
        self.value.to_tag()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dataset(BTreeMap<Tag, Element>);

impl Dataset {
    #[must_use]
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }
    #[must_use]
    pub const fn new_empty() -> Self {
        Self::new()
    }

    #[must_use]
    pub fn from_element_iter(elements: impl IntoIterator<Item = Element>) -> Self {
        let mut data_set = Self::new();
        for element in elements {
            data_set.put(element);
        }
        data_set
    }

    #[must_use]
    pub fn get(&self, tag: impl Borrow<Tag>) -> Option<&Element> {
        self.0.get(tag.borrow())
    }
    #[must_use]
    pub fn get_mut(&mut self, tag: impl Borrow<Tag>) -> Option<&mut Element> {
        self.0.get_mut(tag.borrow())
    }

    pub fn element(&self, tag: impl Borrow<Tag>) -> Result<&Element, Error> {
        let tag = *tag.borrow();
        self.get(tag)
            .ok_or_else(|| invalid(format!("missing DICOM element {tag}")))
    }

    pub fn element_mut(&mut self, tag: impl Borrow<Tag>) -> Result<&mut Element, Error> {
        let tag = *tag.borrow();
        self.get_mut(tag)
            .ok_or_else(|| invalid(format!("missing DICOM element {tag}")))
    }

    pub fn put(&mut self, element: Element) -> Option<Element> {
        self.0.insert(element.tag(), element)
    }

    pub fn remove_element(&mut self, tag: impl Borrow<Tag>) -> bool {
        self.0.remove(tag.borrow()).is_some()
    }

    pub fn take_element(&mut self, tag: impl Borrow<Tag>) -> Result<Element, Error> {
        let tag = *tag.borrow();
        self.0
            .remove(&tag)
            .ok_or_else(|| invalid(format!("missing DICOM element {tag}")))
    }

    pub fn take(&mut self, tag: impl Borrow<Tag>) -> Option<Element> {
        self.0.remove(tag.borrow())
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Element) -> bool) {
        self.0.retain(|_, element| keep(element));
    }
    pub fn iter(&self) -> Values<'_, Tag, Element> {
        self.0.values()
    }
    pub fn iter_mut(&mut self) -> ValuesMut<'_, Tag, Element> {
        self.0.values_mut()
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }
}

impl FromIterator<Element> for Dataset {
    fn from_iter<T: IntoIterator<Item = Element>>(iter: T) -> Self {
        Self::from_element_iter(iter)
    }
}

impl<'a> IntoIterator for &'a Dataset {
    type Item = &'a Element;
    type IntoIter = std::collections::btree_map::Values<'a, Tag, Element>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.values()
    }
}

impl<'a> IntoIterator for &'a mut Dataset {
    type Item = &'a mut Element;
    type IntoIter = std::collections::btree_map::ValuesMut<'a, Tag, Element>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.values_mut()
    }
}

impl IntoIterator for Dataset {
    type Item = Element;
    type IntoIter = std::iter::Map<IntoIter<Tag, Element>, fn((Tag, Element)) -> Element>;
    fn into_iter(self) -> Self::IntoIter {
        fn value((_, value): (Tag, Element)) -> Element {
            value
        }
        self.0.into_iter().map(value)
    }
}

impl Index<&Tag> for Dataset {
    type Output = Element;
    fn index(&self, tag: &Tag) -> &Self::Output {
        &self.0[tag]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    items: Vec<Dataset>,
    length: Length,
}

impl Sequence {
    pub fn new(items: impl Into<Vec<Dataset>>, length: Length) -> Self {
        Self {
            items: items.into(),
            length,
        }
    }
    #[must_use]
    pub fn items(&self) -> &[Dataset] {
        &self.items
    }
    #[must_use]
    pub fn items_mut(&mut self) -> &mut Vec<Dataset> {
        self.length = Length::UNDEFINED;
        &mut self.items
    }
    #[must_use]
    pub const fn length(&self) -> Length {
        self.length
    }
}

impl From<Vec<Dataset>> for Sequence {
    fn from(items: Vec<Dataset>) -> Self {
        Self::new(items, Length::UNDEFINED)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PixelSequence {
    offset_table: Vec<u32>,
    fragments: Vec<Vec<u8>>,
}

impl PixelSequence {
    pub fn new(offset_table: impl Into<Vec<u32>>, fragments: impl Into<Vec<Vec<u8>>>) -> Self {
        Self {
            offset_table: offset_table.into(),
            fragments: fragments.into(),
        }
    }
    pub fn new_fragments(fragments: impl Into<Vec<Vec<u8>>>) -> Self {
        Self::new(Vec::new(), fragments)
    }
    #[must_use]
    pub fn offset_table(&self) -> &[u32] {
        &self.offset_table
    }
    #[must_use]
    pub fn fragments(&self) -> &[Vec<u8>] {
        &self.fragments
    }
    #[must_use]
    pub fn fragments_mut(&mut self) -> &mut Vec<Vec<u8>> {
        &mut self.fragments
    }
    #[must_use]
    pub fn into_parts(self) -> (Vec<u32>, Vec<Vec<u8>>) {
        (self.offset_table, self.fragments)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Primitive(PrimitiveValue),
    Sequence(Sequence),
    PixelSequence(PixelSequence),
}

impl Value {
    pub fn from_bytes(vr: Vr, bytes: Vec<u8>, encoding: Encoding) -> Result<Self, Error> {
        PrimitiveValue::from_bytes(vr, bytes, encoding).map(Self::Primitive)
    }
    #[must_use]
    pub fn items(&self) -> Option<&[Dataset]> {
        match self {
            Self::Sequence(value) => Some(value.items()),
            _ => None,
        }
    }
    #[must_use]
    pub fn items_mut(&mut self) -> Option<&mut Vec<Dataset>> {
        match self {
            Self::Sequence(value) => Some(value.items_mut()),
            _ => None,
        }
    }
    #[must_use]
    pub fn into_items(self) -> Option<Vec<Dataset>> {
        match self {
            Self::Sequence(value) => Some(value.items),
            _ => None,
        }
    }
    #[must_use]
    pub fn primitive(&self) -> Option<&PrimitiveValue> {
        match self {
            Self::Primitive(value) => Some(value),
            _ => None,
        }
    }
    #[must_use]
    pub fn offset_table(&self) -> Option<&[u32]> {
        match self {
            Self::PixelSequence(value) => Some(value.offset_table()),
            _ => None,
        }
    }
    #[must_use]
    pub fn fragments(&self) -> Option<&[Vec<u8>]> {
        match self {
            Self::PixelSequence(value) => Some(value.fragments()),
            _ => None,
        }
    }
    pub fn as_bytes(&self) -> Result<&[u8], Error> {
        match self {
            Self::Primitive(PrimitiveValue::U8(bytes)) => Ok(bytes),
            Self::Primitive(PrimitiveValue::Empty) => Ok(&[]),
            Self::Primitive(_) => Err(invalid("DICOM primitive is not a byte value")),
            _ => Err(invalid("DICOM container has no primitive bytes")),
        }
    }
    pub fn as_str(&self) -> Result<&str, Error> {
        match self {
            Self::Primitive(PrimitiveValue::Empty) => Ok(""),
            Self::Primitive(PrimitiveValue::Str(value)) => Ok(value.trim_end_matches([' ', '\0'])),
            Self::Primitive(PrimitiveValue::Strs(values)) if values.len() == 1 => {
                Ok(values[0].trim_end_matches([' ', '\0']))
            }
            _ => Err(invalid("DICOM value is not one text value")),
        }
    }
    pub fn to_bytes(&self) -> Result<Cow<'_, [u8]>, Error> {
        self.require_primitive()?.to_bytes()
    }
    pub fn to_str(&self) -> Result<Cow<'_, str>, Error> {
        self.require_primitive()?.to_str()
    }
    pub fn to_multi_str(&self) -> Result<Cow<'_, [String]>, Error> {
        self.require_primitive()?.to_multi_str()
    }
    pub fn to_int<T>(&self) -> Result<T, Error>
    where
        T: TryFrom<i128>,
    {
        self.require_primitive()?.to_int()
    }
    pub fn to_multi_int<T>(&self) -> Result<Vec<T>, Error>
    where
        T: TryFrom<i128>,
    {
        self.require_primitive()?.to_multi_int()
    }
    pub fn to_float32(&self) -> Result<f32, Error> {
        self.require_primitive()?.to_float32()
    }
    pub fn to_multi_float32(&self) -> Result<Vec<f32>, Error> {
        self.require_primitive()?.to_multi_float32()
    }
    pub fn to_float64(&self) -> Result<f64, Error> {
        self.require_primitive()?.to_float64()
    }
    pub fn to_multi_float64(&self) -> Result<Vec<f64>, Error> {
        self.require_primitive()?.to_multi_float64()
    }
    pub fn to_tag(&self) -> Result<Tag, Error> {
        match self.require_primitive()? {
            PrimitiveValue::Tags(values) if values.len() == 1 => Ok(values[0]),
            PrimitiveValue::Tags(_) => Err(invalid(
                "DICOM Attribute Tag value must contain exactly one value",
            )),
            _ => Err(invalid("DICOM value is not an Attribute Tag")),
        }
    }
    fn require_primitive(&self) -> Result<&PrimitiveValue, Error> {
        self.primitive()
            .ok_or_else(|| invalid("DICOM value is not primitive"))
    }
    fn inferred_length(&self) -> Length {
        match self {
            Self::Primitive(value) => {
                Length(u32::try_from(value.calculate_byte_len()).unwrap_or(u32::MAX))
            }
            Self::Sequence(value) => value.length(),
            Self::PixelSequence(_) => Length::UNDEFINED,
        }
    }
}

impl From<Sequence> for Value {
    fn from(value: Sequence) -> Self {
        Self::Sequence(value)
    }
}
impl From<Vec<Dataset>> for Value {
    fn from(value: Vec<Dataset>) -> Self {
        Self::Sequence(value.into())
    }
}
impl From<PixelSequence> for Value {
    fn from(value: PixelSequence) -> Self {
        Self::PixelSequence(value)
    }
}

impl<T> From<T> for Value
where
    PrimitiveValue: From<T>,
{
    fn from(value: T) -> Self {
        Self::Primitive(value.into())
    }
}
