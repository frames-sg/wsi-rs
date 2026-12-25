use super::*;

/// TIFF Compression tag values the stripped level reader decodes. Old-style
/// JPEG (6) is excluded: its strips are not self-contained JPEG streams.
const COMPRESSION_NONE: u32 = 1;
const COMPRESSION_LZW: u32 = 5;
const COMPRESSION_JPEG: u32 = 7;
const COMPRESSION_DEFLATE: u32 = 8;
const COMPRESSION_ADOBE_DEFLATE: u32 = 32946;
const COMPRESSION_ZSTD: u32 = 50000;
const COMPRESSION_PACKBITS: u32 = 32773;

/// Applied per strip because each JPEG strip is one frame.
const MAX_JPEG_FRAME_SIDE: u64 = u16::MAX as u64;

/// The image to open as the only level of a TIFF without tiled levels, with its
/// RowsPerStrip clamped to the image height. `None` if the stripped level reader
/// cannot decode the largest image, even when it could decode a smaller one.
pub(super) fn supported_stripped_level(container: &TiffContainer) -> Option<(IfdId, u32)> {
    let ifd_id = primary_stripped_ifd(container)?;
    Some((ifd_id, supported_rows_per_strip(container, ifd_id)?))
}

/// The largest top-level image, taking the first in file order on a tie.
fn primary_stripped_ifd(container: &TiffContainer) -> Option<IfdId> {
    container
        .top_ifds()
        .iter()
        .filter_map(|&ifd_id| {
            let (width, height) = nonzero_dimensions(container, ifd_id)?;
            Some((ifd_id, level_area(width, height)))
        })
        .min_by_key(|&(_, area)| Reverse(area))
        .map(|(ifd_id, _)| ifd_id)
}

/// RowsPerStrip clamped to `height`. The TIFF default for a missing tag is the
/// whole image.
fn rows_per_strip(container: &TiffContainer, ifd_id: IfdId, height: u64) -> Option<u64> {
    match container.get_u64(ifd_id, tags::ROWS_PER_STRIP) {
        Ok(0) => None,
        Ok(rows) => Some(rows.min(height)),
        Err(TiffParseError::TagNotFound { .. }) => Some(height),
        Err(_) => None,
    }
}

/// Clamped RowsPerStrip of `ifd_id` if the stripped level reader can decode it. The
/// reader accepts 8-bit grayscale or RGB at top-left orientation, YCbCr only inside
/// JPEG, and separate sample planes only when uncompressed. Compressed strips are
/// decoded whole, so each must fit the decoded-image limit, though the whole image
/// need not.
fn supported_rows_per_strip(container: &TiffContainer, ifd_id: IfdId) -> Option<u32> {
    let (width, height) = nonzero_dimensions(container, ifd_id)?;
    if width > u64::from(u32::MAX) || height > u64::from(u32::MAX) {
        return None;
    }

    let compression = container
        .get_u32(ifd_id, tags::COMPRESSION)
        .unwrap_or(COMPRESSION_NONE);
    let compressed = matches!(
        compression,
        COMPRESSION_LZW
            | COMPRESSION_DEFLATE
            | COMPRESSION_ADOBE_DEFLATE
            | COMPRESSION_ZSTD
            | COMPRESSION_PACKBITS
    );
    let jpeg = compression == COMPRESSION_JPEG;
    if compression != COMPRESSION_NONE && !compressed && !jpeg {
        return None;
    }

    let samples = container
        .get_u32(ifd_id, tags::SAMPLES_PER_PIXEL)
        .unwrap_or(1);
    let photometric = container
        .get_u32(ifd_id, tags::PHOTOMETRIC)
        .unwrap_or(if samples == 1 { 1 } else { 2 });
    // MinIsWhite is inverted by the raw-sample decoder, which JPEG bypasses.
    let color_supported = match (samples, photometric) {
        (1, 0) => !jpeg,
        (1, 1) | (3, 2) => true,
        (3, 6) => jpeg,
        _ => false,
    };
    if !color_supported
        || !container
            .get_u64_array(ifd_id, tags::BITS_PER_SAMPLE)
            .is_ok_and(|values| !values.is_empty() && values.iter().all(|&value| value == 8))
        || container
            .get_u64_array(ifd_id, tags::SAMPLE_FORMAT)
            .is_ok_and(|values| values.iter().any(|&value| value != 1))
        || container.get_u32(ifd_id, tags::ORIENTATION).unwrap_or(1) != 1
    {
        return None;
    }

    let predictor = container.get_u32(ifd_id, tags::PREDICTOR).unwrap_or(1);
    if predictor != 1 && !(predictor == 2 && compressed) {
        return None;
    }

    // One sample plane needs no planar handling whatever the tag says.
    let planar = if samples == 1 {
        1
    } else {
        container
            .get_u32(ifd_id, tags::PLANAR_CONFIGURATION)
            .unwrap_or(1)
    };
    let planes = match planar {
        1 => 1,
        2 if compression == COMPRESSION_NONE => 3,
        _ => return None,
    };

    let rows_per_strip = rows_per_strip(container, ifd_id, height)?;
    if jpeg && (width > MAX_JPEG_FRAME_SIDE || rows_per_strip > MAX_JPEG_FRAME_SIDE) {
        return None;
    }
    if compression != COMPRESSION_NONE {
        // JPEG strips decode to RGB, grayscale included.
        let decoded_samples = if jpeg { 3 } else { u64::from(samples) };
        let strip_bytes = width
            .checked_mul(rows_per_strip)
            .and_then(|pixels| pixels.checked_mul(decoded_samples));
        if !strip_bytes.is_some_and(|bytes| bytes <= MAX_DECODED_IMAGE_BYTES) {
            return None;
        }
    }

    let expected_strips = height.div_ceil(rows_per_strip) * planes;
    let strip_offsets = container.get_u64_array(ifd_id, tags::STRIP_OFFSETS).ok()?;
    let strip_byte_counts = container
        .get_u64_array(ifd_id, tags::STRIP_BYTE_COUNTS)
        .ok()?;
    if strip_offsets.len() as u64 != expected_strips
        || strip_byte_counts.len() as u64 != expected_strips
        || strip_offsets.contains(&0)
        || strip_byte_counts.contains(&0)
    {
        return None;
    }
    u32::try_from(rows_per_strip).ok()
}
