use dicom_core::{Tag, VR};
use dicom_object::file::ReadPreamble;

use super::frame_index::explicit_vr_uses_u32_length;
use super::transfer_syntax::{
    JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX, JPEG_SPECTRAL_SELECTION_TRANSFER_SYNTAX,
};
use super::*;
use crate::core::registry::OpenBudget;

const MAX_FILE_META_BYTES: u32 = 1024 * 1024;
const MAX_FILE_META_ELEMENTS: usize = 128;
const MAX_METADATA_TOKENS: usize = 2_000_000;
const MAX_METADATA_SEQUENCE_DEPTH: usize = 64;
const MAX_TRANSFER_SYNTAX_UID_BYTES: u32 = 128;

pub(super) struct DicomMetadataTransferSyntaxIndex;

impl TransferSyntaxIndex for DicomMetadataTransferSyntaxIndex {
    fn get(&self, uid: &str) -> Option<&dicom_transfer_syntax_registry::TransferSyntax> {
        let uid = uid.trim_end_matches('\0');
        TransferSyntaxRegistry.get(uid).or_else(|| {
            // Retired JPEG syntaxes encode metadata as Explicit VR Little Endian.
            // Our JPEG path validates and decodes frames without the dicom-rs registry.
            matches!(
                uid,
                JPEG_SPECTRAL_SELECTION_TRANSFER_SYNTAX | JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX
            )
            .then(|| TransferSyntaxRegistry.get(uids::EXPLICIT_VR_LITTLE_ENDIAN))
            .flatten()
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DicomPixelDataLocation {
    Native { value_offset: u64, value_len: u32 },
    Encapsulated,
    Missing,
}

pub(super) struct OpenedDicomMetadata {
    pub(super) object: DefaultDicomObject,
    pub(super) pixel_data: DicomPixelDataLocation,
    pub(super) source_identity: FileIdentity,
}

pub(super) fn open_metadata_object_until_with_budget(
    path: &Path,
    stop_tag: Tag,
    budget: &OpenBudget,
) -> Result<OpenedDicomMetadata, WsiError> {
    let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
    // Rereads trust the preflight of this identity, so take it first. A change
    // during the preflight then fails their check.
    let source_identity = FileIdentity::from_open_file(path, &file)?;
    let pixel_data = preflight_dicom_metadata_with_budget(&mut file, path, budget)?;
    let object = read_metadata_object_until(path, file, stop_tag)?;
    Ok(OpenedDicomMetadata {
        object,
        pixel_data,
        source_identity,
    })
}

/// `source_identity` must come from [`open_metadata_object_until_with_budget`].
/// Its preflight validated and charged everything before Pixel Data, whatever
/// the stop tag, so an unchanged file needs neither again.
pub(super) fn reread_metadata_object_until(
    path: &Path,
    stop_tag: Tag,
    source_identity: &FileIdentity,
) -> Result<DefaultDicomObject, WsiError> {
    let file = FileIdentity::open_verified(
        path,
        source_identity,
        "DICOM source changed while metadata was parsed",
    )?;
    read_metadata_object_until(path, file, stop_tag)
}

fn read_metadata_object_until(
    path: &Path,
    mut file: File,
    stop_tag: Tag,
) -> Result<DefaultDicomObject, WsiError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|source| WsiError::io_with_path(path, source))?;
    OpenFileOptions::new()
        .transfer_syntax_index(DicomMetadataTransferSyntaxIndex)
        .read_until(stop_tag)
        .read_preamble(ReadPreamble::Auto)
        .from_reader(file)
        .map_err(|source| {
            WsiError::invalid_slide(path, format!("cannot parse DICOM metadata: {source}"))
        })
}

pub(super) fn preflight_dicom_metadata_with_budget(
    file: &mut File,
    path: &Path,
    budget: &OpenBudget,
) -> Result<DicomPixelDataLocation, WsiError> {
    let transfer_syntax_uid = preflight_file_meta(file, path)?;
    let transfer_syntax = DicomMetadataTransferSyntaxIndex
        .get(&transfer_syntax_uid)
        .ok_or_else(|| {
            WsiError::invalid_slide(
                path,
                format!("unsupported transfer syntax {transfer_syntax_uid}"),
            )
        })?;
    let pixel_data = {
        // Buffer the parser's small header reads. Byte positions are unaffected.
        let mut buffered = std::io::BufReader::new(&mut *file);
        let mut reader =
            LazyDataSetReader::new_with_ts(&mut buffered, transfer_syntax).map_err(|source| {
                WsiError::invalid_slide(
                    path,
                    format!("cannot initialize DICOM metadata preflight: {source}"),
                )
            })?;
        let mut token_count = 0usize;
        let mut sequence_depth = 0usize;
        let mut pixel_data = DicomPixelDataLocation::Missing;

        while let Some(token) = reader.advance() {
            token_count = token_count.saturating_add(1);
            if token_count > MAX_METADATA_TOKENS {
                return Err(WsiError::invalid_slide(
                    path,
                    format!("DICOM metadata exceeds the {MAX_METADATA_TOKENS}-token limit"),
                ));
            }
            let token = token.map_err(|source| {
                WsiError::invalid_slide(path, format!("cannot preflight DICOM metadata: {source}"))
            })?;
            match token {
                LazyDataToken::ElementHeader(header) => {
                    if header.len.0 != u32::MAX && header.len.0 % 2 != 0 {
                        return Err(WsiError::invalid_slide(
                            path,
                            format!(
                                "DICOM metadata element {} declares an odd {}-byte value length; encoded value lengths must be even",
                                header.tag, header.len.0
                            ),
                        ));
                    }
                    if let Some(width) = fixed_width_vr_bytes(header.vr) {
                        if header.len.0 == u32::MAX || header.len.0 % width != 0 {
                            return Err(WsiError::invalid_slide(
                                path,
                                format!(
                                    "DICOM metadata element {} with fixed-width VR {} declares a {}-byte value length; the length must be a multiple of {width}",
                                    header.tag,
                                    header.vr.to_string(),
                                    header.len.0
                                ),
                            ));
                        }
                    }
                    if header.tag == tags::PIXEL_DATA {
                        let value = reader
                            .advance()
                            .ok_or_else(|| {
                                WsiError::invalid_slide(path, "DICOM Pixel Data has no value")
                            })?
                            .map_err(|source| {
                                WsiError::invalid_slide(
                                    path,
                                    format!("cannot preflight DICOM Pixel Data: {source}"),
                                )
                            })?;
                        pixel_data = match value {
                            LazyDataToken::LazyValue {
                                header: value_header,
                                decoder,
                            } => DicomPixelDataLocation::Native {
                                value_offset: decoder.position(),
                                value_len: value_header.len.0,
                            },
                            LazyDataToken::PixelSequenceStart => {
                                DicomPixelDataLocation::Encapsulated
                            }
                            _ => {
                                return Err(WsiError::invalid_slide(
                                    path,
                                    "DICOM Pixel Data has an unsupported value encoding",
                                ));
                            }
                        };
                        break;
                    }
                    budget.retain_metadata(u64::from(header.len.0))?;
                }
                LazyDataToken::SequenceStart { tag, .. } => {
                    if tag == tags::PIXEL_DATA {
                        pixel_data = DicomPixelDataLocation::Encapsulated;
                        break;
                    }
                    sequence_depth = sequence_depth.saturating_add(1);
                    if sequence_depth > MAX_METADATA_SEQUENCE_DEPTH {
                        return Err(WsiError::invalid_slide(
                            path,
                            format!(
                                "DICOM metadata sequence nesting exceeds the {MAX_METADATA_SEQUENCE_DEPTH}-level limit"
                            ),
                        ));
                    }
                }
                LazyDataToken::PixelSequenceStart => {
                    pixel_data = DicomPixelDataLocation::Encapsulated;
                    break;
                }
                LazyDataToken::SequenceEnd => {
                    sequence_depth = sequence_depth.saturating_sub(1);
                }
                lazy @ (LazyDataToken::LazyValue { .. } | LazyDataToken::LazyItemValue { .. }) => {
                    lazy.skip().map_err(|source| {
                        WsiError::invalid_slide(
                            path,
                            format!("cannot skip DICOM metadata value: {source}"),
                        )
                    })?;
                }
                LazyDataToken::ItemStart { .. } | LazyDataToken::ItemEnd => {}
                _ => {
                    return Err(WsiError::invalid_slide(
                        path,
                        "DICOM metadata parser returned an unsupported token",
                    ));
                }
            }
        }

        if pixel_data == DicomPixelDataLocation::Missing && sequence_depth != 0 {
            return Err(WsiError::invalid_slide(
                path,
                "DICOM metadata ended inside an unterminated sequence",
            ));
        }
        pixel_data
    };

    if let DicomPixelDataLocation::Native {
        value_offset,
        value_len,
    } = pixel_data
    {
        let value_end = value_offset
            .checked_add(u64::from(value_len))
            .ok_or_else(|| WsiError::invalid_slide(path, "DICOM Pixel Data range overflow"))?;
        let file_len = file
            .seek(SeekFrom::End(0))
            .map_err(|source| WsiError::io_with_path(path, source))?;
        if value_end > file_len {
            return Err(WsiError::invalid_slide(
                path,
                "DICOM Pixel Data extends beyond the source file",
            ));
        }
    }
    Ok(pixel_data)
}

fn fixed_width_vr_bytes(vr: VR) -> Option<u32> {
    match vr {
        VR::SS | VR::US | VR::OW => Some(2),
        VR::AT | VR::FL | VR::SL | VR::UL | VR::OF | VR::OL => Some(4),
        VR::FD | VR::SV | VR::UV | VR::OD | VR::OV => Some(8),
        _ => None,
    }
}

pub(super) fn preflight_file_meta(
    reader: &mut (impl Read + Seek),
    path: &Path,
) -> Result<String, WsiError> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|source| WsiError::io_with_path(path, source))?;
    let mut magic = [0u8; 4];
    read_exact(reader, path, &mut magic, "DICOM magic code")?;
    if &magic != b"DICM" {
        reader
            .seek(SeekFrom::Start(128))
            .map_err(|source| WsiError::io_with_path(path, source))?;
        read_exact(reader, path, &mut magic, "DICOM magic code")?;
    }
    if &magic != b"DICM" {
        return Err(WsiError::invalid_slide(
            path,
            "missing DICOM file magic code",
        ));
    }

    let group_length_header = read_explicit_header(reader, path)?;
    if group_length_header.tag != tags::FILE_META_INFORMATION_GROUP_LENGTH
        || group_length_header.vr != VR::UL
        || group_length_header.value_len != 4
    {
        return Err(WsiError::invalid_slide(
            path,
            "invalid File Meta Information Group Length element",
        ));
    }
    let mut length_bytes = [0u8; 4];
    read_exact(reader, path, &mut length_bytes, "file meta group length")?;
    let group_length = u32::from_le_bytes(length_bytes);
    if group_length > MAX_FILE_META_BYTES {
        return Err(WsiError::invalid_slide(
            path,
            format!(
                "DICOM file meta group is {group_length} bytes, exceeding the {MAX_FILE_META_BYTES}-byte limit"
            ),
        ));
    }

    let mut remaining = u64::from(group_length);
    let mut element_count = 0usize;
    let mut transfer_syntax_uid = None;
    while remaining > 0 {
        element_count = element_count.saturating_add(1);
        if element_count > MAX_FILE_META_ELEMENTS {
            return Err(WsiError::invalid_slide(
                path,
                format!("DICOM file meta group exceeds the {MAX_FILE_META_ELEMENTS}-element limit"),
            ));
        }
        let header = read_explicit_header(reader, path)?;
        let encoded_len = header
            .header_len
            .checked_add(u64::from(header.value_len))
            .ok_or_else(|| {
                WsiError::invalid_slide(path, "DICOM file meta element length overflow")
            })?;
        if header.tag.group() != 0x0002 || encoded_len > remaining {
            return Err(WsiError::invalid_slide(
                path,
                format!(
                    "DICOM file meta element {} exceeds the declared group boundary",
                    header.tag
                ),
            ));
        }
        if header.tag == tags::TRANSFER_SYNTAX_UID {
            if header.value_len == 0 || header.value_len > MAX_TRANSFER_SYNTAX_UID_BYTES {
                return Err(WsiError::invalid_slide(
                    path,
                    "DICOM transfer syntax UID has an invalid declared length",
                ));
            }
            let mut value = vec![0u8; header.value_len as usize];
            read_exact(reader, path, &mut value, "DICOM transfer syntax UID")?;
            let value = String::from_utf8(value).map_err(|_| {
                WsiError::invalid_slide(path, "DICOM transfer syntax UID is not UTF-8")
            })?;
            transfer_syntax_uid = Some(
                value
                    .trim_end_matches(|character: char| {
                        character.is_whitespace() || character == '\0'
                    })
                    .to_string(),
            );
        } else {
            reader
                .seek(SeekFrom::Current(i64::from(header.value_len)))
                .map_err(|source| WsiError::io_with_path(path, source))?;
        }
        remaining -= encoded_len;
    }

    let dataset_offset = reader
        .stream_position()
        .map_err(|source| WsiError::io_with_path(path, source))?;
    let file_len = reader
        .seek(SeekFrom::End(0))
        .map_err(|source| WsiError::io_with_path(path, source))?;
    if dataset_offset > file_len {
        return Err(WsiError::invalid_slide(
            path,
            "DICOM file meta group extends beyond the source file",
        ));
    }
    reader
        .seek(SeekFrom::Start(dataset_offset))
        .map_err(|source| WsiError::io_with_path(path, source))?;

    transfer_syntax_uid
        .filter(|uid| !uid.is_empty())
        .ok_or_else(|| {
            WsiError::invalid_slide(path, "DICOM file meta group has no transfer syntax UID")
        })
}

struct ExplicitHeader {
    tag: Tag,
    vr: VR,
    value_len: u32,
    header_len: u64,
}

fn read_explicit_header(
    reader: &mut (impl Read + Seek),
    path: &Path,
) -> Result<ExplicitHeader, WsiError> {
    let mut base = [0u8; 8];
    read_exact(reader, path, &mut base, "DICOM file meta element header")?;
    let tag = Tag(
        u16::from_le_bytes([base[0], base[1]]),
        u16::from_le_bytes([base[2], base[3]]),
    );
    let vr = VR::from_binary([base[4], base[5]]).ok_or_else(|| {
        WsiError::invalid_slide(path, format!("invalid VR in DICOM file meta element {tag}"))
    })?;
    let (value_len, header_len) = if explicit_vr_uses_u32_length([base[4], base[5]]) {
        if base[6..8] != [0, 0] {
            return Err(WsiError::invalid_slide(
                path,
                format!("invalid reserved bytes in DICOM file meta element {tag}"),
            ));
        }
        let mut length = [0u8; 4];
        read_exact(reader, path, &mut length, "DICOM file meta element length")?;
        (u32::from_le_bytes(length), 12)
    } else {
        (u32::from(u16::from_le_bytes([base[6], base[7]])), 8)
    };
    Ok(ExplicitHeader {
        tag,
        vr,
        value_len,
        header_len,
    })
}

fn read_exact(
    reader: &mut impl Read,
    path: &Path,
    bytes: &mut [u8],
    context: &str,
) -> Result<(), WsiError> {
    reader
        .read_exact(bytes)
        .map_err(|source| WsiError::invalid_slide(path, format!("cannot read {context}: {source}")))
}
