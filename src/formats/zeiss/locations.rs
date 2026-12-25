//! CZI tile locations and raw tiles built from the subblocks that paint them.
//!
//! A tile of the regular output grid is painted by the subblocks the directory
//! places over it, in `DirectorySubBlockInfo::paint_order`.

use super::metadata::level_ratio;
use super::slide::{checked_subblock, ZeissSlide};
use super::*;
use crate::decode::jpeg::lossless::lossless_crop_raw_tile;

struct SubblockPlacement {
    info: DirectorySubBlockInfo,
    /// The part of the stored image inside the tile.
    source: PixelRect,
    /// Where `source` lands in the tile.
    target: PixelRect,
}

/// The subblocks that paint one tile, in paint order.
struct TilePlacements {
    width: u32,
    height: u32,
    placements: Vec<SubblockPlacement>,
}

impl TilePlacements {
    fn covers_whole_tile(&self, placement: &SubblockPlacement) -> bool {
        placement.target == PixelRect::new(0, 0, self.width, self.height)
    }
}

impl ZeissSlide {
    /// Locations of the subblocks that paint `req`, in paint order. Later units
    /// cover earlier ones. Units beneath one that covers the whole tile are omitted.
    pub(super) fn tile_location(&self, req: &TileRequest) -> Result<TileLocation, WsiError> {
        let tile = self.tile_placements(req)?;
        if tile.placements.is_empty() {
            return Ok(TileLocation::Absent);
        }
        let units = tile
            .placements
            .iter()
            .map(|placement| self.encoded_unit(placement))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TileLocation::Stored(StoredTile::new(
            tile.width,
            tile.height,
            units,
        )?))
    }

    /// Returns a raw tile when the subblocks that paint `req` allow one.
    ///
    /// - One JPEG subblock that is exactly the tile returns its stream.
    /// - One JPEG subblock that covers the tile returns a lossless crop from the MCU
    ///   corner at or before the tile, or its whole stream when the crop does not fit
    ///   `crop_working_set` bytes.
    /// - One JPEG XR subblock that covers the tile returns its whole stream.
    /// - Tiles painted only by uncompressed subblocks return exact RGB samples,
    ///   reordered from the stored B, G, R.
    ///
    /// [`RawCompressedTile::tile_region`] locates the tile in larger streams. Other
    /// compositions fail with [`WsiError::Unsupported`], and [`Self::tile_location`]
    /// reports their parts.
    pub(super) fn read_raw_tile(
        &self,
        req: &TileRequest,
        crop_working_set: u64,
    ) -> Result<RawCompressedTile, WsiError> {
        let tile = self.tile_placements(req)?;
        let unsupported = |detail: String| WsiError::Unsupported {
            reason: format!(
                "Zeiss tile ({}, {}) at level {} {detail}",
                req.col,
                req.row,
                req.level.get()
            ),
        };
        let lossless = |placement: &SubblockPlacement| {
            placement.info.compression == CziCompressionMode::UnCompressed
        };
        match tile.placements.as_slice() {
            [] => Err(unsupported(
                "has no stored subblock; tile_location reports it Absent".into(),
            )),
            placements if placements.iter().all(lossless) => self.raw_uncompressed_samples(req),
            [placement] if tile.covers_whole_tile(placement) => {
                self.raw_single_subblock(placement, crop_working_set, &unsupported)
            }
            placements => Err(unsupported(format!(
                "is composed from {} subblocks or covered only in part, and its lossy subblocks have no single stored stream; tile_location reports each subblock and its placement",
                placements.len()
            ))),
        }
    }

    /// Returns the lossless-crop limit when [`Self::read_raw_tile`] would crop a JPEG
    /// subblock, or 0 to reserve only one encoded unit.
    pub(super) fn raw_tile_reservation_hint(&self, req: &TileRequest) -> Result<u64, WsiError> {
        let tile = self.tile_placements(req)?;
        let crops_jpeg = match tile.placements.as_slice() {
            [placement] if tile.covers_whole_tile(placement) => {
                let info = &placement.info;
                info.compression == CziCompressionMode::Jpg
                    && placement.source
                        != PixelRect::new(0, 0, info.stored_size.w, info.stored_size.h)
            }
            _ => false,
        };
        Ok(if crops_jpeg {
            self.limits.lossless_crop_bytes()
        } else {
            0
        })
    }

    /// `placement` must be compressed and cover the whole tile.
    fn raw_single_subblock(
        &self,
        placement: &SubblockPlacement,
        crop_working_set: u64,
        unsupported: &dyn Fn(String) -> WsiError,
    ) -> Result<RawCompressedTile, WsiError> {
        let info = &placement.info;
        let stored = (info.stored_size.w, info.stored_size.h);
        let whole = placement.source == PixelRect::new(0, 0, stored.0, stored.1);
        match info.compression {
            CziCompressionMode::Jpg if whole => self.raw_jpeg_subblock(info),
            CziCompressionMode::Jpg => self.within_encoded_unit(lossless_crop_raw_tile(
                self.read_source_subblock(info)?.data,
                placement.source,
                crop_working_set,
                self.limits.encoded_unit_bytes(),
            )?),
            CziCompressionMode::JpgXr => {
                let (codec, _) = subblock_codec(info)?;
                let raw = self.read_source_subblock(info)?;
                Ok(RawCompressedTile::builder(Compression::JpegXr)
                    .dimensions(stored.0, stored.1)
                    .bits_allocated(codec.bits_per_sample())
                    .samples_per_pixel(codec.samples_per_pixel())
                    .photometric_interpretation(codec.photometric_interpretation())
                    .tile_region_unless_whole(placement.source)
                    .data(raw.data)
                    .build()?)
            }
            other => Err(unsupported(format!(
                "lies in a {other} subblock, which has no raw stream"
            ))),
        }
    }

    /// Enforces the one-encoded-unit admission bound on crops and composed samples,
    /// which the subblock preflight does not cover.
    fn within_encoded_unit(&self, tile: RawCompressedTile) -> Result<RawCompressedTile, WsiError> {
        ensure_within(
            "encoded tile/frame unit",
            tile.data().len() as u64,
            self.limits.encoded_unit_bytes(),
        )?;
        Ok(tile)
    }

    fn raw_jpeg_subblock(
        &self,
        info: &DirectorySubBlockInfo,
    ) -> Result<RawCompressedTile, WsiError> {
        let raw = self.read_source_subblock(info)?;
        let tile = crate::decode::jpeg::standalone_raw_jpeg_tile(raw.data)?;
        if (tile.width(), tile.height()) != (info.stored_size.w, info.stored_size.h) {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "Zeiss raw JPEG dimensions {}x{} do not match stored subblock {}x{}",
                    tile.width(),
                    tile.height(),
                    info.stored_size.w,
                    info.stored_size.h
                ),
            });
        }
        Ok(tile)
    }

    fn raw_uncompressed_samples(&self, req: &TileRequest) -> Result<RawCompressedTile, WsiError> {
        let tile = self.read_tile(
            req.scene.get(),
            req.series.get(),
            req.level.get(),
            req.col,
            req.row,
        )?;
        self.within_encoded_unit(RawCompressedTile::from_rgb8_samples(
            tile,
            "Zeiss uncompressed tiles must compose to interleaved 8-bit RGB",
        )?)
    }

    fn tile_placements(&self, req: &TileRequest) -> Result<TilePlacements, WsiError> {
        let (_, level) = self
            .dataset
            .level_at_plane(req.scene, req.series, req.level, req.plane)?;
        let Some(tile) = level.regular_tile(req)? else {
            return Err(WsiError::UnsupportedFormat(
                "Zeiss levels must use regular tiles".into(),
            ));
        };
        let ratio = level_ratio(level);
        let candidates = self.tile_candidates(req.level.get(), req.col, req.row);
        let czi = self.czi.lock().unwrap_or_else(|error| error.into_inner());
        let mut placements = Vec::with_capacity(candidates.len());
        for &index in candidates {
            let info = checked_subblock(&czi, index)?;
            if let Some((source, target)) =
                placement_in_tile(info, self.subblock_origin, ratio, &tile)
            {
                placements.push(SubblockPlacement {
                    info: info.clone(),
                    source,
                    target,
                });
            }
        }
        drop(czi);
        placements.sort_by_key(|placement| placement.info.paint_order());
        let mut tile = TilePlacements {
            width: tile.width,
            height: tile.height,
            placements,
        };
        // Blits are opaque, so a unit covering the whole tile hides every
        // unit drawn before it.
        if let Some(last_cover) = tile
            .placements
            .iter()
            .rposition(|placement| tile.covers_whole_tile(placement))
        {
            tile.placements.drain(..last_cover);
        }
        Ok(tile)
    }

    fn encoded_unit(&self, placement: &SubblockPlacement) -> Result<EncodedUnit, WsiError> {
        let info = &placement.info;
        let (codec, framing) = subblock_codec(info)?;
        let data = self.subblock_data.get(info.index).ok_or_else(|| {
            WsiError::DisplayConversion(format!(
                "Zeiss subblock index {} has no preflighted data range",
                info.index
            ))
        })?;
        EncodedUnit::builder(
            Arc::clone(&self.location_path),
            codec,
            info.stored_size.w,
            info.stored_size.h,
        )
        .segment(*data)
        .framing(framing)
        .source_region(placement.source)
        .tile_region(placement.target)
        .build(self.source_identity.length())
    }
}

/// Returns the source rectangle in the stored image and the target rectangle in
/// `tile`, or `None` when they do not overlap. Placement uses the scaled directory
/// origin and the full stored size. Tile reads also select their subblocks with it.
pub(super) fn placement_in_tile(
    info: &DirectorySubBlockInfo,
    origin: (i32, i32),
    ratio: i64,
    tile: &RegularTile,
) -> Option<(PixelRect, PixelRect)> {
    let (left, top) = info.level_origin(origin, ratio);
    let left = left - i64::try_from(tile.x).ok()?;
    let top = top - i64::try_from(tile.y).ok()?;
    let x0 = left.max(0);
    let y0 = top.max(0);
    let x1 = (left + i64::from(info.stored_size.w)).min(i64::from(tile.width));
    let y1 = (top + i64::from(info.stored_size.h)).min(i64::from(tile.height));
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    // Every value lies inside a u32 stored image or tile.
    let rect =
        |x: i64, y: i64| PixelRect::new(x as u32, y as u32, (x1 - x0) as u32, (y1 - y0) as u32);
    Some((rect(x0 - left, y0 - top), rect(x0, y0)))
}

/// Uncompressed and Zstandard data hold interleaved B, G, R samples, little-endian
/// at 16 bits. JPEG and JPEG XR streams decode to RGB with standard decoders.
fn subblock_codec(info: &DirectorySubBlockInfo) -> Result<(EncodedCodec, StoredFraming), WsiError> {
    use EncodedTilePhotometricInterpretation::{Monochrome2, Rgb, YbrFull422};
    let (bits, samples, photometric) = match info.pixel_type {
        CziPixelType::Gray8 => (8, 1, Monochrome2),
        CziPixelType::Gray16 => (16, 1, Monochrome2),
        CziPixelType::Bgr24 => (8, 3, Rgb),
        CziPixelType::Bgr48 => (16, 3, Rgb),
        other => {
            return Err(WsiError::Unsupported {
                reason: format!("CZI {other} subblocks have no encoded-unit description"),
            })
        }
    };
    let bare = |compression| {
        let codec = EncodedCodec::new(compression, bits, samples, photometric);
        let codec = if samples == 3 {
            codec.with_channel_order(ChannelOrder::Bgr)
        } else {
            codec
        };
        let codec = if bits > 8 {
            codec.with_byte_order(ByteOrder::LittleEndian)
        } else {
            codec
        };
        (codec, StoredFraming::BarePayload)
    };
    Ok(match info.compression {
        CziCompressionMode::UnCompressed => bare(Compression::None),
        CziCompressionMode::Zstd0 => bare(Compression::Zstd),
        CziCompressionMode::Jpg => {
            // JFIF color JPEGs carry YCbCr, which standard decoders convert to RGB.
            let photometric = if samples == 3 {
                YbrFull422
            } else {
                Monochrome2
            };
            (
                EncodedCodec::new(Compression::Jpeg, bits, samples, photometric),
                StoredFraming::Standalone,
            )
        }
        CziCompressionMode::JpgXr => (
            EncodedCodec::new(Compression::JpegXr, bits, samples, photometric),
            StoredFraming::Standalone,
        ),
        CziCompressionMode::Zstd1 => return Err(WsiError::Unsupported {
            reason:
                "CZI Zstd1 subblocks start with a packing header that EncodedCodec cannot describe"
                    .into(),
        }),
    })
}
