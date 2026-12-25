use std::io::{Read, Seek};

use super::{format::*, model::*};
use crate::error::WsiError;
use crate::formats::zeiss::MAX_CZI_METADATA_BYTES;

pub(super) fn read_metadata_xml(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
) -> Result<String, WsiError> {
    if offset == 0 {
        return Ok(String::new());
    }
    let segment = read_segment(
        reader,
        file_len,
        offset,
        METADATA_MAGIC,
        METADATA_FIXED_BYTES,
        "metadata",
    )?;
    let xml_bytes = u64::from(read_u32(&segment.fixed, 0, "metadata length")?);
    if xml_bytes > MAX_CZI_METADATA_BYTES {
        return Err(invalid(format!(
            "CZI metadata declares {xml_bytes} bytes, exceeding the {MAX_CZI_METADATA_BYTES}-byte safety limit"
        )));
    }
    if xml_bytes > segment.size - METADATA_FIXED_BYTES {
        return Err(invalid("CZI metadata exceeds its segment"));
    }
    let xml_offset = checked_add(
        segment.fixed_offset,
        METADATA_FIXED_BYTES,
        "metadata payload",
    )?;
    let xml = read_exact_at(
        reader,
        file_len,
        xml_offset,
        to_usize(xml_bytes, "metadata length")?,
        "metadata payload",
    )?;
    String::from_utf8(xml).map_err(|error| invalid(format!("CZI metadata is not UTF-8: {error}")))
}

pub(super) fn read_attachment_blob(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    info: &AttachmentInfo,
) -> Result<Vec<u8>, WsiError> {
    let segment = read_segment(
        reader,
        file_len,
        info.file_position,
        ATTACHMENT_MAGIC,
        ATTACHMENT_FIXED_BYTES,
        "attachment",
    )?;
    let data_size = read_u64(&segment.fixed, 0, "attachment data length")?;
    if data_size > crate::core::limits::MAX_COMPRESSED_INPUT_BYTES {
        return Err(invalid("CZI attachment exceeds the encoded input limit"));
    }
    if data_size != info.data_size {
        return Err(invalid(format!(
            "CZI attachment {} size changed from {} to {data_size}",
            info.name, info.data_size
        )));
    }
    if data_size > segment.size - ATTACHMENT_FIXED_BYTES {
        return Err(invalid("CZI attachment data exceeds its segment"));
    }
    let data_offset = checked_add(
        segment.fixed_offset,
        ATTACHMENT_FIXED_BYTES,
        "attachment data",
    )?;
    read_exact_at(
        reader,
        file_len,
        data_offset,
        to_usize(data_size, "attachment data length")?,
        "attachment data",
    )
}

pub(super) fn read_raw_subblock(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    info: &DirectorySubBlockInfo,
) -> Result<RawSubBlock, WsiError> {
    // No reader uses the XML metadata before the data or the attachment after it.
    let range = read_subblock_header(reader, file_len, info.file_position)?
        .extent()?
        .data;
    Ok(RawSubBlock {
        info: info.clone(),
        data: read_exact_at(
            reader,
            file_len,
            range.offset,
            to_usize(range.length, "subblock data length")?,
            "subblock data",
        )?,
    })
}

pub(super) fn read_attachment_data_size(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
) -> Result<u64, WsiError> {
    let segment = read_segment(
        reader,
        file_len,
        offset,
        ATTACHMENT_MAGIC,
        ATTACHMENT_FIXED_BYTES,
        "attachment",
    )?;
    read_u64(&segment.fixed, 0, "attachment data length")
}
