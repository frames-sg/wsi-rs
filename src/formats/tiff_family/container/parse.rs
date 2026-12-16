use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use tracing::debug;

use crate::core::limits::{ensure_within, entry_bytes};
use crate::core::registry::OpenBudget;

use super::super::error::{optional_tag, IfdId, TiffParseError};
use super::access::{read_u16, read_u32, read_u64};
use super::model::{tags, Endian, Ifd, TagEntry, TiffContainer, TiffType};
use super::ndpi_offsets::{
    fix_offset_ndpi, is_ndpi_extension, ndpi_extended_byte_count, ndpi_value_high_word_offset,
    repair_ndpi_first_ifd_offset,
};

/// Maximum number of entries allowed in a single IFD. Prevents DoS from crafted
/// BigTIFF files with huge entry counts.
const MAX_IFD_ENTRIES: u64 = 100_000;
const MAX_TOTAL_IFD_ENTRIES: u64 = 2_000_000;

/// Maximum byte size for a single tag payload read. Prevents OOM from crafted
/// tags with enormous count × type_size products.
const MAX_TAG_PAYLOAD: u64 = 16 * 1024 * 1024;
const MAX_TOTAL_TAG_PAYLOAD: u64 = 128 * 1024 * 1024;

// ── ParseReader (used only during open()) ──────────────────────────

/// Sequential reader used during TiffContainer::open().
/// Wraps a BufReader and provides endian-aware reading.
/// Dropped when open() returns; not stored on TiffContainer.
pub(super) struct ParseReader {
    reader: std::io::BufReader<std::fs::File>,
    endian: Endian,
    bigtiff: bool,
}

impl ParseReader {
    pub(super) fn new(file: std::fs::File, endian: Endian, bigtiff: bool) -> Self {
        ParseReader {
            reader: std::io::BufReader::new(file),
            endian,
            bigtiff,
        }
    }

    pub(super) fn read_u16(&mut self) -> Result<u16, TiffParseError> {
        Ok(read_u16(self.endian, &self.read_array::<2>()?))
    }

    pub(super) fn read_u32(&mut self) -> Result<u32, TiffParseError> {
        Ok(read_u32(self.endian, &self.read_array::<4>()?))
    }

    pub(super) fn read_u64(&mut self) -> Result<u64, TiffParseError> {
        Ok(read_u64(self.endian, &self.read_array::<8>()?))
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], TiffParseError> {
        use std::io::Read;
        let mut bytes = [0u8; N];
        self.reader.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    pub(super) fn read_bytes(&mut self, len: usize) -> Result<Vec<u8>, TiffParseError> {
        use std::io::Read;
        let mut buf = vec![0u8; len];
        self.reader.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub(super) fn seek(&mut self, offset: u64) -> Result<(), TiffParseError> {
        use std::io::{Seek, SeekFrom};
        self.reader.seek(SeekFrom::Start(offset))?;
        Ok(())
    }
}

impl TiffContainer {
    pub(crate) fn open_with_budget(
        path: impl AsRef<Path>,
        open_budget: Arc<OpenBudget>,
    ) -> Result<Self, TiffParseError> {
        let started = Instant::now();
        let path = path.as_ref();
        let file = std::fs::File::open(path)?;
        let metadata = file.metadata()?;
        let file_len = metadata.len();

        // We need at least 8 bytes for a classic TIFF header
        if file_len < 8 {
            return Err(TiffParseError::Structure(format!(
                "file too small for TIFF header: {} bytes",
                file_len
            )));
        }

        // Parse header with a sequential reader
        let mut reader = ParseReader::new(file, Endian::Little, false); // endian TBD

        // Read byte order mark
        let bom = reader.read_bytes(2)?;
        let endian = match (bom[0], bom[1]) {
            (b'I', b'I') => Endian::Little,
            (b'M', b'M') => Endian::Big,
            _ => {
                return Err(TiffParseError::Structure(format!(
                    "invalid TIFF byte order marker: [{:#04x}, {:#04x}]",
                    bom[0], bom[1]
                )));
            }
        };
        reader.endian = endian;

        // Read magic number
        let magic = reader.read_u16()?;
        let bigtiff = match magic {
            42 => false,
            43 => true,
            _ => {
                return Err(TiffParseError::Structure(format!(
                    "invalid TIFF magic number: {} (expected 42 or 43)",
                    magic
                )));
            }
        };
        reader.bigtiff = bigtiff;

        // BigTIFF: validate offset size and reserved field
        if bigtiff {
            let offset_size = reader.read_u16()?;
            if offset_size != 8 {
                return Err(TiffParseError::Structure(format!(
                    "invalid BigTIFF offset size: {} (expected 8)",
                    offset_size
                )));
            }
            let reserved = reader.read_u16()?;
            if reserved != 0 {
                return Err(TiffParseError::Structure(format!(
                    "invalid BigTIFF reserved field: {} (expected 0)",
                    reserved
                )));
            }
        }

        let initial_ndpi = is_ndpi_extension(path);

        // Read first IFD offset
        let raw_first_ifd_offset = if bigtiff {
            reader.read_u64()?
        } else {
            reader.read_u32()? as u64
        };
        let first_ifd_offset = if initial_ndpi && !bigtiff {
            repair_ndpi_first_ifd_offset(&mut reader, raw_first_ifd_offset, file_len)?
        } else {
            raw_first_ifd_offset
        };

        let path_arc = Arc::new(path.to_path_buf());

        // Re-open a dedicated handle for pread (the parse reader consumes
        // its File and we don't want to share seek state).
        let pread_file = std::fs::File::open(path)?;

        let mut container = TiffContainer {
            path: path_arc,
            file_len,
            file: pread_file,
            #[cfg(windows)]
            pread_lock: std::sync::Mutex::new(()),
            endian,
            bigtiff,
            ndpi: initial_ndpi,
            top_ifds: Vec::new(),
            ifds: HashMap::new(),
            sub_ifds: HashMap::new(),
            parsed_ifd_entries: 0,
            declared_tag_payload_bytes: 0,
            open_budget,
        };

        // Walk the IFD chain
        container.walk_ifd_chain(&mut reader, first_ifd_offset)?;
        // NDPI never uses SubIFDs, and its offset fixups do not apply to them.
        if !container.ndpi {
            container.walk_sub_ifds(&mut reader)?;
        }

        debug!(
            path = %path.display(),
            file_len = container.file_len,
            top_ifd_count = container.top_ifds.len(),
            ifd_count = container.ifds.len(),
            bigtiff = container.bigtiff,
            ndpi = container.ndpi,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "parsed TIFF container"
        );

        Ok(container)
    }

    // ── IFD chain walking ──────────────────────────────────────

    fn walk_ifd_chain(
        &mut self,
        reader: &mut ParseReader,
        first_ifd_offset: u64,
    ) -> Result<(), TiffParseError> {
        let mut ifd_offset = first_ifd_offset;
        let mut is_first = true;

        while ifd_offset != 0 {
            check_ifd_count(self.ifds.len())?;

            // Main-chain loop detection
            let ifd_id = IfdId(ifd_offset);
            if self.ifds.contains_key(&ifd_id) {
                return Err(TiffParseError::Structure(format!(
                    "IFD chain loop: offset {} already visited",
                    ifd_offset
                )));
            }

            let ifd_owner_bytes = self.reserve_ifd_slot()?;
            self.top_ifds
                .try_reserve(1)
                .map_err(|_| self.index_allocation_failed("TIFF IFD index", ifd_owner_bytes))?;

            let (ifd, next_offset) = self.parse_ifd(reader, ifd_offset)?;

            // NDPI detection: tag 65420 in first IFD
            if is_first && ifd.tags.contains_key(&tags::NDPI_MARKER) {
                self.ndpi = true;
            }
            is_first = false;

            self.top_ifds.push(ifd_id);
            self.ifds.insert(ifd_id, ifd);

            ifd_offset = next_offset;
        }

        Ok(())
    }

    /// Parse the SubIFDs (tag 330) of every top-level IFD. Only one level is
    /// followed: SubIFDs of SubIFDs and next-IFD pointers inside SubIFDs are
    /// ignored, matching how pyramidal OME-TIFF writers use the tag.
    fn walk_sub_ifds(&mut self, reader: &mut ParseReader) -> Result<(), TiffParseError> {
        for parent in self.top_ifds.clone() {
            let Some(offsets) = optional_tag(self.get_u64_array(parent, tags::SUB_IFDS))? else {
                continue;
            };
            let offsets = offsets.to_vec();
            if offsets.is_empty() {
                continue;
            }

            let children_bytes = entry_bytes::<IfdId>(offsets.len());
            self.open_budget.retain_index(children_bytes)?;
            let mut children = Vec::new();
            children
                .try_reserve_exact(offsets.len())
                .map_err(|_| self.index_allocation_failed("TIFF SubIFD index", children_bytes))?;

            for offset in offsets {
                check_ifd_count(self.ifds.len())?;
                let ifd_id = IfdId(offset);
                if offset == 0 || self.ifds.contains_key(&ifd_id) {
                    return Err(TiffParseError::Structure(format!(
                        "SubIFD offset {offset} of {parent} is zero or already parsed"
                    )));
                }
                self.reserve_ifd_slot()?;
                let (ifd, _next_offset) = self.parse_ifd(reader, offset)?;
                self.ifds.insert(ifd_id, ifd);
                children.push(ifd_id);
            }
            self.sub_ifds.insert(parent, children);
        }
        Ok(())
    }

    /// Charge one IFD arena slot to the open budget and reserve it.
    /// Returns the bytes charged so callers can report further reservations.
    fn reserve_ifd_slot(&mut self) -> Result<u64, TiffParseError> {
        let ifd_owner_bytes =
            u64::try_from(std::mem::size_of::<IfdId>() + std::mem::size_of::<(IfdId, Ifd)>())
                .unwrap_or(u64::MAX);
        self.open_budget.retain_index(ifd_owner_bytes)?;
        self.ifds
            .try_reserve(1)
            .map_err(|_| self.index_allocation_failed("TIFF IFD index", ifd_owner_bytes))?;
        Ok(ifd_owner_bytes)
    }

    /// The error for a failed allocation of `requested` bytes of `resource`,
    /// which the open budget had admitted.
    fn index_allocation_failed(&self, resource: &'static str, requested: u64) -> TiffParseError {
        TiffParseError::ResourceLimit {
            resource,
            requested,
            limit: self.open_budget.limits().tile_index_bytes(),
        }
    }

    /// Parse a single IFD at the given offset. Returns the Ifd and the next-IFD offset.
    fn parse_ifd(
        &mut self,
        reader: &mut ParseReader,
        offset: u64,
    ) -> Result<(Ifd, u64), TiffParseError> {
        reader.seek(offset)?;

        // Read entry count
        let entry_count: u64 = if self.bigtiff {
            reader.read_u64()?
        } else {
            reader.read_u16()? as u64
        };

        if entry_count > MAX_IFD_ENTRIES {
            return Err(TiffParseError::Structure(format!(
                "IFD entry count {} exceeds maximum {}",
                entry_count, MAX_IFD_ENTRIES
            )));
        }
        self.parsed_ifd_entries = self
            .parsed_ifd_entries
            .checked_add(entry_count)
            .ok_or_else(|| {
                TiffParseError::Structure("aggregate TIFF IFD entry count overflow".into())
            })?;
        if self.parsed_ifd_entries > MAX_TOTAL_IFD_ENTRIES {
            return Err(TiffParseError::Structure(format!(
                "aggregate TIFF IFD entry count exceeds {MAX_TOTAL_IFD_ENTRIES}"
            )));
        }

        let slot_size: u64 = if self.bigtiff { 8 } else { 4 };
        let tags_index_bytes = entry_bytes::<(u16, TagEntry)>(entry_count);
        self.open_budget.retain_index(tags_index_bytes)?;
        let mut tags_map = HashMap::new();
        tags_map
            .try_reserve(usize::try_from(entry_count).unwrap_or(usize::MAX))
            .map_err(|_| self.index_allocation_failed("TIFF tag index", tags_index_bytes))?;

        // Entry index and low word of a single LONG strip byte count.
        let mut strip_byte_count_low = None;
        for index in 0..entry_count {
            let tag_id = reader.read_u16()?;
            let type_id = reader.read_u16()?;

            let count: u64 = if self.bigtiff {
                reader.read_u64()?
            } else {
                reader.read_u32()? as u64
            };

            // Read the value/offset slot as raw bytes
            let slot_bytes = reader.read_bytes(slot_size as usize)?;

            // Try to interpret the type
            let tiff_type = match TiffType::from_u16(type_id) {
                Some(t) => t,
                None => {
                    // Unknown type: skip this entry
                    continue;
                }
            };

            let total_bytes = count.checked_mul(tiff_type.byte_size()).ok_or_else(|| {
                TiffParseError::InvalidTag {
                    ifd_offset: offset,
                    tag: tag_id,
                    message: format!(
                        "payload too large: count={}, type_size={}",
                        count,
                        tiff_type.byte_size()
                    ),
                }
            })?;

            let limits = self.open_budget.limits();
            let is_index = is_tiff_index_tag(tag_id);
            let (resource, configured_value_limit) = if is_index {
                ("tile/frame index", limits.tile_index_bytes())
            } else {
                ("individual metadata value", limits.metadata_value_bytes())
            };
            ensure_within(
                resource,
                total_bytes,
                MAX_TAG_PAYLOAD.min(configured_value_limit),
            )?;
            if is_index {
                self.open_budget.retain_index(total_bytes)?;
            } else {
                self.open_budget.retain_metadata(total_bytes)?;
            }
            self.declared_tag_payload_bytes = self
                .declared_tag_payload_bytes
                .checked_add(total_bytes)
                .ok_or_else(|| TiffParseError::InvalidTag {
                    ifd_offset: offset,
                    tag: tag_id,
                    message: "aggregate TIFF tag payload length overflow".into(),
                })?;
            if self.declared_tag_payload_bytes > MAX_TOTAL_TAG_PAYLOAD {
                return Err(TiffParseError::InvalidTag {
                    ifd_offset: offset,
                    tag: tag_id,
                    message: format!(
                        "aggregate TIFF tag payload exceeds {MAX_TOTAL_TAG_PAYLOAD} byte limit"
                    ),
                });
            }

            let entry = if total_bytes <= slot_size {
                // Inline
                if tag_id == tags::STRIP_BYTE_COUNTS && tiff_type == TiffType::Long && count == 1 {
                    strip_byte_count_low = Some((index, read_u32(self.endian, &slot_bytes)));
                }
                TagEntry::new_inline(tiff_type, count, &slot_bytes[..total_bytes as usize])
            } else {
                // Out-of-line: interpret slot as offset
                let data_offset = if self.bigtiff {
                    read_u64(self.endian, &slot_bytes)
                } else {
                    let off = read_u32(self.endian, &slot_bytes) as u64;
                    // Apply NDPI fixup for out-of-line classic TIFF offsets
                    if self.ndpi {
                        fix_offset_ndpi(offset, off)
                    } else {
                        off
                    }
                };

                TagEntry::new_lazy(tiff_type, count, data_offset, total_bytes)
            };

            tags_map.insert(tag_id, entry);
        }

        // Read next IFD offset. NDPI stores 8-byte pointers even in classic TIFF.
        let next_offset = if self.bigtiff || self.ndpi {
            reader.read_u64()?
        } else {
            reader.read_u32()? as u64
        };

        // The marker tag covers the first directory of a file that is not
        // named `.ndpi`, which is parsed before the container knows its kind.
        if !self.bigtiff && (self.ndpi || tags_map.contains_key(&tags::NDPI_MARKER)) {
            if let Some((index, low)) = strip_byte_count_low {
                let high_word = ndpi_value_high_word_offset(offset, entry_count, index);
                if let Some(count) = self.ndpi_long_strip_byte_count(reader, high_word, low)? {
                    let bytes = match self.endian {
                        Endian::Little => count.to_le_bytes(),
                        Endian::Big => count.to_be_bytes(),
                    };
                    tags_map.insert(
                        tags::STRIP_BYTE_COUNTS,
                        TagEntry::new_inline(TiffType::Long8, 1, &bytes),
                    );
                }
            }
        }

        let ifd = Ifd {
            id: IfdId(offset),
            offset,
            tags: tags_map,
        };

        Ok((ifd, next_offset))
    }

    /// The byte count of an NDPI strip longer than 4 GiB. NDPI follows each
    /// directory with one 32-bit word per entry, the high half of that
    /// entry's value, so the entry itself holds only the `low` half of such a
    /// count. `None` when the directory has no word at `high_word`, the word
    /// is zero, or the count it makes does not fit in the file.
    fn ndpi_long_strip_byte_count(
        &self,
        reader: &mut ParseReader,
        high_word: Option<u64>,
        low: u32,
    ) -> Result<Option<u64>, TiffParseError> {
        let Some(high_word) = high_word.filter(|&at| at.saturating_add(4) <= self.file_len) else {
            return Ok(None);
        };
        reader.seek(high_word)?;
        let high = reader.read_u32()?;
        Ok(ndpi_extended_byte_count(low, high, self.file_len))
    }
}

/// Global safety limit on parsed IFDs, shared by the main chain and SubIFDs.
fn check_ifd_count(parsed: usize) -> Result<(), TiffParseError> {
    if parsed >= 10_000 {
        return Err(TiffParseError::Structure(
            "too many IFDs (>10000), possible corrupt file".into(),
        ));
    }
    Ok(())
}

fn is_tiff_index_tag(tag: u16) -> bool {
    matches!(
        tag,
        tags::STRIP_OFFSETS
            | tags::STRIP_BYTE_COUNTS
            | tags::TILE_OFFSETS
            | tags::TILE_BYTE_COUNTS
            | tags::SUB_IFDS
    )
}
