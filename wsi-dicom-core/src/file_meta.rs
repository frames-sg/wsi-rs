use std::io::{Read, Seek, SeekFrom};

use crate::tags::{
    FILE_META_INFORMATION_GROUP_LENGTH, MEDIA_STORAGE_SOP_CLASS_UID, TRANSFER_SYNTAX_UID,
};
use crate::{Error, ExplicitHeader, HeaderError, Vr};
use Error::InvalidData;

const MAX_FILE_META_BYTES: u32 = 1024 * 1024;
const MAX_FILE_META_ELEMENTS: usize = 128;
const MAX_UID_BYTES: usize = 128;

/// Identifiers from the File Meta Information needed to interpret a data set.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileMeta {
    pub information_version: [u8; 2],
    pub media_storage_sop_instance_uid: String,
    pub implementation_class_uid: String,
    pub implementation_version_name: Option<String>,
    pub source_application_entity_title: Option<String>,
    /// The SOP Class UID declared by File Meta Information, or empty when absent.
    pub media_storage_sop_class_uid: String,
    /// The Transfer Syntax UID used to encode the following data set.
    pub transfer_syntax_uid: String,
}

/// Where to look for the Part 10 prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Preamble {
    /// Accept the DICM prefix at byte 0 or 128.
    Auto,
    /// Require the DICM prefix at byte 128.
    Required,
}

/// Returns just the Transfer Syntax UID from [`read_file_meta`].
pub fn read_transfer_syntax(
    reader: &mut (impl Read + Seek),
    preamble: Preamble,
) -> Result<String, Error> {
    read_file_meta(reader, preamble).map(|meta| meta.transfer_syntax_uid)
}

/// Reads File Meta Information from the start of a Part 10 file, leaving the
/// reader at the first data set byte. The group after its Group Length element
/// is limited to 1 MiB and 128 elements.
pub fn read_file_meta(
    reader: &mut (impl Read + Seek),
    preamble: Preamble,
) -> Result<FileMeta, Error> {
    let mut magic = [0; 4];
    if preamble == Preamble::Auto {
        reader.seek(SeekFrom::Start(0))?;
        read_exact(reader, &mut magic, "DICOM magic code")?;
    }
    if &magic != b"DICM" {
        reader.seek(SeekFrom::Start(128))?;
        read_exact(reader, &mut magic, "DICOM magic code")?;
    }
    if &magic != b"DICM" {
        return Err(InvalidData("missing DICOM file magic code".into()));
    }

    let first = read_prefix(reader)?;
    if first.tag() != FILE_META_INFORMATION_GROUP_LENGTH
        || first.vr() != Vr::UL
        || first.short_len() != Some(4)
    {
        return Err(InvalidData(
            "invalid File Meta Information Group Length element".into(),
        ));
    }
    let group_length = read_u32(reader)?;
    if group_length > MAX_FILE_META_BYTES {
        return Err(InvalidData(format!(
            "DICOM file meta group is {group_length} bytes, exceeding the {MAX_FILE_META_BYTES}-byte limit"
        )));
    }

    let mut remaining = group_length;
    let mut information_version = [0, 1];
    let mut instance = None;
    let mut implementation = None;
    let mut version_name = None;
    let mut source_ae = None;
    let mut media_storage_sop_class_uid = None;
    let mut transfer_syntax_uid = None;
    let mut elements = 0;
    while remaining > 0 {
        elements += 1;
        if elements > MAX_FILE_META_ELEMENTS {
            return Err(InvalidData(format!(
                "DICOM file meta group exceeds the {MAX_FILE_META_ELEMENTS}-element limit"
            )));
        }
        remaining = remaining.checked_sub(8).ok_or_else(header_boundary)?;
        let header = read_prefix(reader)?;
        let value_len = match header.short_len() {
            Some(length) => u32::from(length),
            None => {
                remaining = remaining.checked_sub(4).ok_or_else(header_boundary)?;
                read_u32(reader)?
            }
        };
        if header.tag().0 != 2 || value_len > remaining {
            return Err(InvalidData(format!(
                "DICOM file meta element {} exceeds the declared group boundary",
                header.tag()
            )));
        }
        match header.tag() {
            crate::tags::FILE_META_INFORMATION_VERSION => {
                if value_len != 2 {
                    return Err(InvalidData(
                        "invalid File Meta Information Version length".into(),
                    ));
                }
                read_exact(
                    reader,
                    &mut information_version,
                    "File Meta Information Version",
                )?;
            }
            crate::tags::MEDIA_STORAGE_SOP_INSTANCE_UID => read_unique_uid(
                reader,
                &mut instance,
                value_len,
                "media storage SOP instance UID",
            )?,
            crate::tags::IMPLEMENTATION_CLASS_UID => read_unique_uid(
                reader,
                &mut implementation,
                value_len,
                "implementation class UID",
            )?,
            crate::tags::IMPLEMENTATION_VERSION_NAME
            | crate::tags::SOURCE_APPLICATION_ENTITY_TITLE => {
                let mut bytes = [0; 128];
                let value = bytes
                    .get_mut(..value_len as usize)
                    .ok_or_else(|| InvalidData("oversized file meta text value".into()))?;
                read_exact(reader, value, "file meta text")?;
                let text = std::str::from_utf8(value)
                    .map_err(|_| InvalidData("invalid file meta text".into()))?
                    .trim_end_matches([' ', '\0'])
                    .to_owned();
                if header.tag() == crate::tags::IMPLEMENTATION_VERSION_NAME {
                    version_name = Some(text);
                } else {
                    source_ae = Some(text);
                }
            }
            MEDIA_STORAGE_SOP_CLASS_UID => read_unique_uid(
                reader,
                &mut media_storage_sop_class_uid,
                value_len,
                "media storage SOP class UID",
            )?,
            TRANSFER_SYNTAX_UID => read_unique_uid(
                reader,
                &mut transfer_syntax_uid,
                value_len,
                "transfer syntax UID",
            )?,
            _ => {
                reader.seek(SeekFrom::Current(i64::from(value_len)))?;
            }
        }
        remaining -= value_len;
    }

    // WHY: seeking over the last element can succeed beyond EOF.
    let dataset_offset = reader.stream_position()?;
    if dataset_offset > reader.seek(SeekFrom::End(0))? {
        return Err(InvalidData(
            "DICOM file meta group extends beyond the source file".into(),
        ));
    }
    reader.seek(SeekFrom::Start(dataset_offset))?;

    let transfer_syntax_uid = transfer_syntax_uid
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| InvalidData("DICOM file meta group has no transfer syntax UID".into()))?;
    Ok(FileMeta {
        information_version,
        media_storage_sop_instance_uid: instance.unwrap_or_default(),
        implementation_class_uid: implementation.unwrap_or_default(),
        implementation_version_name: version_name,
        source_application_entity_title: source_ae,
        media_storage_sop_class_uid: media_storage_sop_class_uid.unwrap_or_default(),
        transfer_syntax_uid,
    })
}

fn read_unique_uid(
    reader: &mut impl Read,
    destination: &mut Option<String>,
    value_len: u32,
    name: &str,
) -> Result<(), Error> {
    if destination.is_some() {
        return Err(InvalidData(format!("duplicate DICOM {name}")));
    }
    if value_len > MAX_UID_BYTES as u32 {
        return Err(InvalidData(format!(
            "DICOM {name} has an invalid declared length"
        )));
    }
    let mut bytes = [0; MAX_UID_BYTES];
    let value_len = value_len as usize;
    read_exact(reader, &mut bytes[..value_len], &format!("DICOM {name}"))?;
    let uid = std::str::from_utf8(&bytes[..value_len])
        .map_err(|_| InvalidData(format!("DICOM {name} is not UTF-8")))?
        .trim_end_matches(|c: char| c.is_whitespace() || c == '\0')
        .to_owned();
    *destination = Some(uid);
    Ok(())
}

fn header_boundary() -> Error {
    InvalidData("DICOM file meta header exceeds the declared group boundary".into())
}

fn read_prefix(reader: &mut impl Read) -> Result<ExplicitHeader, Error> {
    let mut bytes = [0; 8];
    read_exact(reader, &mut bytes, "DICOM file meta element header")?;
    ExplicitHeader::from_le_bytes(bytes).map_err(|err| {
        InvalidData(match err {
            HeaderError::InvalidVr(tag) => format!("invalid VR in DICOM file meta element {tag}"),
            HeaderError::ReservedBytes(tag) => {
                format!("invalid reserved bytes in DICOM file meta element {tag}")
            }
        })
    })
}

fn read_u32(reader: &mut impl Read) -> Result<u32, Error> {
    let mut bytes = [0; 4];
    read_exact(reader, &mut bytes, "DICOM file meta element length")?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_exact(reader: &mut impl Read, bytes: &mut [u8], field: &str) -> Result<(), Error> {
    reader.read_exact(bytes).map_err(|source| {
        if source.kind() == std::io::ErrorKind::UnexpectedEof {
            InvalidData(format!("cannot read {field}: {source}"))
        } else {
            Error::Io(source)
        }
    })
}
