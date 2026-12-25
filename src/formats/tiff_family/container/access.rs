use std::path::Path;
use std::sync::Arc;

use super::super::error::{optional_tag, IfdId, TiffParseError};
use super::model::{tags, Endian, Ifd, TagEntry, TagValue, TiffContainer, TiffType};
use super::ndpi_offsets::{fix_offset_ndpi, is_ndpi_data_offset_tag};

impl TiffContainer {
    pub(crate) fn limits(&self) -> crate::SlideLimits {
        self.open_budget.limits()
    }

    /// Perform a positional read using the persistent file handle.
    /// Uses pread(2) on Unix for lock-free concurrent reads (no seek state).
    pub(crate) fn pread(&self, offset: u64, len: u64) -> Result<Vec<u8>, TiffParseError> {
        let end = offset
            .checked_add(len)
            .ok_or(TiffParseError::Bounds { offset, len })?;
        if end > self.file_len {
            return Err(TiffParseError::Bounds { offset, len });
        }

        let len_usize = usize::try_from(len).map_err(|_| TiffParseError::Bounds { offset, len })?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len_usize)
            .map_err(|_| TiffParseError::ResourceLimit {
                resource: "TIFF read allocation",
                requested: len,
                limit: self.file_len,
            })?;
        buf.resize(len_usize, 0);

        self.file
            .read_exact_at(&mut buf, offset)
            .map_err(|source| TiffParseError::Io {
                kind: source.kind(),
                source: Arc::new(source),
                path: Some(self.path.clone()),
            })?;

        Ok(buf)
    }

    /// Raw tag bytes. A lazy value is read once, and the result, including an error, is cached
    /// permanently.
    pub(crate) fn get_bytes(&self, ifd_id: IfdId, tag: u16) -> Result<&[u8], TiffParseError> {
        let (_, entry) = self.tag_entry(ifd_id, tag)?;
        self.entry_bytes(entry)
    }

    fn entry_bytes<'a>(&'a self, entry: &'a TagEntry) -> Result<&'a [u8], TiffParseError> {
        match &entry.value {
            TagValue::Inline(v) => Ok(v.as_bytes()),
            TagValue::Lazy {
                offset,
                byte_len,
                resolved,
            } => {
                let tag_offset = *offset;
                let tag_byte_len = *byte_len;
                let result = resolved.get_or_init(|| self.pread(tag_offset, tag_byte_len));
                result.as_ref().map(|v| v.as_slice()).map_err(|e| e.clone())
            }
        }
    }

    pub(crate) fn get_u32(&self, ifd_id: IfdId, tag: u16) -> Result<u32, TiffParseError> {
        let (ifd_offset, tiff_type, bytes) = self.single_value(ifd_id, tag)?;
        match tiff_type {
            TiffType::Byte => Ok(bytes[0] as u32),
            TiffType::Short => Ok(read_u16(self.endian, bytes) as u32),
            TiffType::Long => Ok(read_u32(self.endian, bytes)),
            _ => Err(invalid_tag(
                ifd_offset,
                tag,
                format!("get_u32 expects BYTE/SHORT/LONG, got {:?}", tiff_type),
            )),
        }
    }

    pub(crate) fn get_u64(&self, ifd_id: IfdId, tag: u16) -> Result<u64, TiffParseError> {
        let (ifd_offset, tiff_type, bytes) = self.single_value(ifd_id, tag)?;
        match tiff_type {
            TiffType::Byte => Ok(bytes[0] as u64),
            TiffType::Short => Ok(read_u16(self.endian, bytes) as u64),
            TiffType::Long => {
                let val = read_u32(self.endian, bytes) as u64;
                Ok(self.fix_ndpi_data_offset(ifd_offset, tag, val))
            }
            TiffType::Long8 => Ok(read_u64(self.endian, bytes)),
            _ => Err(invalid_tag(
                ifd_offset,
                tag,
                format!("get_u64 expects BYTE/SHORT/LONG/LONG8, got {:?}", tiff_type),
            )),
        }
    }

    pub(crate) fn get_f64(&self, ifd_id: IfdId, tag: u16) -> Result<f64, TiffParseError> {
        let (ifd_offset, tiff_type, bytes) = self.single_value(ifd_id, tag)?;
        let value = match tiff_type {
            TiffType::Float => f32::from_bits(read_u32(self.endian, bytes)) as f64,
            TiffType::Double => f64::from_bits(read_u64(self.endian, bytes)),
            TiffType::Rational | TiffType::SRational => {
                let num = read_u32(self.endian, bytes);
                let den = read_u32(self.endian, &bytes[4..]);
                if den == 0 {
                    return Err(invalid_tag(
                        ifd_offset,
                        tag,
                        "rational denominator must be nonzero".to_string(),
                    ));
                }
                if tiff_type == TiffType::SRational {
                    num as i32 as f64 / den as i32 as f64
                } else {
                    num as f64 / den as f64
                }
            }
            _ => {
                return Err(invalid_tag(
                    ifd_offset,
                    tag,
                    format!(
                        "get_f64 expects FLOAT/DOUBLE/RATIONAL/SRATIONAL, got {:?}",
                        tiff_type
                    ),
                ));
            }
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(invalid_tag(
                ifd_offset,
                tag,
                "floating-point value must be finite".to_string(),
            ))
        }
    }

    pub(crate) fn get_string(&self, ifd_id: IfdId, tag: u16) -> Result<&str, TiffParseError> {
        let (ifd_offset, entry) = self.tag_entry(ifd_id, tag)?;
        if entry.tiff_type != TiffType::Ascii {
            return Err(invalid_tag(
                ifd_offset,
                tag,
                format!("get_string expects ASCII, got {:?}", entry.tiff_type),
            ));
        }
        let bytes = self.entry_bytes(entry)?;
        let trimmed = match bytes.iter().position(|&b| b == 0) {
            Some(pos) => &bytes[..pos],
            None => bytes,
        };
        std::str::from_utf8(trimmed).map_err(|e| {
            invalid_tag(
                ifd_offset,
                tag,
                format!("invalid UTF-8 in ASCII tag: {}", e),
            )
        })
    }

    fn tag_entry(&self, ifd_id: IfdId, tag: u16) -> Result<(u64, &TagEntry), TiffParseError> {
        let ifd = self.ifd_by_id(ifd_id)?;
        let entry = ifd.tags.get(&tag).ok_or(TiffParseError::TagNotFound {
            ifd_offset: ifd.offset,
            tag,
        })?;
        Ok((ifd.offset, entry))
    }

    fn single_value(
        &self,
        ifd_id: IfdId,
        tag: u16,
    ) -> Result<(u64, TiffType, &[u8]), TiffParseError> {
        let (ifd_offset, entry) = self.tag_entry(ifd_id, tag)?;
        if entry.count != 1 {
            return Err(invalid_tag(
                ifd_offset,
                tag,
                format!("expected count=1, got {}", entry.count),
            ));
        }
        let bytes = self.entry_bytes(entry)?;
        Ok((ifd_offset, entry.tiff_type, bytes))
    }

    /// IFD and IFD8 are the offset types used for SubIFDs.
    pub(crate) fn get_u64_array(&self, ifd_id: IfdId, tag: u16) -> Result<&[u64], TiffParseError> {
        let (ifd_offset, entry) = self.tag_entry(ifd_id, tag)?;

        if let Some(cached) = entry.decoded_u64.get() {
            return Ok(cached.as_slice());
        }

        let bytes = self.entry_bytes(entry)?;
        let count = entry.count as usize;

        let decoded: Vec<u64> = match entry.tiff_type {
            TiffType::Short => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .take(count)
                .map(|c| read_u16(self.endian, c) as u64)
                .collect(),
            TiffType::Long | TiffType::Ifd => bytes
                .as_chunks::<4>()
                .0
                .iter()
                .take(count)
                .map(|c| read_u32(self.endian, c) as u64)
                .map(|value| self.fix_ndpi_data_offset(ifd_offset, tag, value))
                .collect(),
            TiffType::Long8 | TiffType::Ifd8 => bytes
                .as_chunks::<8>()
                .0
                .iter()
                .take(count)
                .map(|c| read_u64(self.endian, c))
                .collect(),
            _ => {
                return Err(invalid_tag(
                    ifd_offset,
                    tag,
                    format!(
                        "get_u64_array expects SHORT/LONG/LONG8/IFD/IFD8, got {:?}",
                        entry.tiff_type
                    ),
                ));
            }
        };

        Ok(entry.decoded_u64.get_or_init(|| decoded).as_slice())
    }

    /// The value all samples share in a tag stored once or once per sample.
    /// `None` when the tag is absent; differing values are an error.
    pub(crate) fn get_uniform_u64(
        &self,
        ifd_id: IfdId,
        tag: u16,
    ) -> Result<Option<u64>, TiffParseError> {
        let Some((ifd_offset, entry)) = optional_tag(self.tag_entry(ifd_id, tag))? else {
            return Ok(None);
        };
        // SamplesPerPixel is a SHORT, so reject longer arrays before reading them.
        if entry.count == 0 || entry.count > u64::from(u16::MAX) {
            return Err(invalid_tag(
                ifd_offset,
                tag,
                format!("expected one value or one per sample, got {}", entry.count),
            ));
        }
        let width = entry.tiff_type.byte_size() as usize;
        let (first, rest) = self.entry_bytes(entry)?.split_at(width);
        let value = match entry.tiff_type {
            TiffType::Byte => u64::from(first[0]),
            TiffType::Short => u64::from(read_u16(self.endian, first)),
            TiffType::Long => u64::from(read_u32(self.endian, first)),
            TiffType::Long8 => read_u64(self.endian, first),
            _ => {
                return Err(invalid_tag(
                    ifd_offset,
                    tag,
                    format!(
                        "get_uniform_u64 expects BYTE/SHORT/LONG/LONG8, got {:?}",
                        entry.tiff_type
                    ),
                ));
            }
        };
        if rest.chunks_exact(width).any(|other| other != first) {
            return Err(invalid_tag(
                ifd_offset,
                tag,
                "samples have mixed values".to_string(),
            ));
        }
        Ok(Some(value))
    }

    /// 8 when BitsPerSample is absent.
    pub(crate) fn bits_per_sample(&self, ifd_id: IfdId) -> Result<u64, TiffParseError> {
        Ok(self
            .get_uniform_u64(ifd_id, tags::BITS_PER_SAMPLE)?
            .unwrap_or(8))
    }

    /// 1 (unsigned integer) when SampleFormat is absent.
    pub(crate) fn sample_format(&self, ifd_id: IfdId) -> Result<u64, TiffParseError> {
        Ok(self
            .get_uniform_u64(ifd_id, tags::SAMPLE_FORMAT)?
            .unwrap_or(1))
    }

    pub(crate) fn path(&self) -> &Path {
        self.path.as_ref()
    }

    /// In bytes, measured when the file was opened.
    pub(crate) fn file_len(&self) -> u64 {
        self.file_len
    }

    pub(crate) fn endian(&self) -> Endian {
        self.endian
    }

    pub(crate) fn is_bigtiff(&self) -> bool {
        self.bigtiff
    }

    pub(crate) fn is_ndpi(&self) -> bool {
        self.ndpi
    }

    #[cfg(test)]
    pub(crate) fn ifd_count(&self) -> usize {
        self.ifds.len()
    }

    pub(crate) fn top_ifds(&self) -> &[IfdId] {
        &self.top_ifds
    }

    pub(crate) fn ifd_by_id(&self, id: IfdId) -> Result<&Ifd, TiffParseError> {
        self.ifds.get(&id).ok_or(TiffParseError::IfdNotFound(id))
    }

    pub(crate) fn sub_ifds(&self, parent: IfdId) -> &[IfdId] {
        self.sub_ifds.get(&parent).map_or(&[], Vec::as_slice)
    }

    /// Only NDPI strip and tile offsets are repaired; any other value is returned as is.
    fn fix_ndpi_data_offset(&self, ifd_offset: u64, tag: u16, raw_offset: u64) -> u64 {
        if !self.ndpi || !is_ndpi_data_offset_tag(tag) {
            return raw_offset;
        }
        let fixed = fix_offset_ndpi(ifd_offset, raw_offset);
        for candidate in [
            raw_offset,
            raw_offset.saturating_sub(1),
            fixed,
            fixed.saturating_sub(1),
        ] {
            if candidate < self.file_len && self.looks_like_jpeg_soi(candidate) {
                return candidate;
            }
        }
        fixed
    }

    fn looks_like_jpeg_soi(&self, offset: u64) -> bool {
        self.pread(offset, 2)
            .is_ok_and(|bytes| bytes.as_slice() == [0xFF, 0xD8])
    }
}

fn invalid_tag(ifd_offset: u64, tag: u16, message: String) -> TiffParseError {
    TiffParseError::InvalidTag {
        ifd_offset,
        tag,
        message,
    }
}

pub(super) fn read_u16(endian: Endian, bytes: &[u8]) -> u16 {
    let raw = [bytes[0], bytes[1]];
    match endian {
        Endian::Little => u16::from_le_bytes(raw),
        Endian::Big => u16::from_be_bytes(raw),
    }
}

pub(super) fn read_u32(endian: Endian, bytes: &[u8]) -> u32 {
    let raw = [bytes[0], bytes[1], bytes[2], bytes[3]];
    match endian {
        Endian::Little => u32::from_le_bytes(raw),
        Endian::Big => u32::from_be_bytes(raw),
    }
}

pub(super) fn read_u64(endian: Endian, bytes: &[u8]) -> u64 {
    let raw = [
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ];
    match endian {
        Endian::Little => u64::from_le_bytes(raw),
        Endian::Big => u64::from_be_bytes(raw),
    }
}
