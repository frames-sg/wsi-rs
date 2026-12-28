use std::borrow::Cow;
use std::io::Write;

use crate::error::invalid;
use crate::{
    dictionary_vrs, tags, CharacterSet, Dataset, Element, Encoding, Error, FileMeta, Length,
    PixelSequence, PrimitiveValue, Sequence, Tag, Value, Vr,
};

const ITEM: Tag = Tag(0xFFFE, 0xE000);
const ITEM_DELIMITATION: Tag = Tag(0xFFFE, 0xE00D);
const SEQUENCE_DELIMITATION: Tag = Tag(0xFFFE, 0xE0DD);
const MAX_SEQUENCE_DEPTH: usize = 64;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Validation {
    Canonical,
    Structural,
}

struct EncodedPrimitive<'a> {
    bytes: Cow<'a, [u8]>,
    encoded_len: usize,
}

pub(crate) struct PreparedDataset<'a> {
    dataset: &'a Dataset,
    encoding: Encoding,
    validation: Validation,
}

pub(crate) fn prepare_dataset(
    dataset: &Dataset,
    encoding: Encoding,
    structural: bool,
) -> Result<PreparedDataset<'_>, Error> {
    let validation = if structural {
        Validation::Structural
    } else {
        Validation::Canonical
    };
    measure_dataset(dataset, encoding, CharacterSet::default(), validation, 0)?;
    Ok(PreparedDataset {
        dataset,
        encoding,
        validation,
    })
}

impl PreparedDataset<'_> {
    pub(crate) fn write_to(&self, output: &mut impl Write) -> Result<(), Error> {
        write_dataset_inner(
            output,
            self.dataset,
            self.encoding,
            CharacterSet::default(),
            self.validation,
            0,
        )
    }
}

/// Writes a binary-canonical data set using Explicit VR Little Endian.
///
/// Dictionary VRs, representation widths, containers, UIDs, and character
/// encoding are checked. IOD requirements and each VR's lexical grammar are
/// validated by higher-level conformance code.
pub fn write_dataset(output: &mut impl Write, dataset: &Dataset) -> Result<(), Error> {
    write_dataset_with_encoding(output, dataset, Encoding::ExplicitLittle)
}

/// Writes a binary-canonical data set in one of the three native DICOM encodings.
///
/// The complete data set is validated before the first byte is written.
pub fn write_dataset_with_encoding(
    output: &mut impl Write,
    dataset: &Dataset,
    encoding: Encoding,
) -> Result<(), Error> {
    prepare_dataset(dataset, encoding, false)?.write_to(output)
}

/// Writes a representable data set without dictionary, UID, or repertoire validation.
///
/// This is intended for negative fixtures. Declared Element lengths are preserved.
pub fn write_dataset_structural(
    output: &mut impl Write,
    dataset: &Dataset,
    encoding: Encoding,
) -> Result<(), Error> {
    prepare_dataset(dataset, encoding, true)?.write_to(output)
}

/// Writes a Part 10 preamble and the supplied File Meta Information.
pub fn write_meta(output: &mut impl Write, meta: &FileMeta) -> Result<(), Error> {
    for (name, uid) in [
        (
            "Media Storage SOP Class UID",
            meta.media_storage_sop_class_uid.as_str(),
        ),
        (
            "Media Storage SOP Instance UID",
            meta.media_storage_sop_instance_uid.as_str(),
        ),
        ("Transfer Syntax UID", meta.transfer_syntax_uid.as_str()),
        (
            "Implementation Class UID",
            meta.implementation_class_uid.as_str(),
        ),
    ] {
        validate_uid(uid).map_err(|_| invalid(format!("{name} is not a valid DICOM UID")))?;
    }
    if !crate::is_transfer_syntax(&meta.transfer_syntax_uid) {
        return Err(invalid(format!(
            "unsupported output transfer syntax {}",
            meta.transfer_syntax_uid
        )));
    }
    for (name, value) in [
        (
            "Implementation Version Name",
            meta.implementation_version_name.as_deref(),
        ),
        (
            "Source Application Entity Title",
            meta.source_application_entity_title.as_deref(),
        ),
    ] {
        if value.is_some_and(|value| value.len() > 16 || !value.is_ascii()) {
            return Err(invalid(format!(
                "DICOM {name} exceeds its 16-byte default-repertoire limit"
            )));
        }
    }
    for (name, value) in [
        (
            "Implementation Version Name",
            meta.implementation_version_name.as_deref(),
        ),
        (
            "Source Application Entity Title",
            meta.source_application_entity_title.as_deref(),
        ),
    ] {
        if value.is_some_and(|value| value.len() > 16 || !value.is_ascii()) {
            return Err(invalid(format!(
                "DICOM {name} exceeds its 16-byte default-repertoire limit"
            )));
        }
    }

    let mut group = Vec::new();
    write_primitive_element(
        &mut group,
        tags::FILE_META_INFORMATION_VERSION,
        Vr::OB,
        &meta.information_version,
    )?;
    write_primitive_element(
        &mut group,
        tags::MEDIA_STORAGE_SOP_CLASS_UID,
        Vr::UI,
        meta.media_storage_sop_class_uid.as_bytes(),
    )?;
    write_primitive_element(
        &mut group,
        tags::MEDIA_STORAGE_SOP_INSTANCE_UID,
        Vr::UI,
        meta.media_storage_sop_instance_uid.as_bytes(),
    )?;
    write_primitive_element(
        &mut group,
        tags::TRANSFER_SYNTAX_UID,
        Vr::UI,
        meta.transfer_syntax_uid.as_bytes(),
    )?;
    write_primitive_element(
        &mut group,
        tags::IMPLEMENTATION_CLASS_UID,
        Vr::UI,
        meta.implementation_class_uid.as_bytes(),
    )?;
    if let Some(name) = &meta.implementation_version_name {
        write_primitive_element(
            &mut group,
            tags::IMPLEMENTATION_VERSION_NAME,
            Vr::SH,
            name.as_bytes(),
        )?;
    }
    if let Some(title) = &meta.source_application_entity_title {
        write_primitive_element(
            &mut group,
            tags::SOURCE_APPLICATION_ENTITY_TITLE,
            Vr::AE,
            title.as_bytes(),
        )?;
    }
    let group_len = u32::try_from(group.len())
        .map_err(|_| invalid("DICOM File Meta Information exceeds u32"))?;

    output.write_all(&[0; 128])?;
    output.write_all(b"DICM")?;
    write_primitive_element(
        output,
        tags::FILE_META_INFORMATION_GROUP_LENGTH,
        Vr::UL,
        &group_len.to_le_bytes(),
    )?;
    output.write_all(&group)?;
    Ok(())
}

/// Writes a Part 10 preamble and minimal File Meta Information.
///
/// The transfer syntax must describe an Explicit VR Little Endian data set.
pub fn write_file_meta(
    output: &mut impl Write,
    sop_class_uid: &str,
    sop_instance_uid: &str,
    transfer_syntax_uid: &str,
    implementation_class_uid: &str,
) -> Result<(), Error> {
    if Encoding::from_transfer_syntax(transfer_syntax_uid) != Some(Encoding::ExplicitLittle) {
        return Err(invalid(format!(
            "unsupported output transfer syntax {transfer_syntax_uid}"
        )));
    }
    write_meta(
        output,
        &FileMeta {
            information_version: [0, 1],
            media_storage_sop_class_uid: sop_class_uid.to_owned(),
            media_storage_sop_instance_uid: sop_instance_uid.to_owned(),
            transfer_syntax_uid: transfer_syntax_uid.to_owned(),
            implementation_class_uid: implementation_class_uid.to_owned(),
            implementation_version_name: None,
            source_application_entity_title: None,
        },
    )
}

/// Writes one canonical primitive element using Explicit VR Little Endian.
///
/// The supplied bytes are already encoded for the Element character set.
pub fn write_primitive_element(
    output: &mut impl Write,
    tag: Tag,
    vr: Vr,
    bytes: &[u8],
) -> Result<(), Error> {
    validate_raw_primitive(tag, vr, bytes)?;
    let encoded_len = padded_len(bytes.len())?;
    check_length(vr, encoded_len, Encoding::ExplicitLittle)?;
    write_element_header(
        output,
        tag,
        vr,
        Length(u32::try_from(encoded_len).map_err(|_| invalid("DICOM value exceeds u32"))?),
        Encoding::ExplicitLittle,
    )?;
    write_value_and_padding(output, vr, bytes, encoded_len)
}

/// Writes one typed primitive Element using the supplied character set.
pub fn write_primitive_value(
    output: &mut impl Write,
    tag: Tag,
    vr: Vr,
    value: &PrimitiveValue,
    encoding: Encoding,
    charset: &CharacterSet,
) -> Result<(), Error> {
    let encoded = encode_primitive(tag, vr, value, encoding, charset, Validation::Canonical)?;
    write_element_header(
        output,
        tag,
        vr,
        Length(u32::try_from(encoded.encoded_len).expect("validated value length")),
        encoding,
    )?;
    write_value_and_padding(output, vr, &encoded.bytes, encoded.encoded_len)
}

fn write_dataset_inner(
    output: &mut impl Write,
    dataset: &Dataset,
    encoding: Encoding,
    inherited: CharacterSet,
    validation: Validation,
    depth: usize,
) -> Result<(), Error> {
    let charset = data_set_charset(dataset, inherited, validation)?;
    for element in dataset {
        match element.value() {
            Value::Primitive(value) => {
                let encoded = encode_primitive(
                    element.tag(),
                    element.vr(),
                    value,
                    encoding,
                    &charset,
                    validation,
                )?;
                let length = primitive_header_length(element, &encoded, validation)?;
                write_element_header(output, element.tag(), element.vr(), length, encoding)?;
                write_value_and_padding(output, element.vr(), &encoded.bytes, encoded.encoded_len)?;
            }
            Value::Sequence(sequence) => {
                write_sequence(
                    output, element, sequence, encoding, charset, validation, depth,
                )?;
            }
            Value::PixelSequence(pixels) => {
                write_pixel_sequence(output, element, pixels, encoding, validation)?;
            }
        }
    }
    Ok(())
}

fn write_sequence(
    output: &mut impl Write,
    element: &Element,
    sequence: &Sequence,
    encoding: Encoding,
    charset: CharacterSet,
    validation: Validation,
    depth: usize,
) -> Result<(), Error> {
    let measured = measure_sequence(sequence, encoding, charset, validation, depth + 1)?;
    let length = container_header_length(element, measured, validation)?;
    write_element_header(output, element.tag(), element.vr(), length, encoding)?;
    for item in sequence.items() {
        write_item_header(output, ITEM, Length::UNDEFINED, encoding)?;
        write_dataset_inner(output, item, encoding, charset, validation, depth + 1)?;
        write_item_header(output, ITEM_DELIMITATION, Length(0), encoding)?;
    }
    if length == Length::UNDEFINED {
        write_item_header(output, SEQUENCE_DELIMITATION, Length(0), encoding)?;
    }
    Ok(())
}

fn write_pixel_sequence(
    output: &mut impl Write,
    element: &Element,
    pixels: &PixelSequence,
    encoding: Encoding,
    validation: Validation,
) -> Result<(), Error> {
    if encoding == Encoding::ExplicitBig {
        return Err(invalid(
            "encapsulated Pixel Data cannot use Explicit VR Big Endian",
        ));
    }
    if validation == Validation::Canonical {
        validate_vr(element.tag(), element.vr())?;
        if element.length() != Length::UNDEFINED {
            return Err(invalid(
                "encapsulated Pixel Data must have undefined length",
            ));
        }
    }
    write_element_header(
        output,
        element.tag(),
        element.vr(),
        Length::UNDEFINED,
        encoding,
    )?;
    let offset_bytes = pixels
        .offset_table()
        .len()
        .checked_mul(4)
        .and_then(|length| u32::try_from(length).ok())
        .ok_or_else(|| invalid("DICOM Basic Offset Table exceeds u32"))?;
    write_item_header(output, ITEM, Length(offset_bytes), encoding)?;
    for offset in pixels.offset_table() {
        output.write_all(&offset.to_le_bytes())?;
    }
    for fragment in pixels.fragments() {
        let encoded_len = u32::try_from(padded_len(fragment.len())?)
            .map_err(|_| invalid("DICOM Fragment exceeds u32"))?;
        write_item_header(output, ITEM, Length(encoded_len), encoding)?;
        output.write_all(fragment)?;
        if fragment.len() & 1 != 0 {
            output.write_all(&[0])?;
        }
    }
    write_item_header(output, SEQUENCE_DELIMITATION, Length(0), encoding)
}

fn measure_dataset(
    dataset: &Dataset,
    encoding: Encoding,
    inherited: CharacterSet,
    validation: Validation,
    depth: usize,
) -> Result<u64, Error> {
    if depth > MAX_SEQUENCE_DEPTH {
        return Err(invalid(format!(
            "DICOM Sequence nesting exceeds {MAX_SEQUENCE_DEPTH} levels"
        )));
    }
    let charset = data_set_charset(dataset, inherited, validation)?;
    let mut length = 0u64;
    for element in dataset {
        if validation == Validation::Canonical && element.tag().0 == 0x0002 {
            return Err(invalid("File Meta Information cannot appear in a data set"));
        }
        if validation == Validation::Canonical && element.tag().0 == 0xFFFE {
            return Err(invalid(format!(
                "container tag {} cannot be a data element",
                element.tag()
            )));
        }
        let element_length = match element.value() {
            Value::Primitive(value) => {
                let encoded = encode_primitive(
                    element.tag(),
                    element.vr(),
                    value,
                    encoding,
                    &charset,
                    validation,
                )?;
                let header_length = primitive_header_length(element, &encoded, validation)?;
                measure_element_header(element.vr(), header_length, encoding)?
                    .checked_add(encoded.encoded_len as u64)
                    .ok_or_else(|| invalid("DICOM data set length overflows"))?
            }
            Value::Sequence(sequence) => {
                if validation == Validation::Canonical {
                    validate_vr(element.tag(), Vr::SQ)?;
                    if element.vr() != Vr::SQ {
                        return Err(invalid("DICOM Sequence element must use VR SQ"));
                    }
                    if element.length() != sequence.length() {
                        return Err(invalid("DICOM Sequence element and value lengths disagree"));
                    }
                }
                let measured =
                    measure_sequence(sequence, encoding, charset, validation, depth + 1)?;
                let header_length = container_header_length(element, measured, validation)?;
                let with_value = measure_element_header(element.vr(), header_length, encoding)?
                    .checked_add(measured)
                    .ok_or_else(|| invalid("DICOM Sequence length overflows"))?;
                if header_length == Length::UNDEFINED {
                    with_value
                        .checked_add(8)
                        .ok_or_else(|| invalid("DICOM Sequence length overflows"))?
                } else {
                    with_value
                }
            }
            Value::PixelSequence(pixels) => {
                if encoding == Encoding::ExplicitBig {
                    return Err(invalid(
                        "encapsulated Pixel Data cannot use Explicit VR Big Endian",
                    ));
                }
                if validation == Validation::Canonical {
                    validate_vr(element.tag(), element.vr())?;
                    if element.length() != Length::UNDEFINED {
                        return Err(invalid(
                            "encapsulated Pixel Data must have undefined length",
                        ));
                    }
                }
                measure_element_header(element.vr(), Length::UNDEFINED, encoding)?
                    .checked_add(measure_pixel_sequence(pixels)?)
                    .ok_or_else(|| invalid("DICOM Pixel Data length overflows"))?
            }
        };
        length = length
            .checked_add(element_length)
            .ok_or_else(|| invalid("DICOM data set length overflows"))?;
    }
    Ok(length)
}

fn measure_sequence(
    sequence: &Sequence,
    encoding: Encoding,
    charset: CharacterSet,
    validation: Validation,
    depth: usize,
) -> Result<u64, Error> {
    let mut length = 0u64;
    for item in sequence.items() {
        let item_length = measure_dataset(item, encoding, charset, validation, depth)?;
        length = length
            .checked_add(8)
            .and_then(|value| value.checked_add(item_length))
            .and_then(|value| value.checked_add(8))
            .ok_or_else(|| invalid("DICOM Sequence length overflows"))?;
    }
    u32::try_from(length).map_err(|_| invalid("DICOM Sequence exceeds u32"))?;
    Ok(length)
}

fn measure_pixel_sequence(pixels: &PixelSequence) -> Result<u64, Error> {
    let offsets = pixels
        .offset_table()
        .len()
        .checked_mul(4)
        .ok_or_else(|| invalid("DICOM Basic Offset Table length overflows"))?;
    u32::try_from(offsets).map_err(|_| invalid("DICOM Basic Offset Table exceeds u32"))?;
    let mut length = 8u64
        .checked_add(offsets as u64)
        .ok_or_else(|| invalid("DICOM Pixel Data length overflows"))?;
    for fragment in pixels.fragments() {
        let padded = padded_len(fragment.len())?;
        u32::try_from(padded).map_err(|_| invalid("DICOM Fragment exceeds u32"))?;
        length = length
            .checked_add(8)
            .and_then(|value| value.checked_add(padded as u64))
            .ok_or_else(|| invalid("DICOM Pixel Data length overflows"))?;
    }
    length
        .checked_add(8)
        .ok_or_else(|| invalid("DICOM Pixel Data length overflows"))
}

fn data_set_charset(
    dataset: &Dataset,
    inherited: CharacterSet,
    validation: Validation,
) -> Result<CharacterSet, Error> {
    if validation == Validation::Structural {
        return Ok(inherited);
    }
    let Some(element) = dataset.get(tags::SPECIFIC_CHARACTER_SET) else {
        return Ok(inherited);
    };
    let Value::Primitive(value) = element.value() else {
        return Err(invalid(
            "Specific Character Set must be a primitive Code String",
        ));
    };
    if validation == Validation::Canonical && element.vr() != Vr::CS {
        return Err(invalid(
            "Specific Character Set must be a Code String value",
        ));
    }
    CharacterSet::from_bytes(&value.to_bytes()?)
}

fn encode_primitive<'a>(
    tag: Tag,
    vr: Vr,
    value: &'a PrimitiveValue,
    encoding: Encoding,
    charset: &CharacterSet,
    validation: Validation,
) -> Result<EncodedPrimitive<'a>, Error> {
    if validation == Validation::Canonical {
        validate_vr(tag, vr)?;
        validate_primitive_kind(vr, value)?;
    }
    let mut bytes = if vr.is_text() {
        if validation == Validation::Canonical {
            let text = text_primitive(vr, value)?;
            if vr.uses_specific_character_set() {
                Cow::Owned(charset.encode(&text)?)
            } else {
                if !text.is_ascii() {
                    return Err(invalid(format!(
                        "DICOM {vr} value is restricted to the default character repertoire"
                    )));
                }
                Cow::Owned(text.as_bytes().to_vec())
            }
        } else {
            value.to_bytes()?
        }
    } else {
        value.to_bytes()?
    };
    if validation == Validation::Canonical && vr == Vr::UI {
        let text = std::str::from_utf8(&bytes)
            .map_err(|_| invalid("DICOM UI value is not valid UTF-8"))?;
        if !text.is_empty() {
            for uid in text.split('\\') {
                validate_uid(uid)?;
            }
        }
    }
    if encoding == Encoding::ExplicitBig {
        swap_primitive_byte_order(vr, bytes.to_mut())?;
    }
    let encoded_len = padded_len(bytes.len())?;
    check_length(vr, encoded_len, encoding)?;
    Ok(EncodedPrimitive { bytes, encoded_len })
}

fn validate_primitive_kind(vr: Vr, value: &PrimitiveValue) -> Result<(), Error> {
    let valid = matches!(value, PrimitiveValue::Empty)
        || match vr {
            Vr::IS => is_integer_primitive(value),
            Vr::DS => {
                is_integer_primitive(value)
                    || matches!(value, PrimitiveValue::F32(_) | PrimitiveValue::F64(_))
            }
            vr if vr.is_text() => matches!(value, PrimitiveValue::Str(_) | PrimitiveValue::Strs(_)),
            Vr::OB | Vr::UN => matches!(value, PrimitiveValue::U8(_)),
            Vr::OW => matches!(value, PrimitiveValue::U8(_) | PrimitiveValue::U16(_)),
            Vr::US => matches!(value, PrimitiveValue::U16(_)),
            Vr::SS => matches!(value, PrimitiveValue::I16(_)),
            Vr::UL | Vr::OL => matches!(value, PrimitiveValue::U32(_)),
            Vr::SL => matches!(value, PrimitiveValue::I32(_)),
            Vr::UV | Vr::OV => matches!(value, PrimitiveValue::U64(_)),
            Vr::SV => matches!(value, PrimitiveValue::I64(_)),
            Vr::FL | Vr::OF => matches!(value, PrimitiveValue::F32(_)),
            Vr::FD | Vr::OD => matches!(value, PrimitiveValue::F64(_)),
            Vr::AT => matches!(value, PrimitiveValue::Tags(_)),
            Vr::SQ => false,
            _ => matches!(value, PrimitiveValue::U8(_)),
        };
    valid.then_some(()).ok_or_else(|| {
        invalid(format!(
            "DICOM {vr} value has an incompatible primitive type"
        ))
    })
}

fn is_integer_primitive(value: &PrimitiveValue) -> bool {
    matches!(
        value,
        PrimitiveValue::Str(_)
            | PrimitiveValue::Strs(_)
            | PrimitiveValue::U8(_)
            | PrimitiveValue::U16(_)
            | PrimitiveValue::U32(_)
            | PrimitiveValue::U64(_)
            | PrimitiveValue::I16(_)
            | PrimitiveValue::I32(_)
            | PrimitiveValue::I64(_)
    )
}

fn text_primitive<'a>(vr: Vr, value: &'a PrimitiveValue) -> Result<Cow<'a, str>, Error> {
    match (vr, value) {
        (Vr::IS, PrimitiveValue::U8(values)) => integer_text(values),
        (Vr::IS, PrimitiveValue::U16(values)) => integer_text(values),
        (Vr::IS, PrimitiveValue::U32(values)) => integer_text(values),
        (Vr::IS, PrimitiveValue::U64(values)) => integer_text(values),
        (Vr::IS, PrimitiveValue::I16(values)) => integer_text(values),
        (Vr::IS, PrimitiveValue::I32(values)) => integer_text(values),
        (Vr::IS, PrimitiveValue::I64(values)) => integer_text(values),
        (Vr::DS, PrimitiveValue::U8(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::U16(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::U32(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::U64(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::I16(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::I32(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::I64(values)) => decimal_integer_text(values),
        (Vr::DS, PrimitiveValue::F32(values)) => {
            decimal_float_text(values.iter().copied().map(f64::from))
        }
        (Vr::DS, PrimitiveValue::F64(values)) => decimal_float_text(values.iter().copied()),
        _ => value.to_str(),
    }
}

fn integer_text<T: std::fmt::Display>(values: &[T]) -> Result<Cow<'static, str>, Error> {
    let text = join_display(values);
    if text.split('\\').any(|value| value.len() > 12) {
        return Err(invalid("DICOM IS value exceeds 12 bytes"));
    }
    Ok(Cow::Owned(text))
}

fn decimal_integer_text<T: std::fmt::Display>(values: &[T]) -> Result<Cow<'static, str>, Error> {
    let text = join_display(values);
    if text.split('\\').any(|value| value.len() > 16) {
        return Err(invalid("DICOM DS value exceeds 16 bytes"));
    }
    Ok(Cow::Owned(text))
}

fn decimal_float_text(values: impl Iterator<Item = f64>) -> Result<Cow<'static, str>, Error> {
    let values = values.map(format_decimal).collect::<Result<Vec<_>, _>>()?;
    Ok(Cow::Owned(values.join("\\")))
}

fn format_decimal(value: f64) -> Result<String, Error> {
    if !value.is_finite() {
        return Err(invalid("DICOM DS value must be finite"));
    }
    let shortest = value.to_string();
    if shortest.len() <= 16 {
        return Ok(shortest);
    }
    for precision in (0..=9).rev() {
        let mut candidate = format!("{value:.precision$e}");
        if let Some(index) = candidate.find('e') {
            let exponent = candidate.split_off(index).replace("e+", "e");
            while candidate.ends_with('0') {
                candidate.pop();
            }
            if candidate.ends_with('.') {
                candidate.pop();
            }
            candidate.push_str(&exponent);
        }
        if candidate.len() <= 16 {
            return Ok(candidate);
        }
    }
    Err(invalid("DICOM DS value cannot be represented in 16 bytes"))
}

fn join_display<T: std::fmt::Display>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\\")
}

fn validate_raw_primitive(tag: Tag, vr: Vr, bytes: &[u8]) -> Result<(), Error> {
    validate_vr(tag, vr)?;
    if vr == Vr::SQ {
        return Err(invalid("DICOM SQ must be represented as Sequence items"));
    }
    if tag.0 == 0xFFFE {
        return Err(invalid(format!(
            "container tag {tag} cannot hold a primitive value"
        )));
    }
    if let Some(width) = vr.fixed_width() {
        if !bytes.len().is_multiple_of(width as usize) {
            return Err(invalid(format!(
                "DICOM {vr} value length {} is not a multiple of {width}",
                bytes.len()
            )));
        }
    }
    if vr.is_text() {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| invalid(format!("DICOM {vr} value is not valid UTF-8")))?;
        if text
            .chars()
            .any(|character| matches!(character, '\0' | '\u{1B}'))
        {
            return Err(invalid(format!(
                "DICOM {vr} value contains an unsupported control"
            )));
        }
        if !vr.uses_specific_character_set() && !text.is_ascii() {
            return Err(invalid(format!(
                "DICOM {vr} value is restricted to the default character repertoire"
            )));
        }
        if vr == Vr::UI && !text.is_empty() {
            for uid in text.split('\\') {
                validate_uid(uid)?;
            }
        }
    }
    Ok(())
}

fn validate_vr(tag: Tag, vr: Vr) -> Result<(), Error> {
    let expected = dictionary_vrs(tag);
    if !expected.is_empty() && !expected.contains(&vr) {
        return Err(invalid(format!("DICOM element {tag} cannot use VR {vr}")));
    }
    Ok(())
}

fn primitive_header_length(
    element: &Element,
    encoded: &EncodedPrimitive<'_>,
    validation: Validation,
) -> Result<Length, Error> {
    if validation == Validation::Structural {
        return Ok(element.length());
    }
    Ok(Length(
        u32::try_from(encoded.encoded_len).map_err(|_| invalid("DICOM value exceeds u32"))?,
    ))
}

fn container_header_length(
    element: &Element,
    measured: u64,
    validation: Validation,
) -> Result<Length, Error> {
    if validation == Validation::Structural {
        return Ok(element.length());
    }
    if element.length() == Length::UNDEFINED {
        Ok(Length::UNDEFINED)
    } else {
        Ok(Length(
            u32::try_from(measured).map_err(|_| invalid("DICOM Sequence exceeds u32"))?,
        ))
    }
}

fn write_element_header(
    output: &mut impl Write,
    tag: Tag,
    vr: Vr,
    length: Length,
    encoding: Encoding,
) -> Result<(), Error> {
    write_tag(output, tag, encoding)?;
    match encoding {
        Encoding::ImplicitLittle => write_u32(output, length.0, encoding),
        Encoding::ExplicitLittle | Encoding::ExplicitBig => {
            output.write_all(&vr.to_bytes())?;
            if vr.uses_long_length() {
                output.write_all(&[0, 0])?;
                write_u32(output, length.0, encoding)
            } else {
                let length = length
                    .get()
                    .ok_or_else(|| invalid(format!("DICOM {vr} cannot have undefined length")))?;
                let length = u16::try_from(length)
                    .map_err(|_| invalid(format!("DICOM {vr} value exceeds u16")))?;
                write_u16(output, length, encoding)
            }
        }
    }
}

fn measure_element_header(vr: Vr, length: Length, encoding: Encoding) -> Result<u64, Error> {
    match encoding {
        Encoding::ImplicitLittle => Ok(8),
        Encoding::ExplicitLittle | Encoding::ExplicitBig if vr.uses_long_length() => Ok(12),
        Encoding::ExplicitLittle | Encoding::ExplicitBig => {
            let length = length
                .get()
                .ok_or_else(|| invalid(format!("DICOM {vr} cannot have undefined length")))?;
            u16::try_from(length).map_err(|_| invalid(format!("DICOM {vr} value exceeds u16")))?;
            Ok(8)
        }
    }
}

fn swap_primitive_byte_order(vr: Vr, bytes: &mut [u8]) -> Result<(), Error> {
    let Some(width) = vr.fixed_width() else {
        return Ok(());
    };
    let width = if vr == Vr::AT { 2 } else { width as usize };
    if !bytes.len().is_multiple_of(width) {
        return Err(invalid(format!(
            "DICOM {vr} value length {} is not a multiple of {width}",
            bytes.len()
        )));
    }
    for value in bytes.chunks_exact_mut(width) {
        value.reverse();
    }
    Ok(())
}

fn check_length(vr: Vr, encoded_len: usize, encoding: Encoding) -> Result<(), Error> {
    if encoding == Encoding::ImplicitLittle || vr.uses_long_length() {
        u32::try_from(encoded_len).map_err(|_| invalid(format!("DICOM {vr} value exceeds u32")))?;
    } else {
        u16::try_from(encoded_len).map_err(|_| invalid(format!("DICOM {vr} value exceeds u16")))?;
    }
    Ok(())
}

fn padded_len(length: usize) -> Result<usize, Error> {
    length
        .checked_add(length & 1)
        .ok_or_else(|| invalid("DICOM value length overflows"))
}

fn write_value_and_padding(
    output: &mut impl Write,
    vr: Vr,
    bytes: &[u8],
    encoded_len: usize,
) -> Result<(), Error> {
    output.write_all(bytes)?;
    if encoded_len != bytes.len() {
        output.write_all(&[padding(vr)])?;
    }
    Ok(())
}

fn padding(vr: Vr) -> u8 {
    if vr == Vr::UI {
        0
    } else if vr.is_text() {
        b' '
    } else {
        0
    }
}

fn validate_uid(uid: &str) -> Result<(), Error> {
    if uid.is_empty()
        || uid.len() > 64
        || uid.starts_with('.')
        || uid.ends_with('.')
        || uid.split('.').any(|part| {
            part.is_empty()
                || !part.bytes().all(|byte| byte.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
        })
    {
        return Err(invalid("invalid DICOM UID"));
    }
    Ok(())
}

fn write_tag(output: &mut impl Write, tag: Tag, encoding: Encoding) -> Result<(), Error> {
    let (group, element) = match encoding {
        Encoding::ExplicitBig => (tag.0.to_be_bytes(), tag.1.to_be_bytes()),
        Encoding::ExplicitLittle | Encoding::ImplicitLittle => {
            (tag.0.to_le_bytes(), tag.1.to_le_bytes())
        }
    };
    output.write_all(&group)?;
    output.write_all(&element)?;
    Ok(())
}

fn write_item_header(
    output: &mut impl Write,
    tag: Tag,
    length: Length,
    encoding: Encoding,
) -> Result<(), Error> {
    write_tag(output, tag, encoding)?;
    write_u32(output, length.0, encoding)
}

fn write_u16(output: &mut impl Write, value: u16, encoding: Encoding) -> Result<(), Error> {
    let bytes = if encoding == Encoding::ExplicitBig {
        value.to_be_bytes()
    } else {
        value.to_le_bytes()
    };
    output.write_all(&bytes)?;
    Ok(())
}

fn write_u32(output: &mut impl Write, value: u32, encoding: Encoding) -> Result<(), Error> {
    let bytes = if encoding == Encoding::ExplicitBig {
        value.to_be_bytes()
    } else {
        value.to_le_bytes()
    };
    output.write_all(&bytes)?;
    Ok(())
}
