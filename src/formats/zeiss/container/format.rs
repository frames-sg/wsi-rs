//! CZI segment layout, and the bounded reads every CZI parser shares.

use std::io::{Read, Seek, SeekFrom};

use crate::core::limits::MAX_COMPRESSED_INPUT_BYTES;
use crate::core::types::ByteRange;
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
pub(in crate::formats::zeiss) const ATTACHMENT_DATA_OFFSET: u64 =
    SEGMENT_HEADER_BYTES + ATTACHMENT_FIXED_BYTES;

pub(in crate::formats::zeiss) const DIRECTORY_MAGIC: &[u8; 16] = b"ZISRAWDIRECTORY\0";
pub(in crate::formats::zeiss) const METADATA_MAGIC: &[u8; 16] = b"ZISRAWMETADATA\0\0";
pub(in crate::formats::zeiss) const ATTACHMENT_DIRECTORY_MAGIC: &[u8; 16] = b"ZISRAWATTDIR\0\0\0\0";
pub(in crate::formats::zeiss) const SUBBLOCK_MAGIC: &[u8; 16] = b"ZISRAWSUBBLOCK\0\0";
pub(in crate::formats::zeiss) const ATTACHMENT_MAGIC: &[u8; 16] = b"ZISRAWATTACH\0\0\0\0";

/// A checked segment that lies inside the file and holds at least its fixed part.
pub(in crate::formats::zeiss) struct Segment {
    /// Used size after the header, or the allocated size when no used size is recorded.
    pub(in crate::formats::zeiss) size: u64,
    pub(in crate::formats::zeiss) fixed_offset: u64,
    pub(in crate::formats::zeiss) fixed: Vec<u8>,
}

pub(in crate::formats::zeiss) fn read_segment(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    expected_magic: &[u8; 16],
    fixed_bytes: u64,
    label: &str,
) -> Result<Segment, WsiError> {
    let size = read_segment_header(reader, file_len, offset, expected_magic, fixed_bytes, label)?;
    // The header check placed the segment and its fixed part inside the file.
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

/// A subblock segment and the section lengths its fixed part declares.
pub(in crate::formats::zeiss) struct SubblockHeader {
    segment: Segment,
    pub(in crate::formats::zeiss) metadata_bytes: u64,
    pub(in crate::formats::zeiss) attachment_bytes: u64,
    pub(in crate::formats::zeiss) data_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::formats::zeiss) struct SubblockExtent {
    /// Bytes used after the segment header, including metadata and attachment.
    pub(in crate::formats::zeiss) used_bytes: u64,
    /// File range of the stored image stream, without metadata or attachment.
    pub(in crate::formats::zeiss) data: ByteRange,
}

/// Reads only the fixed part. [`SubblockHeader::extent`] checks the declared lengths.
pub(in crate::formats::zeiss) fn read_subblock_header(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
) -> Result<SubblockHeader, WsiError> {
    let segment = read_segment(
        reader,
        file_len,
        offset,
        SUBBLOCK_MAGIC,
        SUBBLOCK_FIXED_BYTES,
        "subblock",
    )?;
    let fixed = &segment.fixed;
    let metadata_bytes = u64::from(read_u32(fixed, 0, "subblock metadata length")?);
    let attachment_bytes = u64::from(read_u32(fixed, 4, "subblock attachment length")?);
    let data_bytes = read_u64(fixed, 8, "subblock data length")?;
    Ok(SubblockHeader {
        segment,
        metadata_bytes,
        attachment_bytes,
        data_bytes,
    })
}

impl SubblockHeader {
    /// Checks the format's safety limits and that every section fits the segment.
    pub(in crate::formats::zeiss) fn extent(&self) -> Result<SubblockExtent, WsiError> {
        let Self {
            metadata_bytes,
            attachment_bytes,
            data_bytes,
            ..
        } = *self;
        for (section, bytes, limit) in [
            ("metadata", metadata_bytes, MAX_SUBBLOCK_SIDE_DATA_BYTES),
            ("attachment", attachment_bytes, MAX_SUBBLOCK_SIDE_DATA_BYTES),
            ("data", data_bytes, MAX_COMPRESSED_INPUT_BYTES),
        ] {
            if bytes > limit {
                return Err(invalid(format!(
                    "CZI subblock {section} declares {bytes} bytes, exceeding the {limit}-byte safety limit"
                )));
            }
        }
        let fixed = &self.segment.fixed;
        if fixed.get(16..18) != Some(b"DV".as_slice()) {
            return Err(invalid("unsupported CZI subblock schema"));
        }
        let dimension_count = u64::from(read_u32(fixed, 44, "subblock dimension count")?);
        if dimension_count > 1_024 {
            return Err(invalid(format!(
                "CZI subblock dimension count {dimension_count} exceeds the 1024-dimension safety limit"
            )));
        }
        let header_bytes = subblock_header_bytes(dimension_count)?;
        let used_bytes = header_bytes
            .checked_add(metadata_bytes)
            .and_then(|value| value.checked_add(data_bytes))
            .and_then(|value| value.checked_add(attachment_bytes))
            .ok_or_else(|| invalid("CZI subblock total size overflows"))?;
        if used_bytes > self.segment.size {
            return Err(invalid(format!(
                "CZI subblock requires {used_bytes} bytes, exceeding its {}-byte segment",
                self.segment.size
            )));
        }
        let metadata_offset =
            checked_add(self.segment.fixed_offset, header_bytes, "subblock metadata")?;
        let data_offset = checked_add(metadata_offset, metadata_bytes, "subblock data")?;
        Ok(SubblockExtent {
            used_bytes,
            data: ByteRange::new(data_offset, data_bytes),
        })
    }
}

/// Bytes from a subblock's segment header to its metadata. The repeated
/// directory entry can extend past the fixed part.
fn subblock_header_bytes(dimension_count: u64) -> Result<u64, WsiError> {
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
