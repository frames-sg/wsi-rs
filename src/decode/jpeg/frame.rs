//! WSI policy over j2k-jpeg's marker walker. It decides which color markers
//! override container tags, which frames raw passthrough hands on undecoded,
//! and how abbreviated streams and headers are patched.

use std::borrow::Cow;
use std::ops::Range;

use j2k_jpeg::{
    is_sof_marker, iter_segments, parse_dri, prepare_tiff_jpeg_tile, JpegError, JpegSegment,
    JpegTilePrepareOptions, PreparedJpeg,
};

use crate::core::types::EncodedTilePhotometricInterpretation;
use crate::error::WsiError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JpegBitstreamColorHint {
    Rgb,
    RgbComponentIds012,
    YCbCr,
    Unknown,
}

/// Segments from SOI up to but excluding the first SOS. The walk ends early at
/// EOI, truncation, or malformed data.
pub(crate) fn jpeg_header_segments(data: &[u8]) -> impl Iterator<Item = JpegSegment<'_>> {
    iter_segments(data)
        .map_while(Result::ok)
        .take_while(|segment| segment.marker != 0xDA)
}

pub(crate) fn jpeg_sof_segment(data: &[u8]) -> Option<JpegSegment<'_>> {
    jpeg_header_segments(data).find(|segment| is_sof_marker(segment.marker))
}

/// Runs of stray bytes skipped in one header. A stream with more is left to
/// j2k-jpeg's walker, which refuses it.
const MAX_STRAY_HEADER_RUNS: usize = 16;

/// `data` without the stray header bytes that j2k-jpeg's walker refuses and
/// libjpeg-family decoders skip, copied only when bytes are removed. Raw
/// passthrough hands such a stream on as stored, so its headers must stay
/// readable. Offsets into a copy are not offsets into `data`.
fn walkable_jpeg(data: &[u8]) -> Cow<'_, [u8]> {
    let mut stream = Cow::Borrowed(data);
    for _ in 0..MAX_STRAY_HEADER_RUNS {
        let Some(stray) = stray_header_bytes(&stream) else {
            break;
        };
        stream.to_mut().drain(stray);
    }
    stream
}

/// The first bytes before `data`'s first scan that lie outside its marker
/// segments: a run without a `0xFF` marker prefix, or a stuffed `FF 00`.
fn stray_header_bytes(data: &[u8]) -> Option<Range<usize>> {
    for segment in iter_segments(data) {
        match segment {
            Ok(segment) if segment.marker == 0xDA => return None,
            Ok(_) => {}
            Err(JpegError::InvalidMarker { offset, .. }) => {
                let rest = data.get(offset..)?;
                let len = match rest {
                    [0xFF, 0x00, ..] => 2,
                    [0xFF, ..] => return None,
                    _ => rest
                        .iter()
                        .position(|&byte| byte == 0xFF)
                        .unwrap_or(rest.len()),
                };
                return (len > 0).then(|| offset..offset + len);
            }
            Err(_) => return None,
        }
    }
    None
}

/// Whether the JPEG prefix `head` includes a whole SOS header.
pub(crate) fn jpeg_header_reaches_scan(head: &[u8]) -> bool {
    iter_segments(&walkable_jpeg(head))
        .map_while(Result::ok)
        .any(|segment| segment.marker == 0xDA)
}

pub(crate) fn jpeg_bitstream_color_hint(
    data: &[u8],
    tables: Option<&[u8]>,
) -> JpegBitstreamColorHint {
    tables
        .map(jpeg_segment_color_hint)
        .filter(|hint| *hint != JpegBitstreamColorHint::Unknown)
        .unwrap_or_else(|| jpeg_segment_color_hint(data))
}

/// The color the first Adobe APP14 or SOF segment of `data` signals.
pub(crate) fn jpeg_segment_color_hint(data: &[u8]) -> JpegBitstreamColorHint {
    let data = walkable_jpeg(data);
    for segment in jpeg_header_segments(&data) {
        match segment.marker {
            0xEE => {
                if let Some(hint) = jpeg_adobe_color_hint(segment.payload) {
                    return hint;
                }
            }
            marker if is_sof_marker(marker) => return jpeg_sof_color_hint(segment.payload),
            _ => {}
        }
    }
    JpegBitstreamColorHint::Unknown
}

/// The color transform of an APP14 payload, or `None` when it is not Adobe's.
pub(crate) fn jpeg_adobe_color_hint(payload: &[u8]) -> Option<JpegBitstreamColorHint> {
    if payload.len() < 12 || !payload.starts_with(b"Adobe") {
        return None;
    }
    Some(match payload[11] {
        0 => JpegBitstreamColorHint::Rgb,
        1 => JpegBitstreamColorHint::YCbCr,
        _ => JpegBitstreamColorHint::Unknown,
    })
}

/// Reads the SOF payload as stored, so a frame j2k-jpeg does not parse, such as
/// an NDPI header stating a zero size, still gives a hint.
pub(crate) fn jpeg_sof_color_hint(payload: &[u8]) -> JpegBitstreamColorHint {
    if payload.len() < 6 {
        return JpegBitstreamColorHint::Unknown;
    }
    let component_count = payload[5] as usize;
    if component_count != 3 || payload.len() < 6 + component_count * 3 {
        return JpegBitstreamColorHint::Unknown;
    }

    let mut ids = [0u8; 3];
    let mut sampling = [(0u8, 0u8); 3];
    for component in 0..component_count {
        let base = 6 + component * 3;
        ids[component] = payload[base];
        sampling[component] = (payload[base + 1] >> 4, payload[base + 1] & 0x0F);
    }

    let first_component_subsampled = sampling[0].0 > sampling[1].0
        || sampling[0].0 > sampling[2].0
        || sampling[0].1 > sampling[1].1
        || sampling[0].1 > sampling[2].1;
    if first_component_subsampled {
        return JpegBitstreamColorHint::YCbCr;
    }

    if ids == *b"RGB" {
        return JpegBitstreamColorHint::Rgb;
    }
    if ids == [0, 1, 2] {
        return JpegBitstreamColorHint::RgbComponentIds012;
    }

    JpegBitstreamColorHint::Unknown
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct JpegFrameInfo {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) bits_allocated: u16,
    pub(crate) samples_per_pixel: u16,
    pub(crate) photometric_interpretation: EncodedTilePhotometricInterpretation,
}

/// Merges tables as [`merge_missing_jpeg_tables`] does, but accepts only
/// baseline frames and also returns the frame.
pub(crate) fn standalone_jpeg_frame_owned(
    tile_data: Vec<u8>,
    jpeg_tables: Option<&[u8]>,
) -> Result<(Vec<u8>, JpegFrameInfo), WsiError> {
    validate_standalone_jpeg_payload(&tile_data)?;
    let info = parse_baseline_jpeg_frame_info(&tile_data)?;
    Ok((merge_jpeg_tables(tile_data, jpeg_tables)?, info))
}

/// Merges the DQT/DHT tables that the first scan of `tile` references but does
/// not define from `tables`, a TIFF `JPEGTables` stream. Progressive and other
/// Huffman frame types are accepted, so callers validate the frame themselves.
pub(crate) fn merge_missing_jpeg_tables(
    tile: Vec<u8>,
    tables: Option<&[u8]>,
) -> Result<Vec<u8>, WsiError> {
    validate_standalone_jpeg_payload(&tile)?;
    merge_jpeg_tables(tile, tables)
}

/// Marker kinds offered in order, DQT alone, DHT alone, then both.
const TABLE_KINDS: [&[u8]; 3] = [&[0xDB], &[0xC4], &[0xDB, 0xC4]];

/// [`prepare_tiff_jpeg_tile`] puts shared segments in front of the tile's own,
/// so tile-local definitions replace shared tables with the same IDs (T.81). A
/// complete tile is returned as stored.
///
/// j2k-jpeg merges every segment it is given. Offering only the first of
/// [`TABLE_KINDS`] that completes the tile keeps output bytes stable for tiles
/// that define one kind themselves.
fn merge_jpeg_tables(tile: Vec<u8>, tables: Option<&[u8]>) -> Result<Vec<u8>, WsiError> {
    let unsupported = |reason: String| Err(WsiError::Unsupported { reason });
    let options = JpegTilePrepareOptions::default();
    let stream = walkable_jpeg(&tile);
    match prepare_tiff_jpeg_tile(&stream, None, options) {
        // j2k-jpeg checks the frame size after the tables, so a zero-size error
        // also means the tables are complete.
        Ok(_) | Err(JpegError::ExpectedDimensionsRequired { .. }) => {
            drop(stream);
            return Ok(tile);
        }
        Err(JpegError::InvalidJpegAssembly { .. }) => {}
        Err(err) => {
            return unsupported(format!(
                "JPEG passthrough could not prepare the tile: {err}"
            ))
        }
    }
    let Some(tables) = tables else {
        return unsupported(
            "JPEG passthrough tile is missing table segments and no JPEGTables are available"
                .into(),
        );
    };
    // A tile that defines no table of either kind needs both.
    let defines = |marker| jpeg_header_segments(&stream).any(|segment| segment.marker == marker);
    let skipped = if defines(0xDB) || defines(0xC4) { 0 } else { 2 };
    for kinds in &TABLE_KINDS[skipped..] {
        let mut offered = vec![0xFF, 0xD8];
        for segment in jpeg_header_segments(tables) {
            if kinds.contains(&segment.marker) {
                let end = segment.payload_offset + segment.payload.len();
                offered.extend_from_slice(&tables[segment.marker_offset..end]);
            }
        }
        offered.extend_from_slice(&[0xFF, 0xD9]);
        match prepare_tiff_jpeg_tile(&stream, Some(&offered), options) {
            Ok(PreparedJpeg::Owned(merged)) => return Ok(merged),
            Ok(PreparedJpeg::Borrowed(_)) | Err(JpegError::InvalidJpegAssembly { .. }) => {}
            Err(err) => {
                return unsupported(format!(
                    "JPEG passthrough could not prepare the tile: {err}"
                ))
            }
        }
    }
    unsupported("JPEG passthrough could not rebuild required DQT/DHT table segments".into())
}

pub(crate) fn validate_standalone_jpeg_payload(tile_data: &[u8]) -> Result<(), WsiError> {
    if !tile_data.starts_with(&[0xFF, 0xD8]) {
        return Err(WsiError::Unsupported {
            reason: "JPEG passthrough requires tile payloads to start with SOI".into(),
        });
    }
    if !tile_data.ends_with(&[0xFF, 0xD9]) {
        return Err(WsiError::Unsupported {
            reason: "JPEG passthrough requires tile payloads to end with EOI".into(),
        });
    }
    Ok(())
}

/// Every SOF before the first scan must be a baseline SOF0 that
/// [`jpeg_sof_frame_info`] accepts, and the last one decides.
pub(crate) fn parse_baseline_jpeg_frame_info(data: &[u8]) -> Result<JpegFrameInfo, WsiError> {
    let data = walkable_jpeg(data);
    let mut info = None;
    for segment in jpeg_header_segments(&data) {
        match segment.marker {
            0xC0 => info = Some(jpeg_sof_frame_info(segment.payload)?),
            marker if is_sof_marker(marker) => {
                return Err(WsiError::Unsupported {
                    reason: "JPEG passthrough only supports Baseline JPEG SOF0 frames".into(),
                });
            }
            _ => {}
        }
    }
    info.ok_or_else(|| WsiError::Unsupported {
        reason: "JPEG passthrough could not find a Baseline JPEG SOF0 marker".into(),
    })
}

/// Uses the first SOF of any coding process, under [`jpeg_sof_frame_info`]'s
/// limits.
pub(crate) fn parse_jpeg_frame_info(data: &[u8]) -> Option<JpegFrameInfo> {
    let data = walkable_jpeg(data);
    jpeg_sof_frame_info(jpeg_sof_segment(&data)?.payload).ok()
}

/// Accepts 8-bit frames of nonzero size with one or three components.
///
/// Reads the fixed fields as stored because [`j2k_jpeg::parse_sof_info`] refuses
/// coding processes j2k-jpeg does not implement, which raw passthrough hands on
/// undecoded.
fn jpeg_sof_frame_info(payload: &[u8]) -> Result<JpegFrameInfo, WsiError> {
    let unsupported = |reason: String| Err(WsiError::Unsupported { reason });
    let (Some((width, height)), Some(&components)) = (jpeg_sof_dimensions(payload), payload.get(5))
    else {
        return unsupported("JPEG SOF segment is truncated".into());
    };
    let precision = payload[0];
    if precision != 8 {
        return unsupported(format!(
            "JPEG passthrough requires 8-bit JPEG, got {precision}-bit"
        ));
    }
    if width == 0 || height == 0 {
        return unsupported("JPEG passthrough requires nonzero SOF dimensions".into());
    }
    if payload.len() < 6 + usize::from(components) * 3 {
        return unsupported("JPEG SOF component table is truncated".into());
    }
    let photometric_interpretation = match components {
        1 => EncodedTilePhotometricInterpretation::Monochrome2,
        3 => match jpeg_sof_color_hint(payload) {
            JpegBitstreamColorHint::Rgb => EncodedTilePhotometricInterpretation::Rgb,
            _ => EncodedTilePhotometricInterpretation::YbrFull422,
        },
        _ => {
            return unsupported(format!(
                "JPEG passthrough supports 1 or 3 components, got {components}"
            ));
        }
    };
    Ok(JpegFrameInfo {
        width,
        height,
        bits_allocated: 8,
        samples_per_pixel: u16::from(components),
        photometric_interpretation,
    })
}

pub(crate) fn jpeg_sof_dimensions(payload: &[u8]) -> Option<(u32, u32)> {
    let [_, h0, h1, w0, w1, ..] = payload else {
        return None;
    };
    Some((
        u32::from(u16::from_be_bytes([*w0, *w1])),
        u32::from(u16::from_be_bytes([*h0, *h1])),
    ))
}

/// The (H, V) sampling factors an SOF payload declares, or `None` when its
/// component table is truncated. Zero factors are returned as stored.
pub(crate) fn jpeg_sof_sampling(payload: &[u8]) -> Option<Vec<(u8, u8)>> {
    let count = usize::from(*payload.get(5)?);
    let (components, _) = payload.get(6..)?.get(..count * 3)?.as_chunks::<3>();
    Some(
        components
            .iter()
            .map(|[_, factors, _]| (factors >> 4, factors & 0x0F))
            .collect(),
    )
}

/// MCU size in pixels for (H, V) `sampling` factors. A lone component's MCU is
/// one 8x8 block whatever it declares, because its scans are non-interleaved
/// (T.81 A.1.1, A.2.2). j2k-jpeg and libjpeg-turbo agree. `None` without
/// components or with a zero factor.
pub(crate) fn jpeg_mcu_dimensions(sampling: &[(u8, u8)]) -> Option<(u32, u32)> {
    if sampling.iter().any(|&(h, v)| h == 0 || v == 0) {
        return None;
    }
    if let [_] = sampling {
        return Some((8, 8));
    }
    let max_h = sampling.iter().map(|&(h, _)| h).max()?;
    let max_v = sampling.iter().map(|&(_, v)| v).max()?;
    Some((u32::from(max_h) * 8, u32::from(max_v) * 8))
}

pub(crate) fn strip_leading_restart_marker(segment: &[u8]) -> &[u8] {
    if segment.len() >= 2 && segment[0] == 0xFF && (0xD0..=0xD7).contains(&segment[1]) {
        &segment[2..]
    } else {
        segment
    }
}

pub(crate) fn strip_trailing_restart_marker(segment: &[u8]) -> &[u8] {
    if segment.len() >= 2 {
        let tail = &segment[segment.len() - 2..];
        if tail[0] == 0xFF && (0xD0..=0xD7).contains(&tail[1]) {
            return &segment[..segment.len() - 2];
        }
    }
    segment
}

pub(crate) fn strip_trailing_eoi_marker(segment: &[u8]) -> &[u8] {
    if segment.len() >= 2 && segment[segment.len() - 2..] == [0xFF, 0xD9] {
        &segment[..segment.len() - 2]
    } else {
        segment
    }
}

/// Zero the header's DRI so a stream that holds one interval's entropy data
/// decodes without restart markers.
pub(crate) fn disable_jpeg_restart_interval(header: &mut [u8]) {
    let interval = jpeg_header_segments(header)
        .find(|segment| segment.marker == 0xDD)
        .filter(|segment| matches!(parse_dri(segment.payload), Ok(Some(_))))
        .map(|segment| segment.payload_offset);
    if let Some(offset) = interval {
        header[offset..offset + 2].fill(0);
    }
}

pub(crate) fn patch_jpeg_sof0_dimensions(
    data: &mut [u8],
    width: u32,
    height: u32,
) -> Result<(), WsiError> {
    let unsupported = |reason: String| Err(WsiError::Unsupported { reason });
    if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
        return unsupported(format!(
            "NDPI JPEG passthrough requires u16 SOF dimensions, got {width}x{height}"
        ));
    }
    let sof = jpeg_sof_segment(data)
        .map(|segment| (segment.marker, segment.marker_offset, segment.payload.len()));
    match sof {
        Some((0xC0, sof_offset, payload_len)) if payload_len >= 5 => {
            super::set_sof_dimensions(data, sof_offset, width as u16, height as u16);
            Ok(())
        }
        Some((0xC0, ..)) => unsupported("NDPI JPEG passthrough SOF0 segment is truncated".into()),
        Some(_) => {
            unsupported("NDPI JPEG passthrough only supports Baseline JPEG SOF0 frames".into())
        }
        None => {
            unsupported("NDPI JPEG passthrough could not find a Baseline JPEG SOF0 marker".into())
        }
    }
}
