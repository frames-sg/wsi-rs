use super::*;
use crate::core::limits::{checked_product_to_usize, MAX_COMPRESSED_INPUT_BYTES};
use crate::core::positioned_file::PositionedFile;

pub(super) struct CachedMiraxFile {
    pub(super) file: File,
    len: u64,
}

fn cached_file<'a>(
    files: &'a mut HashMap<PathBuf, CachedMiraxFile>,
    path: &Path,
) -> Result<&'a mut CachedMiraxFile, WsiError> {
    if !files.contains_key(path) {
        let file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
        let len = file
            .metadata()
            .map_err(|source| WsiError::io_with_path(path, source))?
            .len();
        files.insert(path.to_path_buf(), CachedMiraxFile { file, len });
    }
    Ok(files.get_mut(path).expect("MIRAX cached file was inserted"))
}

pub(super) fn read_record_bytes(
    file: &PositionedFile,
    record: &MiraxRecord,
    limit: u64,
) -> Result<Vec<u8>, WsiError> {
    let len = checked_product_to_usize(&[record.len], limit, "MIRAX record")
        .map_err(|message| WsiError::invalid_slide(&record.path, message))?;
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, record.offset)
        .map_err(|source| WsiError::io_with_path(&record.path, source))?;
    Ok(bytes)
}

pub(super) fn open_and_read_record(record: &MiraxRecord, limit: u64) -> Result<Vec<u8>, WsiError> {
    let file =
        File::open(&record.path).map_err(|source| WsiError::io_with_path(&record.path, source))?;
    read_record_bytes(&PositionedFile::new(file), record, limit)
}

pub(super) fn read_jpeg_dimensions_from_record(
    path: &Path,
    quickhash_files: &mut HashMap<PathBuf, CachedMiraxFile>,
    record: &MiraxRecord,
    encoded_unit_bytes: u64,
) -> Result<(u32, u32), WsiError> {
    let file = &mut cached_file(quickhash_files, &record.path)?.file;
    seek_to(file, &record.path, record.offset)?;

    let probe_len = record.len.min(MIRAX_ASSOCIATED_DIMENSION_PROBE_BYTES) as usize;
    let mut probe = vec![0u8; probe_len];
    file.read_exact(&mut probe)
        .map_err(|source| WsiError::io_with_path(&record.path, source))?;
    if let Ok(dimensions) = jpeg_dimensions(&probe) {
        return Ok(dimensions);
    }

    let limit = MAX_COMPRESSED_INPUT_BYTES.min(encoded_unit_bytes);
    jpeg_dimensions(&open_and_read_record(record, limit)?).map_err(|err| {
        WsiError::invalid_slide(
            path,
            format!(
                "failed to derive MIRAX associated JPEG dimensions from {}: {err}",
                record.path.display()
            ),
        )
    })
}

pub(super) fn quickhash_file_part_cached(
    quickhash: &mut Quickhash1,
    files: &mut HashMap<PathBuf, CachedMiraxFile>,
    path: &Path,
    offset: u64,
    len: u64,
) -> Result<(), WsiError> {
    let cached = cached_file(files, path)?;
    let file_len = cached.len;
    let file = &mut cached.file;
    let range_end = offset.checked_add(len).ok_or_else(|| {
        WsiError::io_with_path(
            path,
            std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("MIRAX quickhash range offset {offset} plus {len} bytes overflows"),
            ),
        )
    })?;
    if range_end > file_len {
        return Err(WsiError::io_with_path(
            path,
            std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!(
                    "MIRAX quickhash range at offset {offset} requires {len} bytes, but file length is {file_len}"
                ),
            ),
        ));
    }
    seek_to(file, path, offset)?;

    let mut buf = [0u8; MIRAX_QUICKHASH_READ_BUFFER_BYTES];
    quickhash
        .hash_exact(file, len, &mut buf, |unread| {
            format!(
                "MIRAX quickhash range at offset {offset} requires {len} bytes; {unread} bytes remain unread"
            )
        })
        .map_err(|source| WsiError::io_with_path(path, source))
}

pub(super) fn parse_image_format(value: &str) -> Result<MiraxImageFormat, WsiError> {
    match value {
        "JPEG" => Ok(MiraxImageFormat::Jpeg),
        "PNG" => Ok(MiraxImageFormat::Png),
        "BMP24" => Ok(MiraxImageFormat::Bmp24),
        _ => Err(WsiError::DisplayConversion(format!(
            "unsupported MIRAX image format {value}"
        ))),
    }
}

pub(super) fn bgr_to_rgb(bgr: u32) -> u32 {
    ((bgr << 16) & 0x00FF0000) | (bgr & 0x0000FF00) | ((bgr >> 16) & 0x000000FF)
}

fn required_ini_value<'a>(
    path: &Path,
    group: &'a HashMap<String, String>,
    key: &str,
) -> Result<&'a str, WsiError> {
    group
        .get(key)
        .map(String::as_str)
        .ok_or_else(|| WsiError::invalid_slide(path, format!("missing MIRAX key {key}")))
}

pub(super) fn required_ini_string(
    path: &Path,
    group: &HashMap<String, String>,
    key: &str,
) -> Result<String, WsiError> {
    required_ini_value(path, group, key).map(str::to_owned)
}

pub(super) fn parse_ini_i32(
    path: &Path,
    group: &HashMap<String, String>,
    key: &str,
) -> Result<i32, WsiError> {
    required_ini_value(path, group, key)?
        .parse::<i32>()
        .map_err(|_| WsiError::invalid_slide(path, format!("invalid MIRAX integer for {key}")))
}

pub(super) fn parse_optional_objective_magnification(
    path: &Path,
    group: &HashMap<String, String>,
    key: &str,
) -> Result<Option<i32>, WsiError> {
    let Some(raw) = group.get(key) else {
        return Ok(None);
    };
    let normalized = raw
        .strip_suffix('x')
        .or_else(|| raw.strip_suffix('X'))
        .unwrap_or(raw);
    let value = normalized
        .parse::<i32>()
        .map_err(|_| WsiError::invalid_slide(path, format!("invalid MIRAX integer for {key}")))?;
    Ok((value > 0).then_some(value))
}

pub(super) fn parse_ini_u32(
    path: &Path,
    group: &HashMap<String, String>,
    key: &str,
) -> Result<u32, WsiError> {
    parse_u32_value(path, key, required_ini_value(path, group, key)?)
}

pub(super) fn parse_u32_value(path: &Path, key: &str, value: &str) -> Result<u32, WsiError> {
    value
        .parse::<u32>()
        .map_err(|_| WsiError::invalid_slide(path, format!("invalid MIRAX integer for {key}")))
}

pub(super) fn parse_ini_f64(
    path: &Path,
    group: &HashMap<String, String>,
    key: &str,
) -> Result<f64, WsiError> {
    let value = required_ini_value(path, group, key)?
        .parse::<f64>()
        .map_err(|_| WsiError::invalid_slide(path, format!("invalid MIRAX float for {key}")))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(WsiError::invalid_slide(
            path,
            format!("non-finite MIRAX float for {key}"),
        ))
    }
}

pub(super) fn read_exact_string(
    file: &mut File,
    path: &Path,
    len: usize,
) -> Result<String, WsiError> {
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)
        .map_err(|source| WsiError::io_with_path(path, source))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(super) fn seek_to(file: &mut impl Seek, path: &Path, offset: u64) -> Result<(), WsiError> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|source| WsiError::io_with_path(path, source))?;
    Ok(())
}

pub(super) fn read_i32_le(file: &mut impl Read, path: &Path) -> Result<i32, WsiError> {
    let mut buf = [0u8; 4];
    file.read_exact(&mut buf)
        .map_err(|source| WsiError::io_with_path(path, source))?;
    Ok(i32::from_le_bytes(buf))
}

pub(super) fn read_u32_le(file: &mut impl Read, path: &Path) -> Result<u32, WsiError> {
    let value = read_i32_le(file, path)?;
    if value < 0 {
        return Err(WsiError::invalid_slide(
            path,
            format!("negative MIRAX pointer value {value}"),
        ));
    }
    Ok(value as u32)
}

pub(super) fn fmt_key(fmt: &str, value: i32) -> String {
    fmt.replacen("%d", &value.to_string(), 1)
}

pub(super) fn fmt_key2(fmt: &str, value1: i32, value2: i32) -> String {
    fmt.replacen("%d", &value1.to_string(), 1)
        .replacen("%d", &value2.to_string(), 1)
}
