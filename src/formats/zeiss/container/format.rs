//! CZI segment layout, and the bounded reads every CZI parser shares.

use std::io::{Read, Seek, SeekFrom};

use crate::error::WsiError;

pub(in crate::formats::zeiss) const SEGMENT_HEADER_BYTES: u64 = 32;
pub(in crate::formats::zeiss) const FILE_HEADER_DATA_BYTES: u64 = 512;
pub(in crate::formats::zeiss) const DIRECTORY_FIXED_BYTES: u64 = 128;
pub(in crate::formats::zeiss) const METADATA_FIXED_BYTES: u64 = 256;
pub(in crate::formats::zeiss) const ATTACHMENT_FIXED_BYTES: u64 = 256;
pub(in crate::formats::zeiss) const ATTACHMENT_DIRECTORY_FIXED_BYTES: u64 = 256;
pub(in crate::formats::zeiss) const ATTACHMENT_DIRECTORY_ENTRY_BYTES: u64 = 128;
pub(in crate::formats::zeiss) const DIRECTORY_ENTRY_FIXED_BYTES: u64 = 32;
pub(in crate::formats::zeiss) const DIMENSION_ENTRY_BYTES: u64 = 20;
pub(in crate::formats::zeiss) const SUBBLOCK_FIXED_BYTES: u64 = 256;
pub(in crate::formats::zeiss) const SUBBLOCK_ENTRY_PREFIX_BYTES: u64 = 16;
pub(in crate::formats::zeiss) const MAX_SUBBLOCK_SIDE_DATA_BYTES: u64 = 16 * 1024 * 1024;
/// Offset of an attachment's data from the start of its segment.
pub(in crate::formats::zeiss) const ATTACHMENT_DATA_OFFSET: u64 =
    SEGMENT_HEADER_BYTES + ATTACHMENT_FIXED_BYTES;

pub(in crate::formats::zeiss) const DIRECTORY_MAGIC: &[u8; 16] = b"ZISRAWDIRECTORY\0";
pub(in crate::formats::zeiss) const METADATA_MAGIC: &[u8; 16] = b"ZISRAWMETADATA\0\0";
pub(in crate::formats::zeiss) const ATTACHMENT_DIRECTORY_MAGIC: &[u8; 16] = b"ZISRAWATTDIR\0\0\0\0";
pub(in crate::formats::zeiss) const SUBBLOCK_MAGIC: &[u8; 16] = b"ZISRAWSUBBLOCK\0\0";
pub(in crate::formats::zeiss) const ATTACHMENT_MAGIC: &[u8; 16] = b"ZISRAWATTACH\0\0\0\0";

/// A segment whose header was checked, with its fixed part.
pub(in crate::formats::zeiss) struct Segment {
    /// Bytes the segment holds after its header: its used size, or its
    /// allocated size when it records no used size.
    pub(in crate::formats::zeiss) size: u64,
    /// File offset of the fixed part, which follows the header.
    pub(in crate::formats::zeiss) fixed_offset: u64,
    pub(in crate::formats::zeiss) fixed: Vec<u8>,
}

/// Checks the header of the segment at `offset` and reads its fixed part of
/// `fixed_bytes` bytes.
pub(in crate::formats::zeiss) fn read_segment(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    expected_magic: &[u8; 16],
    fixed_bytes: u64,
    label: &str,
) -> Result<Segment, WsiError> {
    let size = read_segment_header(reader, file_len, offset, expected_magic, fixed_bytes, label)?;
    // The header check places the segment, which holds at least its fixed
    // part, inside the file.
    let fixed_offset = offset + SEGMENT_HEADER_BYTES;
    let fixed = read_exact_at(reader, file_len, fixed_offset, fixed_bytes as usize, label)?;
    Ok(Segment {
        size,
        fixed_offset,
        fixed,
    })
}

pub(in crate::formats::zeiss) fn read_segment_header(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    expected_magic: &[u8; 16],
    minimum_size: u64,
    label: &str,
) -> Result<u64, WsiError> {
    let header = read_exact_at(
        reader,
        file_len,
        offset,
        SEGMENT_HEADER_BYTES as usize,
        label,
    )?;
    if &header[..16] != expected_magic {
        return Err(invalid(format!("invalid CZI {label} magic")));
    }
    let allocated_size = read_u64(&header, 16, "allocated segment size")?;
    let used_size = read_u64(&header, 24, "used segment size")?;
    let effective_size = if used_size == 0 {
        allocated_size
    } else {
        used_size
    };
    if effective_size < minimum_size {
        return Err(invalid(format!(
            "CZI {label} declares {effective_size} bytes, smaller than the {minimum_size}-byte header"
        )));
    }
    let end = offset
        .checked_add(SEGMENT_HEADER_BYTES)
        .and_then(|value| value.checked_add(effective_size))
        .ok_or_else(|| invalid(format!("CZI {label} range overflows")))?;
    if end > file_len {
        return Err(invalid(format!(
            "CZI {label} range ends at {end}, beyond file length {file_len}"
        )));
    }
    Ok(effective_size)
}

pub(in crate::formats::zeiss) fn read_exact_at(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    len: usize,
    label: &str,
) -> Result<Vec<u8>, WsiError> {
    let end = offset
        .checked_add(u64::try_from(len).unwrap_or(u64::MAX))
        .ok_or_else(|| invalid(format!("CZI {label} range overflows")))?;
    if end > file_len {
        return Err(invalid(format!(
            "CZI {label} is truncated at file offset {offset}"
        )));
    }
    reader.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Reads the next `bytes` bytes of a payload that ends at `end`, advancing
/// `cursor` past them.
pub(in crate::formats::zeiss) fn read_within(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    cursor: &mut u64,
    end: u64,
    bytes: u64,
    label: &str,
) -> Result<Vec<u8>, WsiError> {
    let next = checked_add(*cursor, bytes, label)?;
    if next > end {
        return Err(invalid(format!("CZI {label} exceeds its segment")));
    }
    let value = read_exact_at(reader, file_len, *cursor, to_usize(bytes, label)?, label)?;
    *cursor = next;
    Ok(value)
}

/// Bytes between a subblock segment's header and its metadata: the fixed
/// part, or the directory entry the subblock repeats when that entry's
/// dimensions run past the fixed part.
pub(in crate::formats::zeiss) fn subblock_header_bytes(
    dimension_count: u64,
) -> Result<u64, WsiError> {
    let entry_bytes = SUBBLOCK_ENTRY_PREFIX_BYTES
        .checked_add(DIRECTORY_ENTRY_FIXED_BYTES)
        .and_then(|bytes| bytes.checked_add(dimension_count.checked_mul(DIMENSION_ENTRY_BYTES)?))
        .ok_or_else(|| invalid("CZI subblock header size overflows"))?;
    Ok(entry_bytes.max(SUBBLOCK_FIXED_BYTES))
}

pub(in crate::formats::zeiss) fn checked_add(
    left: u64,
    right: u64,
    label: &str,
) -> Result<u64, WsiError> {
    left.checked_add(right)
        .ok_or_else(|| invalid(format!("CZI {label} offset overflows")))
}

pub(in crate::formats::zeiss) fn read_u32(
    bytes: &[u8],
    offset: usize,
    label: &str,
) -> Result<u32, WsiError> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| invalid(format!("CZI {label} is truncated")))?;
    Ok(u32::from_le_bytes(value.try_into().map_err(|_| {
        invalid(format!("CZI {label} is malformed"))
    })?))
}

pub(in crate::formats::zeiss) fn read_i32(
    bytes: &[u8],
    offset: usize,
    label: &str,
) -> Result<i32, WsiError> {
    read_u32(bytes, offset, label).map(|value| i32::from_le_bytes(value.to_le_bytes()))
}

pub(in crate::formats::zeiss) fn read_u64(
    bytes: &[u8],
    offset: usize,
    label: &str,
) -> Result<u64, WsiError> {
    let value = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| invalid(format!("CZI {label} is truncated")))?;
    Ok(u64::from_le_bytes(value.try_into().map_err(|_| {
        invalid(format!("CZI {label} is malformed"))
    })?))
}

pub(super) fn parse_guid(bytes: &[u8]) -> Result<String, WsiError> {
    let bytes: &[u8; 16] = bytes
        .try_into()
        .map_err(|_| invalid("CZI GUID must contain 16 bytes"))?;
    let first = u32::from_le_bytes(bytes[0..4].try_into().expect("fixed GUID field"));
    let second = u16::from_le_bytes(bytes[4..6].try_into().expect("fixed GUID field"));
    let third = u16::from_le_bytes(bytes[6..8].try_into().expect("fixed GUID field"));
    Ok(format!(
        "{first:08x}-{second:04x}-{third:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}
pub(super) fn parse_fixed_string(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_owned()
}
pub(super) fn to_usize(value: u64, label: &str) -> Result<usize, WsiError> {
    usize::try_from(value).map_err(|_| invalid(format!("CZI {label} exceeds address space")))
}

pub(in crate::formats::zeiss) fn invalid(message: impl Into<String>) -> WsiError {
    WsiError::DisplayConversion(message.into())
}
