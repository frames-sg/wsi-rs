//! Raw JPEG tiles cut losslessly from larger stored JPEGs: Ventana subtiles,
//! strip-level tiles and NDPI whole-level JPEGs.

use super::*;
use crate::core::limits::ensure_within;
use crate::decode::jpeg::frame::{merge_missing_jpeg_tables, parse_jpeg_frame_info, JpegFrameInfo};
use crate::decode::jpeg::lossless::{
    lossless_crop_coefficient_budget, lossless_crop_jpeg_stack, lossless_crop_or_whole_jpeg,
    lossless_crop_output_bound,
};

impl TiffPixelReader {
    /// Crops `rect` from standalone JPEG `parts` stacked top to bottom without
    /// changing quantized coefficients. A single part matching `rect` passes
    /// through unchanged, including progressive JPEG.
    ///
    /// Sources, coefficients and worst-case output share the lossless-crop limit.
    /// A single part whose crop exceeds it is returned whole with `tile_region`,
    /// while stacked parts fail with [`WsiError::ResourceLimit`]. Output must also
    /// fit the encoded-unit limit. `photometric` reports how the source decodes.
    pub(super) fn lossless_jpeg_raw_tile(
        &self,
        mut parts: Vec<Vec<u8>>,
        rect: PixelRect,
        photometric: impl FnOnce(
            &[u8],
            &JpegFrameInfo,
        ) -> Result<EncodedTilePhotometricInterpretation, WsiError>,
    ) -> Result<RawCompressedTile, WsiError> {
        let whole_part = match parts.as_slice() {
            [part] if rect.x == 0 && rect.y == 0 => parse_jpeg_frame_info(part)
                .filter(|info| (info.width, info.height) == (rect.width, rect.height)),
            _ => None,
        };
        let (data, info, tile_region) = match whole_part {
            Some(info) => (parts.swap_remove(0), info, rect),
            None => {
                let source_bytes = parts
                    .iter()
                    .fold(0u64, |total, part| total.saturating_add(part.len() as u64));
                let budget = lossless_crop_coefficient_budget(
                    self.container.limits().lossless_crop_bytes(),
                    source_bytes,
                    (rect.width, rect.height),
                );
                let tuple = (rect.x, rect.y, rect.width, rect.height);
                let crop = if parts.len() == 1 {
                    lossless_crop_or_whole_jpeg(
                        parts.swap_remove(0),
                        tuple,
                        budget,
                        self.container.limits().encoded_unit_bytes(),
                    )?
                } else {
                    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
                    lossless_crop_jpeg_stack(&parts, tuple, budget)?
                };
                let tile_region = crop.checked_tile_region((rect.width, rect.height))?;
                (crop.data, crop.info, tile_region)
            }
        };
        self.check_raw_output_limit(data.len(), "lossless JPEG crop output")?;
        let photometric_interpretation = photometric(&data, &info)?;
        Ok(RawCompressedTile::builder(Compression::Jpeg)
            .dimensions(info.width, info.height)
            .bits_allocated(info.bits_allocated)
            .samples_per_pixel(info.samples_per_pixel)
            .photometric_interpretation(photometric_interpretation)
            .tile_region_unless_whole(tile_region)
            .data(data)
            .build()?)
    }

    /// A raw JPEG of the `rect` of TIFF JPEG `units`, one stored tile or
    /// strips stacked top to bottom, with `jpeg_tables` merged into each.
    /// Progressive units are accepted; the crop validates every frame.
    pub(super) fn tiff_jpeg_units_raw_tile(
        &self,
        ifd_id: IfdId,
        units: &[EncodedUnit],
        rect: PixelRect,
        jpeg_tables: Option<&[u8]>,
    ) -> Result<RawCompressedTile, WsiError> {
        let merged_tables = jpeg_tables.map_or(0, |tables| tables.len() as u64);
        self.check_lossless_crop_sources(units, rect, merged_tables)?;
        let parts = units
            .iter()
            .map(|unit| merge_missing_jpeg_tables(self.read_single_segment(unit)?, jpeg_tables))
            .collect::<Result<Vec<_>, WsiError>>()?;
        self.lossless_jpeg_raw_tile(parts, rect, |data, info| {
            self.tiff_jpeg_raw_photometric_with_tables(ifd_id, data, jpeg_tables, info)
        })
    }

    /// Rejects crops from location metadata before reading any unit. Each unit is
    /// sized as prepared, with its framing and up to `merged_tables` bytes of JPEG
    /// tables. One unit only has to fit the encoded-unit limit because an oversized
    /// crop can return the whole JPEG. Stacked units have no such fallback, so they
    /// and their worst-case output must fit the lossless-crop limit.
    fn check_lossless_crop_sources(
        &self,
        units: &[EncodedUnit],
        rect: PixelRect,
        merged_tables: u64,
    ) -> Result<(), WsiError> {
        let limits = self.container.limits();
        let (prepared, _) = crop_source_preparation(units, merged_tables);
        let (requested, limit, resource) = match units {
            [_] => (
                prepared,
                limits.encoded_unit_bytes(),
                "encoded tile/frame unit",
            ),
            _ => (
                prepared.saturating_add(lossless_crop_output_bound(
                    prepared,
                    rect.width,
                    rect.height,
                )),
                limits.lossless_crop_bytes(),
                "lossless JPEG crop sources and output",
            ),
        };
        ensure_within(resource, requested, limit).map(drop)
    }

    /// Transient bytes reserved for raw subtile, strip or NDPI level JPEG reads,
    /// or `None` for other reads. Uses the larger of unit preparation and, for
    /// crops, the lossless-crop limit.
    pub(super) fn raw_jpeg_unit_reservation(
        &self,
        req: &TileRequest,
    ) -> Result<Option<u64>, WsiError> {
        let (location, merged_tables) = match self.tile_source_for(req)? {
            // Only tiles no restart interval serves read the level JPEG, and only
            // when it can be located.
            TileSource::NdpiJpeg { .. } => match self.ndpi_level_jpeg_location(req) {
                Ok(Some(location)) => (location, 0),
                Ok(None) | Err(_) => return Ok(None),
            },
            TileSource::NdpiFullDecode { .. } => (self.tiff_tile_location(req)?, 0),
            TileSource::TiledIfdSubtiles {
                compression: Compression::Jpeg,
                jpeg_tables,
                ..
            }
            | TileSource::StrippedLevel {
                compression: Compression::Jpeg,
                jpeg_tables,
                ..
            } => (
                self.tiff_tile_location(req)?,
                jpeg_tables.as_ref().map_or(0, |tables| tables.len() as u64),
            ),
            _ => return Ok(None),
        };
        let TileLocation::Stored(stored) = location else {
            return Ok(None);
        };
        let (prepared, preparation) = crop_source_preparation(stored.units(), merged_tables);
        let preparing = prepared.saturating_add(preparation);
        let crops = match stored.units() {
            [unit] => {
                let (width, height) = unit.stored_size();
                unit.source_region() != PixelRect::new(0, 0, width, height)
            }
            _ => true,
        };
        Ok(Some(if crops {
            self.container.limits().lossless_crop_bytes().max(preparing)
        } else {
            preparing
        }))
    }

    /// Raw output can exceed the encoded-unit limit even when its source fits.
    pub(super) fn check_raw_output_limit(
        &self,
        len: usize,
        resource: &'static str,
    ) -> Result<(), WsiError> {
        let limit = self.container.limits().encoded_unit_bytes();
        ensure_within(resource, len as u64, limit).map(drop)
    }

    /// Enforces the encoded-unit limit before reading the segment.
    pub(super) fn read_single_segment(&self, unit: &EncodedUnit) -> Result<Vec<u8>, WsiError> {
        let [segment] = unit.segments() else {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "expected one stored segment, the unit has {}",
                    unit.segments().len()
                ),
            });
        };
        let limit = self.container.limits().encoded_unit_bytes();
        ensure_within("encoded tile/frame unit", segment.length, limit)?;
        self.container
            .pread(segment.offset, segment.length)
            .map_err(|err| err.into_wsi_error(self.container.path()))
    }

    /// Passes through a whole NDPI level JPEG or losslessly crops the tile from
    /// it. Used for levels without restart markers and for tiles whose restart
    /// intervals cannot be located or cross image rows. Limits follow
    /// [`Self::lossless_jpeg_raw_tile`].
    pub(super) fn read_ndpi_level_jpeg_raw_tile(
        &self,
        req: &TileRequest,
        location: TileLocation,
    ) -> Result<RawCompressedTile, WsiError> {
        let unit = match location {
            TileLocation::Stored(stored) => stored
                .single_unit()
                .cloned()
                .ok_or_else(|| WsiError::tile_read(req, "NDPI level JPEG has several units"))?,
            TileLocation::NotAddressable(_) => {
                return Err(WsiError::Unsupported {
                    reason: "the NDPI level JPEG states no frame size and the level exceeds the \
                             65535-pixel JPEG frame limit, so no standard JPEG holds its tiles"
                        .into(),
                })
            }
            TileLocation::Absent => {
                return Err(WsiError::tile_read(req, "NDPI level stores no JPEG"));
            }
        };
        let ifd_id = match self.tile_source_for(req)? {
            TileSource::NdpiJpeg { ifd_id, .. } | TileSource::NdpiFullDecode { ifd_id, .. } => {
                *ifd_id
            }
            _ => return Err(WsiError::tile_read(req, "source is not an NDPI JPEG level")),
        };
        self.check_lossless_crop_sources(std::slice::from_ref(&unit), unit.source_region(), 0)?;
        let stream = framed_stream(&unit, self.read_single_segment(&unit)?)?;
        self.lossless_jpeg_raw_tile(vec![stream], unit.source_region(), |data, info| {
            self.tiff_jpeg_raw_photometric(ifd_id, data, info)
        })
    }
}

/// Returns the prepared stream bytes, counting framing and up to
/// `merged_tables` per unit, and the largest extra copy held while preparing
/// one. Standalone units without tables are not copied.
fn crop_source_preparation(units: &[EncodedUnit], merged_tables: u64) -> (u64, u64) {
    let stored = |unit: &EncodedUnit| unit.stored_len().unwrap_or(u64::MAX);
    let prepared = units.iter().fold(0u64, |total, unit| {
        let framed = stored(unit)
            .saturating_add((unit.prefix().len() + unit.suffix().len()) as u64)
            .saturating_add(merged_tables);
        total.saturating_add(framed)
    });
    let preparation = units
        .iter()
        .filter(|unit| merged_tables > 0 || unit.framing() != StoredFraming::Standalone)
        .map(|unit| stored(unit).saturating_add(merged_tables))
        .max()
        .unwrap_or(0);
    (prepared, preparation)
}

/// Consumes the stored bytes so they are released after framing.
fn framed_stream(unit: &EncodedUnit, bytes: Vec<u8>) -> Result<Vec<u8>, WsiError> {
    if unit.framing() == StoredFraming::Standalone {
        return Ok(bytes);
    }
    unit.assemble([bytes.as_slice()])
}
