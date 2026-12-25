use super::transfer_syntax::DicomTransferSyntax;
use super::*;
use crate::core::types::ycbcr::ycbcr_to_rgb_u16;
use crate::decode::jpeg::{decode_batch_jpeg, decode_batch_jpeg_rgb16, JpegDecodeJob};
use j2k::CpuDecodeParallelism;
use j2k_jpegls::{
    DecodeOptions as JpegLsDecodeOptions, DecodedSamples as JpegLsSamples,
    Decoder as JpegLsDecoder, JpegLsError,
};
use j2k_tilecodec::{DicomRleCodec, DicomRleLayout, DicomRlePlanarConfiguration, TileCodecError};

/// Checks the frame's coding process against its transfer syntax and its
/// precision against BitsStored.
pub(super) fn validate_jpeg_transfer_syntax_frame(
    transfer_syntax: DicomTransferSyntax,
    transfer_syntax_uid: &str,
    bit_depth: DicomBitDepth,
    frame: &[u8],
) -> Result<(), WsiError> {
    let (sof, precision, lossless_predictor) = jpeg_process_header(frame)?;
    let valid = match transfer_syntax {
        DicomTransferSyntax::Jpeg(process) => process.accepts(sof, lossless_predictor),
        DicomTransferSyntax::Native { .. }
        | DicomTransferSyntax::Jp2k { .. }
        | DicomTransferSyntax::Rle
        | DicomTransferSyntax::JpegLs { .. } => false,
    };
    if !valid {
        return Err(WsiError::Unsupported {
            reason: format!(
                "DICOM JPEG transfer syntax {transfer_syntax_uid} does not match encoded process {sof:?}"
            ),
        });
    }
    if precision != bit_depth.bits_stored() {
        return Err(WsiError::Unsupported {
            reason: format!(
                "DICOM JPEG frame precision {precision} does not match BitsStored {}",
                bit_depth.bits_stored()
            ),
        });
    }
    Ok(())
}

/// Returns the frame's SOF process, sample precision and SOS predictor byte.
fn jpeg_process_header(frame: &[u8]) -> Result<(j2k_jpeg::SofKind, u8, u8), WsiError> {
    let mut sof = None;
    for segment in j2k_jpeg::iter_segments(frame) {
        let segment = segment.map_err(|err| WsiError::Jpeg(err.to_string()))?;
        if j2k_jpeg::is_sof_marker(segment.marker) && sof.is_none() {
            let info = j2k_jpeg::parse_sof_info(segment.marker, segment.payload)
                .map_err(|err| WsiError::Jpeg(err.to_string()))?;
            sof = Some((info.sof_kind, info.bit_depth));
        }
        if segment.marker != 0xda {
            continue;
        }
        let (sof, precision) =
            sof.ok_or_else(|| WsiError::Jpeg("DICOM JPEG frame has no SOF marker".into()))?;
        let component_count = usize::from(segment.payload.first().copied().unwrap_or(0));
        let predictor = segment
            .payload
            .get(1 + 2 * component_count)
            .copied()
            .ok_or_else(|| WsiError::Jpeg("DICOM JPEG SOS is truncated".into()))?;
        return Ok((sof, precision, predictor));
    }
    Err(WsiError::Jpeg("DICOM JPEG frame has no SOS marker".into()))
}

pub(super) fn decode_dicom_jpeg_batch(
    bit_depth: DicomBitDepth,
    jobs: &[JpegDecodeJob<'_>],
) -> Vec<Result<CpuTile, WsiError>> {
    match bit_depth {
        DicomBitDepth::Eight => decode_batch_jpeg(jobs),
        DicomBitDepth::Uint16 { .. } => decode_batch_jpeg_rgb16(jobs),
    }
}

pub(super) fn dicom_jpeg_color_transform(
    photometric_interpretation: &str,
) -> j2k_jpeg::ColorTransform {
    match photometric_interpretation {
        "RGB" => j2k_jpeg::ColorTransform::ForceRgb,
        "YBR_FULL" | "YBR_FULL_422" => j2k_jpeg::ColorTransform::ForceYCbCr,
        _ => j2k_jpeg::ColorTransform::Auto,
    }
}

pub(super) fn decode_dicom_jp2k_u16(
    data: &[u8],
    expected_width: u32,
    expected_height: u32,
    samples_per_pixel: u16,
    photometric_interpretation: &str,
    bits_stored: u8,
    parallelism: CpuDecodeParallelism,
) -> Result<CpuTile, WsiError> {
    let view = j2k::J2kView::parse(data).map_err(|error| WsiError::Jp2k(error.to_string()))?;
    let header = crate::decode::jp2k_codestream::codestream_header_from_view(&view)?;
    if header.image_width < expected_width || header.image_height < expected_height {
        return Err(WsiError::Jp2k(format!(
            "dimension mismatch: expected at least {expected_width}x{expected_height}, got {}x{}",
            header.image_width, header.image_height
        )));
    }
    let component_count = match (samples_per_pixel, photometric_interpretation) {
        (1, "MONOCHROME1" | "MONOCHROME2") => 1usize,
        (3, "RGB" | "YBR_FULL" | "YBR_FULL_422" | "YBR_ICT" | "YBR_RCT") => 3usize,
        _ => {
            return Err(WsiError::Jp2k(format!(
                "unsupported DICOM JPEG 2000 16-bit pixel format: samples_per_pixel={samples_per_pixel}, photometric={photometric_interpretation}"
            )));
        }
    };
    if header.components.len() != component_count
        || header
            .components
            .iter()
            .any(|component| component.signed || component.bit_depth != bits_stored)
    {
        return Err(WsiError::Jp2k(format!(
            "DICOM JPEG 2000 output requires {component_count} unsigned {bits_stored}-bit component(s)"
        )));
    }
    let source_samples = checked_sample_len(
        header.image_width,
        header.image_height,
        component_count,
        2,
        "decoded DICOM JPEG 2000 source image",
    )
    .map_err(WsiError::Jp2k)?;
    checked_sample_len(
        header.image_width,
        header.image_height,
        3,
        2,
        "decoded DICOM JPEG 2000 image",
    )
    .map_err(WsiError::Jp2k)?;
    // j2k rejects empty images, so the checked source size bounds each row.
    let row_bytes = header.image_width as usize * component_count * 2;
    let mut bytes = vec![0; source_samples * 2];
    let mut decoder =
        j2k::J2kDecoder::from_view(view).map_err(|error| WsiError::Jp2k(error.to_string()))?;
    decoder.set_cpu_decode_parallelism(parallelism);
    decoder
        .decode_into(
            &mut bytes,
            row_bytes,
            if component_count == 1 {
                j2k_core::PixelFormat::Gray16
            } else {
                j2k_core::PixelFormat::Rgb16
            },
        )
        .map_err(|error| WsiError::Jp2k(format!("j2k JP2K decode failed: {error}")))?;
    // j2k writes 16-bit samples little-endian.
    let words = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|sample| u16::from_le_bytes(*sample));
    let mut samples = if component_count == 1 {
        gray_to_rgb(words)?
    } else {
        words.collect()
    };
    if component_count == 3
        && jp2k_photometric_is_ycbcr(photometric_interpretation)
        && !header.multiple_component_transform
    {
        convert_ybr_full_u16_to_rgb(&mut samples, bits_stored);
    }
    CpuTile::new(
        header.image_width,
        header.image_height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        CpuTileData::u16(samples),
    )
}

fn convert_ybr_full_u16_to_rgb(samples: &mut [u16], bits_stored: u8) {
    for pixel in samples.as_chunks_mut::<3>().0 {
        *pixel = ycbcr_to_rgb_u16(pixel[0], pixel[1], pixel[2], bits_stored);
    }
}

/// Expands a native frame's interleaved samples to RGB. 16-bit samples are in
/// host byte order with unused high bits already cleared.
pub(super) fn native_frame_to_rgb(
    native: Vec<u8>,
    width: u32,
    height: u32,
    samples_per_pixel: u16,
    photometric_interpretation: &str,
    bit_depth: DicomBitDepth,
) -> Result<CpuTile, WsiError> {
    checked_sample_len(
        width,
        height,
        3,
        usize::from(bit_depth.bytes_per_sample()),
        "decoded DICOM RGB frame",
    )
    .map_err(WsiError::DisplayConversion)?;
    // MONOCHROME1 is not inverted, matching legacy sv-slide behavior.
    let monochrome = match (samples_per_pixel, photometric_interpretation) {
        (3, "RGB") => false,
        (1, "MONOCHROME1" | "MONOCHROME2") => true,
        _ => {
            return Err(WsiError::DisplayConversion(format!(
                "unsupported DICOM {}-bit pixel format: samples_per_pixel={samples_per_pixel}, photometric={photometric_interpretation}",
                bit_depth.bits_allocated()
            )));
        }
    };
    let data = match bit_depth {
        DicomBitDepth::Eight if monochrome => CpuTileData::u8(gray_to_rgb(native.into_iter())?),
        DicomBitDepth::Eight => CpuTileData::u8(native),
        DicomBitDepth::Uint16 { .. } => {
            let words = native
                .as_chunks::<2>()
                .0
                .iter()
                .map(|word| u16::from_ne_bytes(*word));
            CpuTileData::u16(if monochrome {
                gray_to_rgb(words)?
            } else {
                words.collect()
            })
        }
    };
    CpuTile::new(
        width,
        height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        data,
    )
}

/// Returns the sample count, not bytes, after checking the decoded-image limit.
fn checked_sample_len(
    width: u32,
    height: u32,
    channels: usize,
    bytes_per_sample: usize,
    what: &str,
) -> Result<usize, String> {
    let bytes = crate::core::limits::checked_product_to_usize(
        &[
            u64::from(width),
            u64::from(height),
            channels as u64,
            bytes_per_sample as u64,
        ],
        crate::core::limits::MAX_DECODED_IMAGE_BYTES,
        what,
    )?;
    Ok(bytes / bytes_per_sample)
}

/// Checks the pixel format, then the native frame plus the RGB output it expands
/// to against the decoded-image limit. Returns whether the frame is monochrome.
fn check_rgb_working_set(
    codec: &str,
    resource: &'static str,
    (width, height): (u32, u32),
    samples_per_pixel: u16,
    photometric_interpretation: &str,
    bit_depth: DicomBitDepth,
) -> Result<bool, WsiError> {
    let monochrome = match (samples_per_pixel, photometric_interpretation) {
        (3, "RGB") => false,
        (1, "MONOCHROME1" | "MONOCHROME2") => true,
        _ => {
            return Err(WsiError::DisplayConversion(format!(
                "unsupported DICOM {codec} pixel format: samples_per_pixel={samples_per_pixel}, photometric={photometric_interpretation}"
            )));
        }
    };
    let working_set_bytes = (u64::from(width) * u64::from(height))
        .saturating_mul(u64::from(samples_per_pixel) + 3)
        .saturating_mul(u64::from(bit_depth.bytes_per_sample()));
    crate::core::limits::ensure_within(
        resource,
        working_set_bytes,
        crate::core::limits::MAX_DECODED_IMAGE_BYTES,
    )?;
    Ok(monochrome)
}

/// Decodes one RLE Lossless frame (PS3.5 Annex G) to interleaved RGB.
///
/// Like pydicom, lenient decoding discards data past a segment's rows and
/// accepts nonzero unused header offsets. Any other deviation is an error,
/// including a segment count other than samples per pixel times bytes per
/// sample.
pub(super) fn decode_rle_lossless_frame(
    frame_bytes: &[u8],
    width: u32,
    height: u32,
    samples_per_pixel: u16,
    photometric_interpretation: &str,
    bit_depth: DicomBitDepth,
) -> Result<CpuTile, WsiError> {
    let monochrome = check_rgb_working_set(
        "RLE",
        "DICOM RLE decoded working set",
        (width, height),
        samples_per_pixel,
        photometric_interpretation,
        bit_depth,
    )?;
    let (Ok(rows), Ok(columns)) = (u16::try_from(height), u16::try_from(width)) else {
        return Err(WsiError::DisplayConversion(format!(
            "DICOM RLE frame of {width}x{height} exceeds the 65535 rows and columns DICOM allows"
        )));
    };
    let codec_error = |source: TileCodecError| WsiError::Codec {
        codec: "DICOM RLE",
        source: Box::new(source),
    };
    let layout = DicomRleLayout::new(
        rows,
        columns,
        samples_per_pixel,
        bit_depth.bits_allocated(),
        DicomRlePlanarConfiguration::Interleaved,
    )
    .map_err(codec_error)?;
    let mut native = try_zeroed_rle_buffer(layout.frame_len())?;
    let report = DicomRleCodec::decode_frame_lenient(frame_bytes, layout, &mut native)
        .map_err(codec_error)?;
    if !report.is_conformant() {
        tracing::debug!(
            overlong_segments = report.overlong_segments(),
            nonzero_unused_offsets = report.has_nonzero_unused_offsets(),
            "decoded a non-conformant DICOM RLE frame leniently"
        );
    }

    let data = match bit_depth {
        DicomBitDepth::Eight if monochrome => CpuTileData::u8(gray_to_rgb(native.into_iter())?),
        DicomBitDepth::Eight => CpuTileData::u8(native),
        DicomBitDepth::Uint16 { .. } => {
            let mask = bit_depth.unsigned_sample_mask();
            let samples = native
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| u16::from_le_bytes(*bytes) & mask);
            CpuTileData::u16(if monochrome {
                gray_to_rgb(samples)?
            } else {
                let len = samples.len();
                let mut rgb = Vec::new();
                rgb.try_reserve_exact(len).map_err(|_| {
                    WsiError::DisplayConversion(format!(
                        "unable to allocate {len} samples for DICOM RLE16 decode"
                    ))
                })?;
                rgb.extend(samples);
                rgb
            })
        }
    };

    CpuTile::new(
        width,
        height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        data,
    )
}

fn try_zeroed_rle_buffer(len: usize) -> Result<Vec<u8>, WsiError> {
    let mut output = Vec::new();
    output.try_reserve_exact(len).map_err(|_| {
        WsiError::DisplayConversion(format!(
            "unable to allocate {len} bytes for DICOM RLE decode"
        ))
    })?;
    output.resize(len, 0);
    Ok(output)
}

fn gray_to_rgb<T: Copy>(gray: impl ExactSizeIterator<Item = T>) -> Result<Vec<T>, WsiError> {
    let len = gray
        .len()
        .checked_mul(3)
        .ok_or_else(|| WsiError::DisplayConversion("DICOM gray-to-RGB size overflow".into()))?;
    let mut rgb = Vec::new();
    rgb.try_reserve_exact(len).map_err(|_| {
        WsiError::DisplayConversion(format!(
            "unable to allocate {len} samples for a DICOM gray frame's RGB"
        ))
    })?;
    for sample in gray {
        rgb.extend_from_slice(&[sample; 3]);
    }
    Ok(rgb)
}

/// Decodes one JPEG-LS frame (PS3.5 A.4.3) to interleaved RGB. Near-lossless
/// samples are within the stream's `NEAR` of the original.
pub(super) fn decode_jpegls_frame(
    frame_bytes: &[u8],
    width: u32,
    height: u32,
    samples_per_pixel: u16,
    photometric_interpretation: &str,
    bit_depth: DicomBitDepth,
) -> Result<CpuTile, WsiError> {
    let monochrome = check_rgb_working_set(
        "JPEG-LS",
        "DICOM JPEG-LS decoded working set",
        (width, height),
        samples_per_pixel,
        photometric_interpretation,
        bit_depth,
    )?;
    let codec_error = |source: JpegLsError| WsiError::Codec {
        codec: "JPEG-LS",
        source: Box::new(source),
    };
    let options = JpegLsDecodeOptions::default().with_max_output_bytes(
        usize::try_from(crate::core::limits::MAX_DECODED_IMAGE_BYTES).unwrap_or(usize::MAX),
    );
    let decoder =
        JpegLsDecoder::with_options(encapsulated_frame_without_padding(frame_bytes), options)
            .map_err(codec_error)?;
    let info = decoder.info();
    if info.dimensions != (width, height)
        || u16::from(info.components) != samples_per_pixel
        || info.bit_depth != bit_depth.bits_stored()
    {
        return Err(WsiError::Unsupported {
            reason: format!(
                "DICOM JPEG-LS frame codes {}x{} pixels of {} {}-bit samples, not the frame's {width}x{height} of {samples_per_pixel} {}-bit samples",
                info.dimensions.0,
                info.dimensions.1,
                info.components,
                info.bit_depth,
                bit_depth.bits_stored()
            ),
        });
    }
    let image = decoder.decode().map_err(codec_error)?;
    let unexpected = || {
        WsiError::DisplayConversion(format!(
            "DICOM JPEG-LS decoded samples do not fit the image's {}-bit samples",
            bit_depth.bits_allocated()
        ))
    };
    let data = match (bit_depth, image.samples) {
        (DicomBitDepth::Eight, JpegLsSamples::U8(samples)) if monochrome => {
            CpuTileData::u8(gray_to_rgb(samples.into_iter())?)
        }
        (DicomBitDepth::Eight, JpegLsSamples::U8(samples)) => CpuTileData::u8(samples),
        (DicomBitDepth::Uint16 { .. }, samples) => {
            let words = match samples {
                JpegLsSamples::U16(words) => words,
                JpegLsSamples::U8(bytes) => bytes.into_iter().map(u16::from).collect(),
                _ => return Err(unexpected()),
            };
            CpuTileData::u16(if monochrome {
                gray_to_rgb(words.into_iter())?
            } else {
                words
            })
        }
        (DicomBitDepth::Eight, _) => return Err(unexpected()),
    };
    CpuTile::new(
        width,
        height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        data,
    )
}

pub(super) fn checked_dicom_tile_coordinates(
    col: i64,
    row: i64,
    level: u32,
    tiles_across: u32,
    tiles_down: u32,
) -> Result<(u32, u32), WsiError> {
    if col < 0 || row < 0 || col >= tiles_across as i64 || row >= tiles_down as i64 {
        return Err(WsiError::TileRead {
            col,
            row,
            level,
            reason: format!("tile ({col},{row}) out of range ({tiles_across}x{tiles_down})"),
        });
    }

    Ok((col as u32, row as u32))
}

pub(super) fn sparse_missing_raw_tile_error(col: i64, row: i64, level: u32) -> WsiError {
    WsiError::Unsupported {
        reason: format!(
            "raw compressed tile access is not available for sparse missing DICOM tile ({col}, {row}) at level {level}"
        ),
    }
}

pub(super) fn dicom_actual_tile_dimensions(
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
    col: u32,
    row: u32,
) -> (u32, u32) {
    let tile_x = col * tile_width;
    let tile_y = row * tile_height;
    let width = width.saturating_sub(tile_x).min(tile_width);
    let height = height.saturating_sub(tile_y).min(tile_height);
    (width, height)
}

pub(super) fn crop_sample_buffer_rgb(
    buffer: &CpuTile,
    width: u32,
    height: u32,
) -> Result<CpuTile, WsiError> {
    if buffer.width == width && buffer.height == height {
        return Ok(buffer.clone());
    }
    crop_rgb_interleaved_buffer(buffer, 0, 0, width, height)
}

pub(super) fn crop_or_keep_sample_buffer_rgb(
    buffer: CpuTile,
    width: u32,
    height: u32,
) -> Result<CpuTile, WsiError> {
    if buffer.width == width && buffer.height == height {
        return Ok(buffer);
    }
    crop_sample_buffer_rgb(&buffer, width, height)
}

pub(super) fn jp2k_photometric_is_ycbcr(photometric_interpretation: &str) -> bool {
    matches!(
        photometric_interpretation,
        "YBR_FULL" | "YBR_FULL_422" | "YBR_ICT" | "YBR_RCT"
    )
}

pub(super) fn raw_photometric_interpretation(
    samples_per_pixel: u16,
    photometric_interpretation: &str,
) -> Result<EncodedTilePhotometricInterpretation, WsiError> {
    match (samples_per_pixel, photometric_interpretation) {
        (1, "MONOCHROME1") => Ok(EncodedTilePhotometricInterpretation::Monochrome1),
        (1, "MONOCHROME2") => Ok(EncodedTilePhotometricInterpretation::Monochrome2),
        (3, "RGB") => Ok(EncodedTilePhotometricInterpretation::Rgb),
        (3, "YBR_FULL_422" | "YBR_FULL" | "YBR_ICT" | "YBR_RCT") => {
            Ok(EncodedTilePhotometricInterpretation::YbrFull422)
        }
        (_, other) => Err(WsiError::Unsupported {
            reason: format!(
                "raw compressed DICOM tile access does not support photometric interpretation {other}"
            ),
        }),
    }
}

/// Drops the DICOM padding byte after an EOI or EOC marker (FFD9).
pub(super) fn encapsulated_frame_without_padding(data: &[u8]) -> &[u8] {
    match data {
        [stream @ .., 0xFF, 0xD9, 0] => &data[..stream.len() + 2],
        _ => data,
    }
}

/// Matches the image's decoded sample type so sparse gaps composite with decoded frames.
pub(super) fn black_sample_buffer(
    width: u32,
    height: u32,
    bit_depth: DicomBitDepth,
) -> Result<CpuTile, WsiError> {
    let len = checked_sample_len(
        width,
        height,
        3,
        usize::from(bit_depth.bytes_per_sample()),
        "DICOM black tile",
    )
    .map_err(WsiError::DisplayConversion)?;
    let data = match bit_depth {
        DicomBitDepth::Eight => CpuTileData::u8(vec![0; len]),
        DicomBitDepth::Uint16 { .. } => CpuTileData::u16(vec![0; len]),
    };
    CpuTile::new(
        width,
        height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        data,
    )
}
