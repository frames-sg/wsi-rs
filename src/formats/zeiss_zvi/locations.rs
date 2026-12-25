//! Each plane is one compound-file stream holding an image header, then a
//! payload of little-endian grayscale samples, zlib data after a `WZL` header,
//! or a JPEG.

use super::model::{ZviCompression, ZviPlane, ZviSlide, ZviTileSource};
use super::sectors::CfbSectorMap;
use super::*;
use crate::decode::jpeg::frame::{jpeg_sof_dimensions, jpeg_sof_segment};
use crate::decode::jpeg::lossless::lossless_crop_raw_tile;
use crate::decode::jpeg::{set_sof_dimensions, standalone_raw_jpeg_tile};

/// Payload bytes first read for a JPEG header. Each further read is four times as long.
const JPEG_HEADER_READ_BYTES: u64 = 4 * 1024;

impl ZviSlide {
    /// A tile that is a window of its plane reports the whole payload and its
    /// window in it.
    pub(super) fn tile_location(&self, req: &TileRequest) -> Result<TileLocation, WsiError> {
        let ZviTileSource::Plane { index, window } = self.tile_source(req)? else {
            return Ok(TileLocation::Absent);
        };
        let plane = &self.planes[index];
        let segments = self.payload_segments()?[index].clone();
        let plane_size = (plane.width, plane.height);
        let (codec, framing, (width, height)) = match plane.compression {
            ZviCompression::Raw => (
                bare_codec(Compression::None, plane)?,
                StoredFraming::BarePayload,
                plane_size,
            ),
            ZviCompression::Zlib => (
                bare_codec(Compression::Deflate, plane)?,
                StoredFraming::BarePayload,
                plane_size,
            ),
            ZviCompression::Jpeg => {
                let frame = self.read_jpeg_frame(plane)?;
                let codec = EncodedCodec::new(
                    frame.compression(),
                    frame.bits_allocated(),
                    frame.samples_per_pixel(),
                    frame.photometric_interpretation(),
                );
                let frame_size = (frame.width(), frame.height());
                (codec, StoredFraming::Standalone, frame_size)
            }
        };
        let unit = EncodedUnit::builder(self.source_path.clone(), codec, width, height)
            .segments(segments)
            .framing(framing)
            .source_region(window)
            .tile_region(PixelRect::new(0, 0, window.width, window.height))
            .build(self.source_identity.length())?;
        TileLocation::stored_unit(window.width, window.height, unit)
    }

    /// See `ZviReader::read_raw_compressed_tile`.
    pub(super) fn read_raw_compressed_tile(
        &self,
        req: &TileRequest,
    ) -> Result<RawCompressedTile, WsiError> {
        let (index, window) = match self.tile_source(req)? {
            ZviTileSource::Plane { index, window } => (index, window),
            ZviTileSource::Missing(reason) => {
                return Err(WsiError::Unsupported {
                    reason: format!(
                        "{reason}: ZVI tile ({}, {}) has no stored pixels (tile_location reports it Absent)",
                        req.col, req.row
                    ),
                })
            }
        };
        let plane = &self.planes[index];
        let bits = plane_bits(plane)?;
        let whole_plane = window == PixelRect::new(0, 0, plane.width, plane.height);
        let tile = |compression, width, height| {
            RawCompressedTile::builder(compression)
                .dimensions(width, height)
                .bits_allocated(bits)
                .samples_per_pixel(1)
                .photometric_interpretation(EncodedTilePhotometricInterpretation::Monochrome2)
        };
        let built = match (plane.compression, whole_plane) {
            (ZviCompression::Raw, true) => tile(Compression::None, plane.width, plane.height)
                .data(host_order_samples(self.read_plane_payload(plane)?, bits)),
            (ZviCompression::Zlib, true) => tile(Compression::Deflate, plane.width, plane.height)
                .data(self.read_plane_payload(plane)?),
            (ZviCompression::Jpeg, true) => return self.raw_whole_jpeg(plane),
            (ZviCompression::Jpeg, false) => {
                return lossless_crop_raw_tile(
                    self.read_plane_payload(plane)?,
                    window,
                    self.lossless_crop_bytes,
                    self.encoded_unit_bytes,
                );
            }
            (ZviCompression::Raw | ZviCompression::Zlib, false) => {
                let samples = self.plane_window_bytes(plane, window)?;
                tile(Compression::None, window.width, window.height)
                    .data(host_order_samples(samples, bits))
            }
        };
        Ok(built.build()?)
    }

    /// Returns the JPEG as stored, described from its own header. A frame larger
    /// than the plane holds it in the top-left corner, where decoded reads take it.
    /// A smaller frame is an error.
    fn raw_whole_jpeg(&self, plane: &ZviPlane) -> Result<RawCompressedTile, WsiError> {
        let data = self.read_plane_payload(plane)?;
        let frame = jpeg_frame(&data, plane)?.ok_or_else(missing_scan_header)?;
        Ok(RawCompressedTile::builder(Compression::Jpeg)
            .dimensions(frame.width(), frame.height())
            .bits_allocated(frame.bits_allocated())
            .samples_per_pixel(frame.samples_per_pixel())
            .photometric_interpretation(frame.photometric_interpretation())
            .tile_region_unless_whole(PixelRect::new(0, 0, plane.width, plane.height))
            .data(data)
            .build()?)
    }

    /// [`jpeg_frame`] of the first of several growing payload prefixes that holds the
    /// scan header. The last is the whole payload, whose length was checked against
    /// the encoded-unit limit when the slide was opened.
    fn read_jpeg_frame(&self, plane: &ZviPlane) -> Result<RawCompressedTile, WsiError> {
        let mut len = JPEG_HEADER_READ_BYTES.min(plane.payload_length);
        loop {
            let head = self.read_payload_prefix(plane, len)?;
            if let Some(frame) = jpeg_frame(&head, plane)? {
                return Ok(frame);
            }
            if len == plane.payload_length {
                return Err(missing_scan_header());
            }
            len = len.saturating_mul(4).min(plane.payload_length);
        }
    }

    /// Zero leaves the default reservation of one encoded unit.
    pub(super) fn raw_tile_reservation_hint(&self, req: &TileRequest) -> Result<u64, WsiError> {
        let ZviTileSource::Plane { index, window } = self.tile_source(req)? else {
            return Ok(0);
        };
        let plane = &self.planes[index];
        let whole_plane = window == PixelRect::new(0, 0, plane.width, plane.height);
        Ok(
            if plane.compression == ZviCompression::Jpeg && !whole_plane {
                self.lossless_crop_bytes
            } else {
                0
            },
        )
    }

    /// A failed mapping is not cached, so a later call retries.
    fn payload_segments(&self) -> Result<&[Vec<ByteRange>], WsiError> {
        if let Some(segments) = self.payload_segments.get() {
            return Ok(segments);
        }
        let segments = self.map_payload_segments()?;
        Ok(self.payload_segments.get_or_init(|| segments))
    }

    fn map_payload_segments(&self) -> Result<Vec<Vec<ByteRange>>, WsiError> {
        let file = FileIdentity::open_verified(
            &self.source_path,
            &self.source_identity,
            "ZVI source changed after it was opened",
        )?;
        let invalid = |reason: String| {
            WsiError::invalid_slide(
                &self.source_path,
                format!("ZVI payload locations: {reason}"),
            )
        };
        let mut map = CfbSectorMap::read(
            &file,
            self.source_identity.length(),
            MAX_ZVI_DIRECTORY_ENTRIES,
            self.location_index_limit,
        )
        .map_err(invalid)?;
        let range_bytes = std::mem::size_of::<ByteRange>() as u64;
        let mut retained = 0u64;
        let mut planes = reserved_vec(
            self.planes.len(),
            "ZVI payload location index",
            self.planes.len() as u64,
            self.location_index_limit,
        )?;
        for plane in &self.planes {
            let stream_len = plane
                .payload_offset
                .checked_add(plane.payload_length)
                .ok_or_else(|| invalid(format!("stream {} length overflows", plane.stream_path)))?;
            let ranges = map
                .stream_ranges(
                    &plane.stream_path,
                    stream_len,
                    plane.payload_offset,
                    plane.payload_length,
                )
                .map_err(invalid)?;
            retained =
                retained.saturating_add((ranges.len() as u64 + 2).saturating_mul(range_bytes));
            ensure_within(
                "ZVI payload location index",
                retained,
                self.location_index_limit,
            )?;
            planes.push(ranges);
        }
        Ok(planes)
    }
}

/// Describes the JPEG starting with `data`, or returns `None` if `data` ends before
/// its first scan header does. Malformed markers or an EOI before that header are an
/// error. The result holds only the header, with the repairs decoded reads make: an
/// EOI, and the plane's size in place of a zero frame size.
pub(super) fn jpeg_frame(
    data: &[u8],
    plane: &ZviPlane,
) -> Result<Option<RawCompressedTile>, WsiError> {
    let mut segments = j2k_jpeg::iter_segments(data)
        .skip_while(|segment| matches!(segment, Ok(segment) if segment.marker != 0xDA));
    let scan = match segments.next() {
        Some(Ok(scan)) => scan,
        Some(Err(j2k_jpeg::JpegError::Truncated { .. })) => return Ok(None),
        _ => return Err(missing_scan_header()),
    };
    let mut header = data[..scan.payload_offset + scan.payload.len()].to_vec();
    let frame = jpeg_sof_segment(data)
        .and_then(|sof| Some((sof.marker_offset, jpeg_sof_dimensions(sof.payload)?)));
    if let Some((sof_offset, (width, height))) = frame {
        // A plane side no frame header can state stays zero, which is refused.
        let side = |stated: u32, plane_side: u32| {
            u16::try_from(if stated == 0 { plane_side } else { stated }).unwrap_or(0)
        };
        let (width, height) = (side(width, plane.width), side(height, plane.height));
        set_sof_dimensions(&mut header, sof_offset, width, height);
    }
    header.extend_from_slice(&[0xFF, 0xD9]);
    standalone_raw_jpeg_tile(header).map(Some)
}

fn missing_scan_header() -> WsiError {
    WsiError::Unsupported {
        reason: "ZVI JPEG plane has no scan header".into(),
    }
}

/// The codec of a raw or zlib plane.
fn bare_codec(compression: Compression, plane: &ZviPlane) -> Result<EncodedCodec, WsiError> {
    let bits = plane_bits(plane)?;
    let codec = EncodedCodec::new(
        compression,
        bits,
        1,
        EncodedTilePhotometricInterpretation::Monochrome2,
    );
    Ok(if bits > 8 {
        codec.with_byte_order(ByteOrder::LittleEndian)
    } else {
        codec
    })
}

pub(super) fn plane_bits(plane: &ZviPlane) -> Result<u16, WsiError> {
    match plane.bytes_per_sample {
        1 => Ok(8),
        2 => Ok(16),
        other => Err(WsiError::Unsupported {
            reason: format!("unsupported ZVI sample byte depth {other}"),
        }),
    }
}

fn host_order_samples(mut samples: Vec<u8>, bits: u16) -> Vec<u8> {
    if bits == 16 && cfg!(target_endian = "big") {
        for word in samples.as_chunks_mut::<2>().0 {
            word.swap(0, 1);
        }
    }
    samples
}
