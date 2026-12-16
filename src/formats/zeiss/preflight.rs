use super::container::format::{invalid as preflight_error, *};
use super::*;
use std::io::{Read, Seek};

mod directory;

pub(super) fn preflight_czi_file_with_limits(
    path: &Path,
    limits: crate::SlideLimits,
) -> Result<FileIdentity, WsiError> {
    let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
    let identity = FileIdentity::from_open_file(path, &file)?;
    let file_len = file.metadata()?.len();
    preflight_czi_reader_with_limits(&mut file, file_len, limits).map_err(|error| match error {
        WsiError::ResourceLimit { .. } => error,
        error => WsiError::invalid_slide(path, error.to_string()),
    })?;
    Ok(identity)
}

pub(super) fn preflight_czi_subblock_with_limits(
    path: &Path,
    offset: u64,
    limits: crate::SlideLimits,
) -> Result<FileIdentity, WsiError> {
    let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
    preflight_czi_open_subblock_extent(path, &mut file, offset, limits)
        .map(|(identity, _)| identity)
}

/// Validates the subblock segment at `offset` and reports its layout.
pub(super) fn preflight_czi_open_subblock_extent(
    path: &Path,
    file: &mut File,
    offset: u64,
    limits: crate::SlideLimits,
) -> Result<(FileIdentity, SubblockExtent), WsiError> {
    let identity = FileIdentity::from_open_file(path, file)?;
    let file_len = file.metadata()?.len();
    let extent = preflight_czi_subblock_reader_with_limits(file, file_len, offset, limits)
        .map_err(|error| match error {
            WsiError::ResourceLimit { .. } => error,
            error => WsiError::invalid_slide(path, error.to_string()),
        })?;
    Ok((identity, extent))
}

/// Byte layout of one validated subblock segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SubblockExtent {
    /// Header, metadata, data and attachment bytes the segment uses.
    pub(super) used_bytes: u64,
    /// The data part: the stored image stream alone, without the segment
    /// header, the subblock XML metadata or the attachment.
    pub(super) data: ByteRange,
}

fn preflight_czi_reader_with_limits(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    limits: crate::SlideLimits,
) -> Result<(), WsiError> {
    let budget = crate::core::registry::OpenBudget::new(limits);
    let file_header = read_segment(
        reader,
        file_len,
        0,
        FILE_MAGIC,
        FILE_HEADER_DATA_BYTES,
        "file header",
    )?
    .fixed;
    let directory_offset = read_u64(&file_header, 52, "subblock directory offset")?;
    let metadata_offset = read_u64(&file_header, 60, "metadata offset")?;
    let attachment_directory_offset = read_u64(&file_header, 72, "attachment directory offset")?;

    preflight_directory(reader, file_len, directory_offset, &budget)?;
    if metadata_offset != 0 {
        preflight_metadata(reader, file_len, metadata_offset, &budget)?;
    }
    if attachment_directory_offset != 0 {
        preflight_attachment_directory(reader, file_len, attachment_directory_offset)?;
    }
    Ok(())
}

fn preflight_directory(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    budget: &crate::core::registry::OpenBudget,
) -> Result<(), WsiError> {
    let segment = read_segment(
        reader,
        file_len,
        offset,
        DIRECTORY_MAGIC,
        DIRECTORY_FIXED_BYTES,
        "subblock directory",
    )?;
    let payload_bytes = segment.size - DIRECTORY_FIXED_BYTES;
    if payload_bytes > MAX_CZI_DIRECTORY_BYTES {
        return Err(preflight_error(format!(
            "CZI subblock directory declares {payload_bytes} bytes, exceeding the {MAX_CZI_DIRECTORY_BYTES}-byte safety limit"
        )));
    }
    let entry_count = read_i32(&segment.fixed, 0, "subblock count")?;
    if entry_count < 0 {
        return Err(preflight_error("CZI subblock count is negative"));
    }
    let entry_count = entry_count as usize;
    if entry_count > MAX_CZI_SUBBLOCKS {
        return Err(preflight_error(format!(
            "CZI subblock count {entry_count} exceeds the {MAX_CZI_SUBBLOCKS}-entry safety limit"
        )));
    }
    budget.retain_index(payload_bytes.saturating_add((entry_count as u64).saturating_mul(512)))?;
    let minimum_payload = u64::try_from(entry_count)
        .ok()
        .and_then(|count| count.checked_mul(DIRECTORY_ENTRY_FIXED_BYTES))
        .ok_or_else(|| preflight_error("CZI subblock directory size overflows"))?;
    if minimum_payload > payload_bytes {
        return Err(preflight_error(format!(
            "CZI subblock directory is too short for {entry_count} entries"
        )));
    }
    let start = checked_add(
        segment.fixed_offset,
        DIRECTORY_FIXED_BYTES,
        "directory entries",
    )?;
    directory::validate_entries(reader, file_len, start, payload_bytes, entry_count)
}

fn preflight_metadata(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    budget: &crate::core::registry::OpenBudget,
) -> Result<(), WsiError> {
    let segment = read_segment(
        reader,
        file_len,
        offset,
        METADATA_MAGIC,
        METADATA_FIXED_BYTES,
        "metadata",
    )?;
    let xml_bytes = u64::from(read_u32(&segment.fixed, 0, "metadata length")?);
    budget.retain_metadata(xml_bytes)?;
    if xml_bytes > MAX_CZI_METADATA_BYTES {
        return Err(preflight_error(format!(
            "CZI metadata declares {xml_bytes} bytes, exceeding the {MAX_CZI_METADATA_BYTES}-byte safety limit"
        )));
    }
    if xml_bytes > segment.size - METADATA_FIXED_BYTES {
        return Err(preflight_error(
            "CZI metadata payload exceeds its declared segment size",
        ));
    }
    Ok(())
}

fn preflight_attachment_directory(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
) -> Result<(), WsiError> {
    let segment = read_segment(
        reader,
        file_len,
        offset,
        ATTACHMENT_DIRECTORY_MAGIC,
        ATTACHMENT_DIRECTORY_FIXED_BYTES,
        "attachment directory",
    )?;
    let entry_count = read_i32(&segment.fixed, 0, "attachment count")?;
    if entry_count <= 0 {
        return Ok(());
    }
    let entry_count = entry_count as usize;
    if entry_count > MAX_CZI_ATTACHMENTS {
        return Err(preflight_error(format!(
            "CZI attachment count {entry_count} exceeds the {MAX_CZI_ATTACHMENTS}-entry safety limit"
        )));
    }
    let entries_bytes = u64::try_from(entry_count)
        .ok()
        .and_then(|count| count.checked_mul(ATTACHMENT_DIRECTORY_ENTRY_BYTES))
        .ok_or_else(|| preflight_error("CZI attachment directory size overflows"))?;
    if entries_bytes > segment.size - ATTACHMENT_DIRECTORY_FIXED_BYTES {
        return Err(preflight_error(
            "CZI attachment directory payload exceeds its declared segment size",
        ));
    }
    Ok(())
}

fn preflight_czi_subblock_reader_with_limits(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    limits: crate::SlideLimits,
) -> Result<SubblockExtent, WsiError> {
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
    for (resource, requested, limit) in [
        (
            "CZI subblock metadata",
            metadata_bytes,
            limits.metadata_value_bytes(),
        ),
        (
            "CZI subblock attachment",
            attachment_bytes,
            limits.metadata_value_bytes(),
        ),
        ("CZI subblock data", data_bytes, limits.encoded_unit_bytes()),
    ] {
        ensure_within(resource, requested, limit)?;
    }
    if metadata_bytes > MAX_SUBBLOCK_SIDE_DATA_BYTES {
        return Err(preflight_error(format!(
            "CZI subblock metadata declares {metadata_bytes} bytes, exceeding the {MAX_SUBBLOCK_SIDE_DATA_BYTES}-byte safety limit"
        )));
    }
    if attachment_bytes > MAX_SUBBLOCK_SIDE_DATA_BYTES {
        return Err(preflight_error(format!(
            "CZI subblock attachment declares {attachment_bytes} bytes, exceeding the {MAX_SUBBLOCK_SIDE_DATA_BYTES}-byte safety limit"
        )));
    }
    if data_bytes > crate::core::limits::MAX_COMPRESSED_INPUT_BYTES {
        return Err(preflight_error(format!(
            "CZI subblock data declares {data_bytes} bytes, exceeding the {}-byte safety limit",
            crate::core::limits::MAX_COMPRESSED_INPUT_BYTES
        )));
    }
    if fixed.get(16..18) != Some(b"DV".as_slice()) {
        return Err(preflight_error("unsupported CZI subblock schema"));
    }
    let dimension_count = u64::from(read_u32(fixed, 44, "subblock dimension count")?);
    if dimension_count > 1_024 {
        return Err(preflight_error(format!(
            "CZI subblock dimension count {dimension_count} exceeds the 1024-dimension safety limit"
        )));
    }
    let header_bytes = subblock_header_bytes(dimension_count)?;
    let actual_bytes = header_bytes
        .checked_add(metadata_bytes)
        .and_then(|value| value.checked_add(data_bytes))
        .and_then(|value| value.checked_add(attachment_bytes))
        .ok_or_else(|| preflight_error("CZI subblock total size overflows"))?;
    if actual_bytes > segment.size {
        return Err(preflight_error(format!(
            "CZI subblock requires {actual_bytes} bytes, exceeding its {}-byte segment",
            segment.size
        )));
    }
    // The segment fits the file, so the data offset cannot overflow.
    let data_offset = segment.fixed_offset + header_bytes + metadata_bytes;
    Ok(SubblockExtent {
        used_bytes: actual_bytes,
        data: ByteRange::new(data_offset, data_bytes),
    })
}

#[cfg(test)]
mod tests;
