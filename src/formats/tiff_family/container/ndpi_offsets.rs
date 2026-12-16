use std::path::Path;

use super::super::error::TiffParseError;
use super::model::tags;
use super::parse::ParseReader;

// ── NDPI offset fixup ──────────────────────────────────────────────

/// NDPI stores >4GB offsets using only the low 32 bits in classic TIFF fields.
/// Heuristic: reconstruct high bits from the IFD's own offset.
/// Ported from the established tifflike offset-reconstruction behavior.
pub(super) fn fix_offset_ndpi(diroff: u64, offset: u64) -> u64 {
    let mut result = (diroff & !u64::from(u32::MAX)) | (offset & u64::from(u32::MAX));
    if result >= diroff {
        result = result.saturating_sub(u64::from(u32::MAX) + 1).min(result);
    }
    result
}

/// File offset of the high word NDPI keeps for entry `index` of the classic
/// directory at `ifd_offset`. The words, one per entry and in entry order,
/// follow the 2-byte entry count, the 12-byte entries and the 8-byte
/// next-directory pointer. `None` when the offset overflows.
pub(super) fn ndpi_value_high_word_offset(
    ifd_offset: u64,
    entry_count: u64,
    index: u64,
) -> Option<u64> {
    ifd_offset
        .checked_add(2)?
        .checked_add(entry_count.checked_mul(12)?)?
        .checked_add(8)?
        .checked_add(index.checked_mul(4)?)
}

/// The strip byte count that `high` makes of the `low` word stored in the
/// directory entry, when `high` is set and that many bytes fit in the file.
/// A directory without the table of high words has unrelated bytes there; in
/// a file that is not larger than 4 GiB no nonzero high word can fit.
pub(super) fn ndpi_extended_byte_count(low: u32, high: u32, file_len: u64) -> Option<u64> {
    if high == 0 {
        return None;
    }
    let count = (u64::from(high) << 32) | u64::from(low);
    (count <= file_len).then_some(count)
}

/// Whether `path` has the `.ndpi` extension, in any letter case.
pub(crate) fn is_ndpi_extension(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some(ext) if ext.eq_ignore_ascii_case("ndpi")
    )
}

pub(super) fn is_ndpi_data_offset_tag(tag: u16) -> bool {
    matches!(tag, tags::STRIP_OFFSETS | tags::TILE_OFFSETS)
}

pub(super) fn repair_ndpi_first_ifd_offset(
    reader: &mut ParseReader,
    raw_offset: u64,
    file_len: u64,
) -> Result<u64, TiffParseError> {
    let four_gb = u64::from(u32::MAX) + 1;
    let mut candidate = raw_offset;
    while candidate < file_len {
        if is_plausible_ifd_offset(reader, candidate, file_len)? {
            return Ok(candidate);
        }
        candidate = match candidate.checked_add(four_gb) {
            Some(next) => next,
            None => break,
        };
    }
    if raw_offset >= file_len {
        return Err(TiffParseError::Structure(format!(
            "NDPI first IFD offset {raw_offset} is outside file length {file_len}; file may be truncated"
        )));
    }
    Ok(raw_offset)
}

pub(super) fn is_plausible_ifd_offset(
    reader: &mut ParseReader,
    offset: u64,
    file_len: u64,
) -> Result<bool, TiffParseError> {
    if offset + 2 > file_len {
        return Ok(false);
    }
    reader.seek(offset)?;
    let entry_count = reader.read_u16()? as u64;
    if entry_count == 0 || entry_count > 4096 {
        return Ok(false);
    }
    let ifd_bytes = 2u64
        .checked_add(entry_count.saturating_mul(12))
        .and_then(|value| value.checked_add(8))
        .unwrap_or(u64::MAX);
    Ok(offset.saturating_add(ifd_bytes) <= file_len)
}
