use super::*;

pub(super) fn write_u16(buf: &mut Vec<u8>, endian: Endian, val: u16) {
    match endian {
        Endian::Little => buf.extend_from_slice(&val.to_le_bytes()),
        Endian::Big => buf.extend_from_slice(&val.to_be_bytes()),
    }
}

pub(super) fn write_u32(buf: &mut Vec<u8>, endian: Endian, val: u32) {
    match endian {
        Endian::Little => buf.extend_from_slice(&val.to_le_bytes()),
        Endian::Big => buf.extend_from_slice(&val.to_be_bytes()),
    }
}

pub(super) fn write_u64(buf: &mut Vec<u8>, endian: Endian, val: u64) {
    match endian {
        Endian::Little => buf.extend_from_slice(&val.to_le_bytes()),
        Endian::Big => buf.extend_from_slice(&val.to_be_bytes()),
    }
}

pub(super) struct SyntheticEntry {
    pub(super) tag: u16,
    pub(super) tiff_type: u16,
    pub(super) count: u64,
    /// Used when the value fits the entry slot, 4 bytes in classic TIFF and 8 in BigTIFF.
    pub(super) inline_data: Option<Vec<u8>>,
    pub(super) out_of_line_data: Option<Vec<u8>>,
}

pub(super) fn make_classic_tiff_single(endian: Endian, entries: &[SyntheticEntry]) -> Vec<u8> {
    let mut buf = Vec::new();
    match endian {
        Endian::Little => buf.extend_from_slice(b"II"),
        Endian::Big => buf.extend_from_slice(b"MM"),
    }
    write_u16(&mut buf, endian, 42);
    let ifd_offset = 8u32;
    write_u32(&mut buf, endian, ifd_offset);

    let entry_count = entries.len() as u16;
    write_u16(&mut buf, endian, entry_count);

    let mut ool_offset = 8u64 + 2 + (entries.len() as u64 * 12) + 4;

    let mut ool_chunks: Vec<(u64, Vec<u8>)> = Vec::new();

    for entry in entries {
        write_u16(&mut buf, endian, entry.tag);
        write_u16(&mut buf, endian, entry.tiff_type);
        write_u32(&mut buf, endian, entry.count as u32);

        let type_size = TiffType::from_u16(entry.tiff_type)
            .map(|t| t.byte_size())
            .unwrap_or(1);
        let total_bytes = entry.count * type_size;

        if total_bytes <= 4 {
            let data = entry.inline_data.as_deref().unwrap_or(&[]);
            let mut slot = [0u8; 4];
            let copy_len = data.len().min(4);
            slot[..copy_len].copy_from_slice(&data[..copy_len]);
            buf.extend_from_slice(&slot);
        } else {
            let data = entry
                .out_of_line_data
                .as_ref()
                .expect("out-of-line entry must have out_of_line_data");
            write_u32(&mut buf, endian, ool_offset as u32);
            ool_chunks.push((ool_offset, data.clone()));
            ool_offset += data.len() as u64;
        }
    }

    write_u32(&mut buf, endian, 0);

    for (_offset, data) in &ool_chunks {
        buf.extend_from_slice(data);
    }

    buf
}

pub(super) fn make_bigtiff_single(endian: Endian, entries: &[SyntheticEntry]) -> Vec<u8> {
    let mut buf = Vec::new();
    match endian {
        Endian::Little => buf.extend_from_slice(b"II"),
        Endian::Big => buf.extend_from_slice(b"MM"),
    }
    write_u16(&mut buf, endian, 43);
    write_u16(&mut buf, endian, 8);
    write_u16(&mut buf, endian, 0);
    let ifd_offset = 16u64;
    write_u64(&mut buf, endian, ifd_offset);

    let entry_count = entries.len() as u64;
    write_u64(&mut buf, endian, entry_count);

    let mut ool_offset = 16u64 + 8 + (entries.len() as u64 * 20) + 8;

    let mut ool_chunks: Vec<(u64, Vec<u8>)> = Vec::new();

    for entry in entries {
        write_u16(&mut buf, endian, entry.tag);
        write_u16(&mut buf, endian, entry.tiff_type);
        write_u64(&mut buf, endian, entry.count);

        let type_size = TiffType::from_u16(entry.tiff_type)
            .map(|t| t.byte_size())
            .unwrap_or(1);
        let total_bytes = entry.count * type_size;

        if total_bytes <= 8 {
            let data = entry.inline_data.as_deref().unwrap_or(&[]);
            let mut slot = [0u8; 8];
            let copy_len = data.len().min(8);
            slot[..copy_len].copy_from_slice(&data[..copy_len]);
            buf.extend_from_slice(&slot);
        } else {
            let data = entry
                .out_of_line_data
                .as_ref()
                .expect("out-of-line entry must have out_of_line_data");
            write_u64(&mut buf, endian, ool_offset);
            ool_chunks.push((ool_offset, data.clone()));
            ool_offset += data.len() as u64;
        }
    }

    write_u64(&mut buf, endian, 0);

    for (_offset, data) in &ool_chunks {
        buf.extend_from_slice(data);
    }

    buf
}

pub(super) fn write_tiff_tempfile(data: &[u8]) -> tempfile::NamedTempFile {
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(data).unwrap();
    tmp.flush().unwrap();
    tmp
}
