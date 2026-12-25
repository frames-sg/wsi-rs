//! Codec descriptions of stored TIFF tiles and strips, from IFD tags and JPEG
//! color markers.

use super::*;
use crate::decode::jpeg::frame::{jpeg_adobe_color_hint, jpeg_sof_color_hint};
use crate::decode::jpeg::is_sof_marker;

/// Minimum read size while walking JPEG marker segments to the color markers.
const JPEG_MARKER_READ_BYTES: u64 = 1024;
/// Adobe APP14 payload bytes through the color transform flag.
const ADOBE_APP14_COLOR_BYTES: u64 = 12;
/// SOF payload bytes through the third component, all [`jpeg_sof_color_hint`] reads.
const SOF_COLOR_BYTES: u64 = 6 + 3 * 3;

pub(in super::super) struct UnitCodec {
    pub(in super::super) codec: EncodedCodec,
    pub(in super::super) framing: StoredFraming,
    /// Units per pixel: `SamplesPerPixel` when each sample plane is stored
    /// separately (`PlanarConfiguration` 2), otherwise 1.
    pub(in super::super) planes: u64,
    pub(in super::super) tiled: Option<TiledGeometry>,
    /// Set when each JPEG unit's markers decide its color. `codec` then describes
    /// units whose markers leave it undecided.
    pub(in super::super) marker_color: Option<MarkerColorCodecs>,
}

pub(in super::super) struct MarkerColorCodecs {
    rgb: EncodedCodec,
    ycbcr: EncodedCodec,
}

#[derive(Clone, Copy)]
pub(in super::super) struct TiledGeometry {
    /// Stored (padded) tile size, `TileWidth` x `TileLength`.
    pub(in super::super) tile_width: u32,
    pub(in super::super) tile_height: u32,
    pub(in super::super) tiles_per_plane: u64,
}

/// Whether [`RawCompressedTile`] can describe `codec`'s stored bytes. It cannot
/// state predictors, planar or foreign-endian samples, or subsampled YCbCr.
pub(in super::super) fn bare_payload_is_self_describing(codec: &UnitCodec) -> bool {
    codec.planes == 1 && bare_codec_is_self_describing(&codec.codec)
}

pub(in super::super) fn bare_codec_is_self_describing(codec: &EncodedCodec) -> bool {
    let native = if cfg!(target_endian = "little") {
        ByteOrder::LittleEndian
    } else {
        ByteOrder::BigEndian
    };
    codec.planar_configuration() == PlanarConfiguration::Chunky
        && codec.predictor() == Predictor::None
        && (codec.bits_per_sample() <= 8 || codec.byte_order() == Some(native))
        && !ycbcr_is_subsampled(codec)
}

pub(in super::super) fn ycbcr_is_subsampled(codec: &EncodedCodec) -> bool {
    codec.photometric_interpretation() == EncodedTilePhotometricInterpretation::YbrFull422
        && codec.chroma_subsampling() != Some((1, 1))
}

impl TiffPixelReader {
    /// `jpeg_tables` are the tables the reader decodes the IFD with, possibly
    /// inherited from another level.
    pub(in super::super) fn tiff_unit_codec(
        &self,
        ifd_id: IfdId,
        compression: Compression,
        jpeg_tables: Option<&[u8]>,
    ) -> Result<UnitCodec, WsiError> {
        let invalid = |reason: String| WsiError::Unsupported {
            reason: format!("TIFF IFD {ifd_id} cannot be described as encoded units: {reason}"),
        };
        let tag = |tag| self.container.get_u32(ifd_id, tag).ok();
        let default_samples = match compression {
            Compression::Jpeg | Compression::Jp2kRgb | Compression::Jp2kYcbcr => 3,
            _ => 1,
        };
        let samples = tag(tags::SAMPLES_PER_PIXEL).unwrap_or(default_samples);
        let samples_u16 = u16::try_from(samples)
            .ok()
            .filter(|&samples| samples > 0)
            .ok_or_else(|| invalid(format!("unsupported SamplesPerPixel {samples}")))?;
        let bits = self.uniform_bits_per_sample(ifd_id).map_err(invalid)?;
        let planes = if samples > 1 && tag(tags::PLANAR_CONFIGURATION) == Some(2) {
            u64::from(samples)
        } else {
            1
        };

        let mut marker_color = None;
        let (mut codec, framing) = match compression {
            Compression::Jpeg => {
                if tag(tags::COMPRESSION) == Some(6) {
                    return Err(invalid(
                        "old-style JPEG (compression 6) units are not self-contained JPEG streams"
                            .into(),
                    ));
                }
                let photometric_tag = tag(tags::PHOTOMETRIC);
                let subsampling = if photometric_tag == Some(6) {
                    self.ycbcr_subsampling(ifd_id)
                } else {
                    None
                };
                let tables: Option<Arc<[u8]>> = jpeg_tables.map(Arc::from);
                let jpeg_codec = |photometric| {
                    let mut codec = EncodedCodec::new(compression, bits, samples_u16, photometric);
                    if let Some((horizontal, vertical)) = subsampling {
                        codec = codec.with_chroma_subsampling(horizontal, vertical);
                    }
                    if planes > 1 {
                        codec = codec.with_planar_configuration(PlanarConfiguration::Planar);
                    }
                    match &tables {
                        Some(tables) => codec.with_jpeg_tables(tables.clone()),
                        None => codec,
                    }
                };
                // The decoder takes color markers from the shared tables
                // before the unit's own.
                let tables_hint = match (samples, jpeg_tables) {
                    (3, Some(tables)) => jpeg_bitstream_color_hint(&[], Some(tables)),
                    _ => JpegBitstreamColorHint::Unknown,
                };
                if self.jpeg_color_is_left_to_markers(photometric_tag, samples, planes, tables_hint)
                {
                    marker_color = Some(MarkerColorCodecs {
                        rgb: jpeg_codec(EncodedTilePhotometricInterpretation::Rgb),
                        ycbcr: jpeg_codec(EncodedTilePhotometricInterpretation::YbrFull422),
                    });
                }
                let photometric =
                    self.tiff_jpeg_photometric(photometric_tag, samples, tables_hint)?;
                let framing = if tables.is_some() {
                    StoredFraming::JpegTables
                } else {
                    StoredFraming::Standalone
                };
                (jpeg_codec(photometric), framing)
            }
            Compression::Jp2kRgb | Compression::Jp2kYcbcr => {
                let (bits, samples, photometric) =
                    self.tiled_ifd_jp2k_format(ifd_id, compression)?;
                (
                    EncodedCodec::new(compression, bits, samples, photometric),
                    StoredFraming::Standalone,
                )
            }
            _ => {
                self.require_unsigned_samples(ifd_id).map_err(invalid)?;
                let photometric = bare_photometric(tag(tags::PHOTOMETRIC), samples)
                    .map_err(|reason| invalid(reason.into()))?;
                let codec = EncodedCodec::new(compression, bits, samples_u16, photometric);
                if compression == Compression::JpegXr {
                    // Each JPEG XR tile is a complete JPEG XR image.
                    (codec, StoredFraming::Standalone)
                } else {
                    let predictor = match tag(tags::PREDICTOR).unwrap_or(1) {
                        1 => Predictor::None,
                        2 => Predictor::Horizontal,
                        3 => Predictor::FloatingPoint,
                        other => return Err(invalid(format!("unsupported Predictor {other}"))),
                    };
                    let byte_order = match self.container.endian() {
                        crate::formats::tiff_family::container::Endian::Little => {
                            ByteOrder::LittleEndian
                        }
                        crate::formats::tiff_family::container::Endian::Big => ByteOrder::BigEndian,
                    };
                    let mut codec = codec.with_predictor(predictor).with_byte_order(byte_order);
                    if photometric == EncodedTilePhotometricInterpretation::YbrFull422 {
                        // TIFF packs raw YCbCr samples by their subsampling, 2x2 by default.
                        let (horizontal, vertical) =
                            self.ycbcr_subsampling(ifd_id).unwrap_or((2, 2));
                        codec = codec.with_chroma_subsampling(horizontal, vertical);
                    }
                    (codec, StoredFraming::BarePayload)
                }
            }
        };
        if planes > 1 {
            codec = codec.with_planar_configuration(PlanarConfiguration::Planar);
        }
        Ok(UnitCodec {
            codec,
            framing,
            planes,
            tiled: self.tiled_geometry(ifd_id, planes).map_err(invalid)?,
            marker_color,
        })
    }

    /// Chroma subsampling or an Adobe APP14 marker overrides an RGB or absent
    /// Photometric tag, and Philips tags never describe the color transform.
    /// Shared tables that decide the color decide it for every unit.
    fn jpeg_color_is_left_to_markers(
        &self,
        photometric_tag: Option<u32>,
        samples: u32,
        planes: u64,
        tables_hint: JpegBitstreamColorHint,
    ) -> bool {
        let philips = self.layout.dataset.properties.vendor() == Some("philips");
        samples == 3
            && planes == 1
            && tables_hint == JpegBitstreamColorHint::Unknown
            && (philips || photometric_tag.unwrap_or(2) == 2)
    }

    /// The codec of `codec`'s unit stored at `range`, which must lie inside
    /// the file.
    ///
    /// When [`UnitCodec::marker_color`] is set, the unit's marker segments
    /// are walked to its first Adobe APP14 or SOF segment, as the decoder
    /// reads them: positioned reads of at most [`JPEG_MARKER_READ_BYTES`]
    /// each, one per stretch of short segments and one more per segment too
    /// long for the current read, which is skipped by its stated length.
    /// No read passes the unit's byte count, a typical tile costs a single
    /// 1 KiB read, and nothing is cached per tile. A unit whose color
    /// markers cannot be reached inside its byte count fails rather than
    /// taking the tags' default. Other IFDs read nothing here.
    pub(in super::super) fn unit_codec(
        &self,
        req: &TileRequest,
        codec: &UnitCodec,
        range: ByteRange,
    ) -> Result<EncodedCodec, WsiError> {
        let Some(marker_color) = &codec.marker_color else {
            return Ok(codec.codec.clone());
        };
        let hint = self.jpeg_unit_color_hint(req, range)?;
        Ok(match self.tiff_jpeg_photometric(None, 3, hint)? {
            EncodedTilePhotometricInterpretation::Rgb => marker_color.rgb.clone(),
            _ => marker_color.ycbcr.clone(),
        })
    }

    /// Like [`jpeg_bitstream_color_hint`] on the whole stream, the first Adobe
    /// APP14 or SOF segment decides, but stray header bytes are refused, not
    /// skipped.
    fn jpeg_unit_color_hint(
        &self,
        req: &TileRequest,
        range: ByteRange,
    ) -> Result<JpegBitstreamColorHint, WsiError> {
        let fail = |reason: &str| {
            WsiError::tile_read(
                req,
                format!(
                    "the {}-byte JPEG at file offset {} {reason}, so its color markers \
                     cannot be read",
                    range.length, range.offset
                ),
            )
        };
        let mut window = UnitWindow {
            container: &self.container,
            range,
            start: 0,
            bytes: Vec::new(),
        };
        if window.get(0, 2)? != [0xFF, 0xD8] {
            return Err(fail("does not start with SOI"));
        }
        let mut pos = 2u64;
        loop {
            let head = window.get(pos, 4)?.to_vec();
            let (marker, length) = match head.as_slice() {
                [] => return Err(fail("ends before its frame header")),
                // A fill byte in front of a marker.
                [0xFF, 0xFF, ..] => {
                    pos += 1;
                    continue;
                }
                [0xFF, 0xD0..=0xD7, ..] => {
                    pos += 2;
                    continue;
                }
                [0xFF, marker @ (0x00 | 0xD8 | 0xD9), ..] => {
                    return Err(fail(&format!(
                        "has marker FF{marker:02X} before its frame header"
                    )))
                }
                [0xFF, marker, high, low] => {
                    (*marker, u64::from(u16::from_be_bytes([*high, *low])))
                }
                [0xFF, ..] => return Err(fail("ends inside a marker segment header")),
                _ => return Err(fail("has bytes outside its marker segments")),
            };
            let end = pos + 2 + length;
            if length < 2 || end > range.length {
                return Err(fail(&format!(
                    "has a FF{marker:02X} segment of length {length} that overruns it"
                )));
            }
            if marker == 0xDA {
                return Err(fail("starts a scan before its frame header"));
            }
            let payload_len = length - 2;
            if is_sof_marker(marker) {
                let payload = window.get(pos + 4, payload_len.min(SOF_COLOR_BYTES))?;
                return Ok(jpeg_sof_color_hint(payload));
            }
            if marker == 0xEE && payload_len >= ADOBE_APP14_COLOR_BYTES {
                let payload = window.get(pos + 4, ADOBE_APP14_COLOR_BYTES)?;
                if let Some(hint) = jpeg_adobe_color_hint(payload) {
                    return Ok(hint);
                }
            }
            pos = end;
        }
    }

    /// The color of a TIFF JPEG for raw reads and locations alike, from its color
    /// markers' `hint` and the Photometric tag, which defaults to RGB.
    pub(in super::super) fn tiff_jpeg_photometric(
        &self,
        photometric: Option<u32>,
        samples: u32,
        hint: JpegBitstreamColorHint,
    ) -> Result<EncodedTilePhotometricInterpretation, WsiError> {
        if self.layout.dataset.properties.vendor() == Some("philips") {
            // The Philips decoder follows the bitstream, which defaults to YCbCr.
            return Ok(match (samples, hint) {
                (1, _) => EncodedTilePhotometricInterpretation::Monochrome2,
                (_, JpegBitstreamColorHint::Rgb) => EncodedTilePhotometricInterpretation::Rgb,
                _ => EncodedTilePhotometricInterpretation::YbrFull422,
            });
        }
        tiff_jpeg_encoded_photometric_interpretation(photometric.unwrap_or(2), samples, hint)
    }

    /// Defaults to 8 when `BitsPerSample` is absent.
    fn uniform_bits_per_sample(&self, ifd_id: IfdId) -> Result<u16, String> {
        let bits = self
            .container
            .bits_per_sample(ifd_id)
            .map_err(|err| format!("mixed or invalid BitsPerSample: {err}"))?;
        u16::try_from(bits)
            .ok()
            .filter(|&bits| bits > 0)
            .ok_or_else(|| format!("unsupported BitsPerSample {bits}"))
    }

    fn require_unsigned_samples(&self, ifd_id: IfdId) -> Result<(), String> {
        match self.container.sample_format(ifd_id) {
            Ok(1) => Ok(()),
            Ok(format) => Err(format!(
                "SampleFormat {format} is not unsigned integer, which encoded codec \
                 descriptions cannot state"
            )),
            Err(err) => Err(format!("mixed or invalid SampleFormat: {err}")),
        }
    }

    fn ycbcr_subsampling(&self, ifd_id: IfdId) -> Option<(u8, u8)> {
        let values = self
            .container
            .get_u64_array(ifd_id, tags::YCBCR_SUBSAMPLING)
            .ok()?;
        match values {
            [horizontal, vertical] => Some((
                u8::try_from(*horizontal).ok()?,
                u8::try_from(*vertical).ok()?,
            )),
            _ => None,
        }
    }

    /// Returns `None` for strip images.
    fn tiled_geometry(&self, ifd_id: IfdId, planes: u64) -> Result<Option<TiledGeometry>, String> {
        let (Ok(tile_width), Ok(tile_height)) = (
            self.container.get_u32(ifd_id, tags::TILE_WIDTH),
            self.container.get_u32(ifd_id, tags::TILE_LENGTH),
        ) else {
            return Ok(None);
        };
        if tile_width == 0 || tile_height == 0 {
            return Err(format!("empty TIFF tile size {tile_width}x{tile_height}"));
        }
        let dimension = |tag, name| {
            self.container
                .get_u64(ifd_id, tag)
                .map_err(|err| format!("failed to read TIFF {name}: {err}"))
        };
        let width = dimension(tags::IMAGE_WIDTH, "image width")?;
        let height = dimension(tags::IMAGE_LENGTH, "image height")?;
        let tiles_per_plane = width
            .div_ceil(u64::from(tile_width))
            .checked_mul(height.div_ceil(u64::from(tile_height)))
            .filter(|tiles| planes == 1 || tiles.checked_mul(planes).is_some())
            .ok_or_else(|| "TIFF tile count overflows u64".to_string())?;
        Ok(Some(TiledGeometry {
            tile_width,
            tile_height,
            tiles_per_plane,
        }))
    }
}

/// Positioned reads of one stored unit, keeping the last one.
struct UnitWindow<'a> {
    container: &'a TiffContainer,
    range: ByteRange,
    /// Unit offset of `bytes`.
    start: u64,
    bytes: Vec<u8>,
}

impl UnitWindow<'_> {
    /// Up to `len` bytes at unit offset `at`, fewer where the unit ends.
    fn get(&mut self, at: u64, len: u64) -> Result<&[u8], WsiError> {
        let len = len.min(self.range.length.saturating_sub(at));
        if len == 0 {
            return Ok(&[]);
        }
        let held = self.start + self.bytes.len() as u64;
        if at < self.start || at + len > held {
            let read = len.max(JPEG_MARKER_READ_BYTES).min(self.range.length - at);
            self.bytes = self
                .container
                .pread(self.range.offset + at, read)
                .map_err(|err| err.into_wsi_error(self.container.path()))?;
            self.start = at;
        }
        let from = (at - self.start) as usize;
        Ok(&self.bytes[from..from + len as usize])
    }
}

/// Matches the TIFF raw-sample decoder for bare payloads and JPEG XR.
fn bare_photometric(
    photometric: Option<u32>,
    samples: u32,
) -> Result<EncodedTilePhotometricInterpretation, &'static str> {
    match (
        samples,
        photometric.unwrap_or(if samples == 1 { 1 } else { 2 }),
    ) {
        // A single sample under an RGB tag is read as grayscale.
        (1, 1 | 2) => Ok(EncodedTilePhotometricInterpretation::Monochrome2),
        (1, 0) => Ok(EncodedTilePhotometricInterpretation::Monochrome1),
        (3, 2) => Ok(EncodedTilePhotometricInterpretation::Rgb),
        (3, 6) => Ok(EncodedTilePhotometricInterpretation::YbrFull422),
        _ => Err("only grayscale, RGB and YCbCr samples can be described"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_photometric_maps_tiff_photometric_tags() {
        use EncodedTilePhotometricInterpretation::{Monochrome1, Monochrome2, Rgb, YbrFull422};
        assert_eq!(bare_photometric(Some(0), 1), Ok(Monochrome1));
        assert_eq!(bare_photometric(Some(1), 1), Ok(Monochrome2));
        assert_eq!(bare_photometric(None, 1), Ok(Monochrome2));
        assert_eq!(bare_photometric(None, 3), Ok(Rgb));
        assert_eq!(bare_photometric(Some(6), 3), Ok(YbrFull422));
        assert!(bare_photometric(Some(3), 1).is_err());
    }
}
