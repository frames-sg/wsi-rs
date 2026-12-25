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
    preflight_czi_reader_with_limits(&mut file, file_len, limits)
        .map_err(|error| with_slide_path(path, error))?;
    Ok(identity)
}

pub(super) fn preflight_czi_open_subblock_extent(
    path: &Path,
    file: &mut File,
    offset: u64,
    limits: crate::SlideLimits,
) -> Result<(FileIdentity, SubblockExtent), WsiError> {
    let identity = FileIdentity::from_open_file(path, file)?;
    let file_len = file.metadata()?.len();
    let extent = preflight_czi_subblock_reader_with_limits(file, file_len, offset, limits)
        .map_err(|error| with_slide_path(path, error))?;
    Ok((identity, extent))
}

/// Names the slide in a preflight error. A `ResourceLimit` stays typed.
pub(super) fn with_slide_path(path: &Path, error: WsiError) -> WsiError {
    match error {
        WsiError::ResourceLimit { .. } => error,
        error => WsiError::invalid_slide(path, error.to_string()),
    }
}

pub(super) fn preflight_czi_reader_with_limits(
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

pub(super) fn preflight_czi_subblock_reader_with_limits(
    reader: &mut (impl Read + Seek),
    file_len: u64,
    offset: u64,
    limits: crate::SlideLimits,
) -> Result<SubblockExtent, WsiError> {
    let header = read_subblock_header(reader, file_len, offset)?;
    // Configured budgets come first so exceeding one stays a `ResourceLimit`.
    for (resource, requested, limit) in [
        (
            "CZI subblock metadata",
            header.metadata_bytes,
            limits.metadata_value_bytes(),
        ),
        (
            "CZI subblock attachment",
            header.attachment_bytes,
            limits.metadata_value_bytes(),
        ),
        (
            "CZI subblock data",
            header.data_bytes,
            limits.encoded_unit_bytes(),
        ),
    ] {
        ensure_within(resource, requested, limit)?;
    }
    header.extent()
}

#[cfg(test)]
mod tests;
