use super::preflight::{
    preflight_czi_reader_with_limits, preflight_czi_subblock_reader_with_limits, with_slide_path,
};
use super::raster::{bitmap_to_sample_buffer, blit_tile};
use super::subblock::bitmap_from_raw_subblock;
use super::*;
use crate::core::execution_telemetry::{record, Event};
use std::io::Cursor;

const ASSOCIATED_JPEG_PROBE_BYTES: u64 = 256 << 10;

pub(super) fn associated_name(name: &str) -> Option<&'static str> {
    match name {
        "Label" => Some("label"),
        "SlidePreview" => Some("macro"),
        "Thumbnail" => Some("thumbnail"),
        _ => None,
    }
}

fn check_attachment_size(
    attachment: &AttachmentInfo,
    limits: crate::SlideLimits,
) -> Result<(), WsiError> {
    ensure_within(
        "CZI attachment",
        attachment.data_size,
        limits.encoded_unit_bytes(),
    )?;
    Ok(())
}

pub(super) fn decode_associated_attachment(
    path: &Path,
    czi: &mut CziContainer,
    attachment: &AttachmentInfo,
    limits: crate::SlideLimits,
) -> Result<Option<(AssociatedImage, CpuTile)>, WsiError> {
    check_attachment_size(attachment, limits)?;
    let data = czi
        .read_attachment(attachment.index)
        .map_err(|source| WsiError::DisplayConversion(source.to_string()))?;

    if attachment.content_file_type.eq_ignore_ascii_case("JPG") {
        let buffer = crate::decode::jpeg::decode_standalone_jpeg(&data)?;
        return Ok(Some((
            AssociatedImage {
                dimensions: (buffer.width, buffer.height),
                sample_type: SampleType::Uint8,
                channels: 3,
                icc_profile: Vec::new(),
            },
            buffer,
        )));
    }

    if attachment.content_file_type.eq_ignore_ascii_case("CZI") {
        return read_embedded_czi_blob(path, &data, limits, true).map(|(metadata, tile)| {
            Some((
                metadata,
                tile.expect("composed embedded CZI returns pixels"),
            ))
        });
    }

    Ok(None)
}

/// The single codec of an embedded-CZI attachment's subblocks, when uniform.
pub(super) fn embedded_czi_compression(
    path: &Path,
    czi: &mut CziContainer,
    attachment: &AttachmentInfo,
    limits: crate::SlideLimits,
) -> Option<Compression> {
    check_attachment_size(attachment, limits).ok()?;
    let data = czi.read_attachment(attachment.index).ok()?;
    let embedded = open_embedded_czi(path, &data, limits).ok()?;
    let mut codecs = embedded.subblocks().iter().map(|info| info.compression);
    let first = codecs.next()?;
    codecs
        .all(|codec| codec == first)
        .then(|| first.compression())
}

/// Preflights and parses an embedded CZI in memory. `path` is the enclosing slide.
fn open_embedded_czi<'a>(
    path: &Path,
    data: &'a [u8],
    limits: crate::SlideLimits,
) -> Result<CziContainer<Cursor<&'a [u8]>>, WsiError> {
    let mut reader = Cursor::new(data);
    let len = data.len() as u64;
    preflight_czi_reader_with_limits(&mut reader, len, limits)
        .map_err(|error| with_slide_path(path, error))?;
    CziContainer::from_reader(reader, len)
}

fn read_embedded_czi_blob(
    path: &Path,
    data: &[u8],
    limits: crate::SlideLimits,
    compose: bool,
) -> Result<(AssociatedImage, Option<CpuTile>), WsiError> {
    let mut embedded = open_embedded_czi(path, data, limits)?;
    ensure_supported_embedded_czi(embedded.subblocks().iter().map(|info| info.compression))?;
    let plane_rect = embedded
        .statistics()
        .bounding_box_layer0
        .or(embedded.statistics().bounding_box)
        .ok_or_else(|| {
            WsiError::DisplayConversion("embedded CZI has no plane bounding box".into())
        })?;
    let max_bytes_per_pixel = embedded
        .subblocks()
        .iter()
        .filter(|info| info.is_layer0())
        .map(|info| info.pixel_type.bytes_per_pixel())
        .max()
        .unwrap_or(1);
    ensure_embedded_czi_plane_budget_with_limit(
        (plane_rect.w, plane_rect.h),
        max_bytes_per_pixel,
        limits.decoded_output_bytes(),
    )?;
    read_embedded_czi_plane(&mut embedded, plane_rect, path, data, limits, compose)
}

fn ensure_supported_embedded_czi(
    compressions: impl IntoIterator<Item = CziCompressionMode>,
) -> Result<(), WsiError> {
    if let Some(compression) = compressions
        .into_iter()
        .find(|compression| !compression.is_wsi_supported())
    {
        return Err(WsiError::UnsupportedFormat(format!(
            "embedded CZI associated-image compression is not supported safely ({compression})"
        )));
    }
    Ok(())
}

/// `data` is the blob `embedded` reads, for the preflight of each selected subblock.
fn read_embedded_czi_plane(
    embedded: &mut CziContainer<Cursor<&[u8]>>,
    plane_rect: IntRect,
    path: &Path,
    data: &[u8],
    limits: crate::SlideLimits,
    compose: bool,
) -> Result<(AssociatedImage, Option<CpuTile>), WsiError> {
    let statistics = embedded.statistics();
    let mut matching: Vec<_> = embedded
        .subblocks()
        .iter()
        .filter(|subblock| {
            subblock.is_layer0()
                && CziDimension::FRAME_ORDER.iter().all(|&dimension| {
                    let Some(interval) = statistics.dim_bounds.get(dimension) else {
                        return true;
                    };
                    match subblock.coordinate.get(dimension) {
                        Some(value) => value == interval.start,
                        None => interval.size <= 1,
                    }
                })
        })
        .cloned()
        .collect();
    if matching.is_empty() {
        return Err(WsiError::DisplayConversion(
            "embedded CZI has no layer-0 subblocks for its default plane".into(),
        ));
    }
    matching.sort_by_key(|subblock| subblock.paint_order());

    let pixel_type = matching[0].pixel_type;
    if matching
        .iter()
        .any(|subblock| subblock.pixel_type != pixel_type)
    {
        return Err(WsiError::DisplayConversion(
            "embedded CZI default plane contains mixed pixel types".into(),
        ));
    }
    let width = u32::try_from(plane_rect.w)
        .map_err(|_| WsiError::DisplayConversion("embedded CZI plane width is invalid".into()))?;
    let height = u32::try_from(plane_rect.h)
        .map_err(|_| WsiError::DisplayConversion("embedded CZI plane height is invalid".into()))?;
    let mut bitmap = if compose {
        record(
            Event::ZeissEmbeddedComposedPixels,
            width as usize * height as usize,
        );
        Some(Bitmap::zeros(pixel_type, width, height)?)
    } else {
        None
    };
    for info in matching {
        preflight_czi_subblock_reader_with_limits(
            &mut Cursor::new(data),
            data.len() as u64,
            info.file_position,
            limits,
        )
        .map_err(|error| with_slide_path(path, error))?;
        let raw = embedded.read_subblock(info.index)?;
        let tile = bitmap_from_raw_subblock(&raw, limits)?;
        if let Some(bitmap) = bitmap.as_mut() {
            blit_tile(
                bitmap,
                &tile,
                info.rect.x - plane_rect.x,
                info.rect.y - plane_rect.y,
            )?;
        }
    }
    // Probing decodes every selected subblock so malformed attachments fail at open.
    let sample_type = match pixel_type {
        CziPixelType::Bgr24 | CziPixelType::Bgra32 => SampleType::Uint8,
        CziPixelType::Bgr48 => SampleType::Uint16,
        other => {
            return Err(WsiError::DisplayConversion(format!(
                "unsupported Zeiss pixel type {other:?}"
            )))
        }
    };
    let metadata = AssociatedImage {
        dimensions: (width, height),
        sample_type,
        channels: 3,
        icc_profile: Vec::new(),
    };
    Ok((metadata, bitmap.map(bitmap_to_sample_buffer).transpose()?))
}

fn ensure_embedded_czi_plane_budget_with_limit(
    dimensions: (i32, i32),
    bytes_per_pixel: usize,
    limit: u64,
) -> Result<(), WsiError> {
    let width = u64::try_from(dimensions.0).map_err(|_| {
        WsiError::DisplayConversion("embedded CZI plane has a non-positive width".into())
    })?;
    let height = u64::try_from(dimensions.1).map_err(|_| {
        WsiError::DisplayConversion("embedded CZI plane has a non-positive height".into())
    })?;
    if width == 0 || height == 0 {
        return Err(WsiError::DisplayConversion(
            "embedded CZI plane has zero dimensions".into(),
        ));
    }
    checked_product_to_usize(
        &[
            width,
            height,
            u64::try_from(bytes_per_pixel).unwrap_or(u64::MAX),
        ],
        limit.min(MAX_DECODED_IMAGE_BYTES),
        "embedded CZI plane",
    )
    .map(|_| ())
    .map_err(WsiError::DisplayConversion)
}

pub(super) fn probe_associated_attachment(
    path: &Path,
    czi: &mut CziContainer,
    attachment: &AttachmentInfo,
    limits: crate::SlideLimits,
) -> Result<Option<AssociatedImage>, WsiError> {
    check_attachment_size(attachment, limits)?;
    if attachment.content_file_type.eq_ignore_ascii_case("JPG") {
        if let Ok(bytes) = read_attachment_prefix(path, attachment, ASSOCIATED_JPEG_PROBE_BYTES) {
            if let Ok((width, height)) = crate::decode::jpeg::jpeg_dimensions(&bytes) {
                return Ok(Some(AssociatedImage {
                    dimensions: (width, height),
                    sample_type: SampleType::Uint8,
                    channels: 3,
                    icc_profile: Vec::new(),
                }));
            }
        }
    }

    if attachment.content_file_type.eq_ignore_ascii_case("CZI") {
        let data = czi
            .read_attachment(attachment.index)
            .map_err(|source| WsiError::DisplayConversion(source.to_string()))?;
        return read_embedded_czi_blob(path, &data, limits, false)
            .map(|(metadata, _)| Some(metadata));
    }

    Ok(decode_associated_attachment(path, czi, attachment, limits)?
        .map(|(metadata, _buffer)| metadata))
}

fn read_attachment_prefix(
    path: &Path,
    attachment: &AttachmentInfo,
    max_bytes: u64,
) -> Result<Vec<u8>, WsiError> {
    let payload_offset = attachment
        .file_position
        .checked_add(container::format::ATTACHMENT_DATA_OFFSET)
        .ok_or_else(|| WsiError::DisplayConversion("Zeiss attachment offset overflow".into()))?;
    let read_len = attachment.data_size.min(max_bytes);
    let read_len_usize = usize::try_from(read_len).map_err(|_| {
        WsiError::DisplayConversion("Zeiss attachment probe length overflow".into())
    })?;
    let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
    file.seek(SeekFrom::Start(payload_offset))
        .map_err(|source| WsiError::io_with_path(path, source))?;
    let mut buffer = vec![0u8; read_len_usize];
    file.read_exact(&mut buffer)
        .map_err(|source| WsiError::io_with_path(path, source))?;
    Ok(buffer)
}

#[cfg(test)]
mod tests;
