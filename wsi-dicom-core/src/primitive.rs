use std::borrow::Cow;

use crate::error::invalid;
use crate::{Encoding, Error, Tag, Vr};

/// One typed primitive DICOM value.
#[derive(Clone, Debug, PartialEq)]
pub enum PrimitiveValue {
    Empty,
    Str(String),
    Strs(Vec<String>),
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    Tags(Vec<Tag>),
}

impl PrimitiveValue {
    /// Decodes one primitive value. Text bytes must already be UTF-8.
    pub fn from_bytes(vr: Vr, bytes: Vec<u8>, encoding: Encoding) -> Result<Self, Error> {
        if bytes.is_empty() {
            return Ok(Self::Empty);
        }
        if vr.is_text() {
            let text = String::from_utf8(bytes)
                .map_err(|_| invalid(format!("DICOM {vr} value is not valid UTF-8")))?;
            return if vr.is_multi_text() && text.contains('\\') {
                Ok(Self::Strs(text.split('\\').map(str::to_owned).collect()))
            } else {
                Ok(Self::Str(text))
            };
        }

        let big = encoding == Encoding::ExplicitBig;
        match vr {
            Vr::OB | Vr::UN => Ok(Self::U8(bytes)),
            Vr::US | Vr::OW => {
                decode_numbers::<2, u16>(bytes, big, u16::from_le_bytes, u16::from_be_bytes)
                    .map(Self::U16)
            }
            Vr::SS => decode_numbers::<2, i16>(bytes, big, i16::from_le_bytes, i16::from_be_bytes)
                .map(Self::I16),
            Vr::UL | Vr::OL => {
                decode_numbers::<4, u32>(bytes, big, u32::from_le_bytes, u32::from_be_bytes)
                    .map(Self::U32)
            }
            Vr::SL => decode_numbers::<4, i32>(bytes, big, i32::from_le_bytes, i32::from_be_bytes)
                .map(Self::I32),
            Vr::UV | Vr::OV => {
                decode_numbers::<8, u64>(bytes, big, u64::from_le_bytes, u64::from_be_bytes)
                    .map(Self::U64)
            }
            Vr::SV => decode_numbers::<8, i64>(bytes, big, i64::from_le_bytes, i64::from_be_bytes)
                .map(Self::I64),
            Vr::FL | Vr::OF => {
                decode_numbers::<4, f32>(bytes, big, f32::from_le_bytes, f32::from_be_bytes)
                    .map(Self::F32)
            }
            Vr::FD | Vr::OD => {
                decode_numbers::<8, f64>(bytes, big, f64::from_le_bytes, f64::from_be_bytes)
                    .map(Self::F64)
            }
            Vr::AT => {
                let words =
                    decode_numbers::<2, u16>(bytes, big, u16::from_le_bytes, u16::from_be_bytes)?;
                if !words.len().is_multiple_of(2) {
                    return Err(invalid("DICOM AT value has an incomplete tag"));
                }
                let (pairs, remainder) = words.as_chunks::<2>();
                debug_assert!(remainder.is_empty());
                Ok(Self::Tags(
                    pairs.iter().map(|value| Tag(value[0], value[1])).collect(),
                ))
            }
            _ => Err(invalid(format!(
                "DICOM {vr} has no supported primitive representation"
            ))),
        }
    }

    /// Encodes canonical little-endian bytes without adding padding.
    pub fn to_bytes(&self) -> Result<Cow<'_, [u8]>, Error> {
        match self {
            Self::Empty => Ok(Cow::Borrowed(&[])),
            Self::Str(value) => Ok(Cow::Borrowed(value.as_bytes())),
            Self::Strs(values) => Ok(Cow::Owned(values.join("\\").into_bytes())),
            Self::U8(values) => Ok(Cow::Borrowed(values)),
            Self::U16(values) => Ok(Cow::Owned(encode_numbers(values, u16::to_le_bytes))),
            Self::U32(values) => Ok(Cow::Owned(encode_numbers(values, u32::to_le_bytes))),
            Self::U64(values) => Ok(Cow::Owned(encode_numbers(values, u64::to_le_bytes))),
            Self::I16(values) => Ok(Cow::Owned(encode_numbers(values, i16::to_le_bytes))),
            Self::I32(values) => Ok(Cow::Owned(encode_numbers(values, i32::to_le_bytes))),
            Self::I64(values) => Ok(Cow::Owned(encode_numbers(values, i64::to_le_bytes))),
            Self::F32(values) => Ok(Cow::Owned(encode_numbers(values, f32::to_le_bytes))),
            Self::F64(values) => Ok(Cow::Owned(encode_numbers(values, f64::to_le_bytes))),
            Self::Tags(values) => {
                let mut bytes = Vec::with_capacity(values.len().saturating_mul(4));
                for tag in values {
                    bytes.extend_from_slice(&tag.to_le_bytes());
                }
                Ok(Cow::Owned(bytes))
            }
        }
    }

    /// Returns text with DICOM trailing padding removed.
    pub fn to_str(&self) -> Result<Cow<'_, str>, Error> {
        match self {
            Self::Str(value) => Ok(Cow::Borrowed(value.trim_end_matches([' ', '\0']))),
            Self::Strs(values) => Ok(Cow::Owned(
                values.join("\\").trim_end_matches([' ', '\0']).to_owned(),
            )),
            Self::Empty => Ok(Cow::Borrowed("")),
            Self::U8(values) => Ok(Cow::Owned(join_display(values))),
            Self::U16(values) => Ok(Cow::Owned(join_display(values))),
            Self::U32(values) => Ok(Cow::Owned(join_display(values))),
            Self::U64(values) => Ok(Cow::Owned(join_display(values))),
            Self::I16(values) => Ok(Cow::Owned(join_display(values))),
            Self::I32(values) => Ok(Cow::Owned(join_display(values))),
            Self::I64(values) => Ok(Cow::Owned(join_display(values))),
            Self::F32(values) => Ok(Cow::Owned(join_display(values))),
            Self::F64(values) => Ok(Cow::Owned(join_display(values))),
            Self::Tags(values) => Ok(Cow::Owned(join_display(values))),
        }
    }

    /// Returns text multiplicity with padding removed from the final value.
    pub fn to_multi_str(&self) -> Result<Cow<'_, [String]>, Error> {
        match self {
            Self::Str(value) => Ok(Cow::Owned(vec![value
                .trim_end_matches([' ', '\0'])
                .to_owned()])),
            Self::Strs(values) => {
                if values
                    .last()
                    .is_none_or(|value| !value.ends_with([' ', '\0']))
                {
                    return Ok(Cow::Borrowed(values));
                }
                let mut values = values.clone();
                if let Some(last) = values.last_mut() {
                    last.truncate(last.trim_end_matches([' ', '\0']).len());
                }
                Ok(Cow::Owned(values))
            }
            Self::Empty => Ok(Cow::Borrowed(&[])),
            Self::U8(values) => Ok(Cow::Owned(display_values(values))),
            Self::U16(values) => Ok(Cow::Owned(display_values(values))),
            Self::U32(values) => Ok(Cow::Owned(display_values(values))),
            Self::U64(values) => Ok(Cow::Owned(display_values(values))),
            Self::I16(values) => Ok(Cow::Owned(display_values(values))),
            Self::I32(values) => Ok(Cow::Owned(display_values(values))),
            Self::I64(values) => Ok(Cow::Owned(display_values(values))),
            Self::F32(values) => Ok(Cow::Owned(display_values(values))),
            Self::F64(values) => Ok(Cow::Owned(display_values(values))),
            Self::Tags(values) => Ok(Cow::Owned(display_values(values))),
        }
    }

    pub fn to_int<T>(&self) -> Result<T, Error>
    where
        T: TryFrom<i128>,
    {
        self.to_multi_int::<T>()?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("DICOM value is empty"))
    }

    pub fn to_multi_int<T>(&self) -> Result<Vec<T>, Error>
    where
        T: TryFrom<i128>,
    {
        match self {
            Self::U8(values) => convert_unsigned(values.iter().map(|&value| u128::from(value))),
            Self::U16(values) => convert_unsigned(values.iter().map(|&value| u128::from(value))),
            Self::U32(values) => convert_unsigned(values.iter().map(|&value| u128::from(value))),
            Self::U64(values) => convert_unsigned(values.iter().map(|&value| u128::from(value))),
            Self::I16(values) => convert_signed(values.iter().map(|&value| i128::from(value))),
            Self::I32(values) => convert_signed(values.iter().map(|&value| i128::from(value))),
            Self::I64(values) => convert_signed(values.iter().map(|&value| i128::from(value))),
            Self::Str(value) => parse_integer_strings(std::slice::from_ref(value)),
            Self::Strs(values) => parse_integer_strings(values),
            Self::Empty => Ok(Vec::new()),
            _ => Err(invalid("DICOM value is not integral")),
        }
    }

    pub fn to_float32(&self) -> Result<f32, Error> {
        first_float(self.to_multi_float32()?)
    }

    pub fn to_float64(&self) -> Result<f64, Error> {
        first_float(self.to_multi_float64()?)
    }

    pub fn to_multi_float32(&self) -> Result<Vec<f32>, Error> {
        match self {
            Self::F32(values) => Ok(values.clone()),
            Self::F64(values) => values.iter().map(|&value| finite_f32(value)).collect(),
            Self::Str(value) => parse_float_strings(std::slice::from_ref(value)),
            Self::Strs(values) => parse_float_strings(values),
            Self::Empty => Ok(Vec::new()),
            _ => self
                .to_multi_int::<i128>()
                .map(|values| values.into_iter().map(|value| value as f32).collect()),
        }
    }

    pub fn to_multi_float64(&self) -> Result<Vec<f64>, Error> {
        match self {
            Self::F32(values) => Ok(values.iter().copied().map(f64::from).collect()),
            Self::F64(values) => Ok(values.clone()),
            Self::Str(value) => parse_float_strings(std::slice::from_ref(value)),
            Self::Strs(values) => parse_float_strings(values),
            Self::Empty => Ok(Vec::new()),
            _ => self
                .to_multi_int::<i128>()
                .map(|values| values.into_iter().map(|value| value as f64).collect()),
        }
    }

    #[must_use]
    pub fn multiplicity(&self) -> u32 {
        u32::try_from(self.len()).unwrap_or(u32::MAX)
    }

    #[must_use]
    pub fn calculate_byte_len(&self) -> usize {
        let raw = match self {
            Self::Empty => 0,
            Self::Str(value) => value.len(),
            Self::Strs(values) => values
                .iter()
                .map(String::len)
                .sum::<usize>()
                .saturating_add(values.len().saturating_sub(1)),
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len().saturating_mul(2),
            Self::I16(values) => values.len().saturating_mul(2),
            Self::U32(values) => values.len().saturating_mul(4),
            Self::I32(values) => values.len().saturating_mul(4),
            Self::F32(values) => values.len().saturating_mul(4),
            Self::U64(values) => values.len().saturating_mul(8),
            Self::I64(values) => values.len().saturating_mul(8),
            Self::F64(values) => values.len().saturating_mul(8),
            Self::Tags(values) => values.len().saturating_mul(4),
        };
        raw.saturating_add(raw & 1)
    }

    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Str(_) => 1,
            Self::Strs(values) => values.len(),
            Self::U8(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::U32(values) => values.len(),
            Self::U64(values) => values.len(),
            Self::I16(values) => values.len(),
            Self::I32(values) => values.len(),
            Self::I64(values) => values.len(),
            Self::F32(values) => values.len(),
            Self::F64(values) => values.len(),
            Self::Tags(values) => values.len(),
        }
    }
}

fn decode_numbers<const N: usize, T>(
    bytes: Vec<u8>,
    big: bool,
    little: fn([u8; N]) -> T,
    big_endian: fn([u8; N]) -> T,
) -> Result<Vec<T>, Error> {
    if !bytes.len().is_multiple_of(N) {
        return Err(invalid(format!(
            "DICOM value length is not a multiple of {N}",
        )));
    }
    let (chunks, remainder) = bytes.as_chunks::<N>();
    debug_assert!(remainder.is_empty());
    Ok(chunks
        .iter()
        .map(|&array| {
            if big {
                big_endian(array)
            } else {
                little(array)
            }
        })
        .collect())
}

fn encode_numbers<T: Copy, const N: usize>(values: &[T], encode: fn(T) -> [u8; N]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(values.len().saturating_mul(N));
    for &value in values {
        bytes.extend_from_slice(&encode(value));
    }
    bytes
}

fn convert_unsigned<T>(values: impl Iterator<Item = u128>) -> Result<Vec<T>, Error>
where
    T: TryFrom<i128>,
{
    values
        .map(|value| {
            i128::try_from(value)
                .ok()
                .and_then(|value| T::try_from(value).ok())
                .ok_or_else(|| invalid("DICOM integer is out of range"))
        })
        .collect()
}

fn convert_signed<T>(values: impl Iterator<Item = i128>) -> Result<Vec<T>, Error>
where
    T: TryFrom<i128>,
{
    values
        .map(|value| T::try_from(value).map_err(|_| invalid("DICOM integer is out of range")))
        .collect()
}

fn parse_integer_strings<T>(values: &[String]) -> Result<Vec<T>, Error>
where
    T: TryFrom<i128>,
{
    values
        .iter()
        .map(|value| {
            value
                .trim_matches([' ', '\0'])
                .parse::<i128>()
                .map_err(|_| invalid("DICOM text is not a valid integer"))
                .and_then(|value| {
                    T::try_from(value).map_err(|_| invalid("DICOM integer is out of range"))
                })
        })
        .collect()
}

fn parse_float_strings<T>(values: &[String]) -> Result<Vec<T>, Error>
where
    T: std::str::FromStr,
{
    values
        .iter()
        .map(|value| {
            value
                .trim_matches([' ', '\0'])
                .parse()
                .map_err(|_| invalid("DICOM text is not a valid number"))
        })
        .collect()
}

fn first_float<T>(values: Vec<T>) -> Result<T, Error> {
    values
        .into_iter()
        .next()
        .ok_or_else(|| invalid("DICOM value is empty"))
}

fn display_values<T: std::fmt::Display>(values: &[T]) -> Vec<String> {
    values.iter().map(ToString::to_string).collect()
}

fn join_display<T: std::fmt::Display>(values: &[T]) -> String {
    display_values(values).join("\\")
}

fn finite_f32(value: f64) -> Result<f32, Error> {
    let converted = value as f32;
    if value.is_finite() && !converted.is_finite() {
        Err(invalid("DICOM number does not fit f32"))
    } else {
        Ok(converted)
    }
}

macro_rules! impl_from_scalar {
    ($variant:ident, $type:ty) => {
        impl From<$type> for PrimitiveValue {
            fn from(value: $type) -> Self {
                Self::$variant(vec![value])
            }
        }
        impl From<Vec<$type>> for PrimitiveValue {
            fn from(value: Vec<$type>) -> Self {
                Self::$variant(value)
            }
        }
        impl<const N: usize> From<[$type; N]> for PrimitiveValue {
            fn from(value: [$type; N]) -> Self {
                Self::$variant(value.into())
            }
        }
    };
}
impl_from_scalar!(U8, u8);
impl_from_scalar!(U16, u16);
impl_from_scalar!(U32, u32);
impl_from_scalar!(U64, u64);
impl_from_scalar!(I16, i16);
impl_from_scalar!(I32, i32);
impl_from_scalar!(I64, i64);
impl_from_scalar!(F32, f32);
impl_from_scalar!(F64, f64);

impl From<String> for PrimitiveValue {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}
impl From<&str> for PrimitiveValue {
    fn from(value: &str) -> Self {
        Self::Str(value.to_owned())
    }
}
impl From<Vec<String>> for PrimitiveValue {
    fn from(value: Vec<String>) -> Self {
        Self::Strs(value)
    }
}
impl From<Tag> for PrimitiveValue {
    fn from(value: Tag) -> Self {
        Self::Tags(vec![value])
    }
}
impl From<Vec<Tag>> for PrimitiveValue {
    fn from(value: Vec<Tag>) -> Self {
        Self::Tags(value)
    }
}
impl<const N: usize> From<[Tag; N]> for PrimitiveValue {
    fn from(value: [Tag; N]) -> Self {
        Self::Tags(value.into())
    }
}
