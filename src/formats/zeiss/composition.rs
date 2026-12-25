//! Bounded composition of CZI tiles from their source subblocks.
use super::raster::{blit_raw_uncompressed_rgb_subblock, blit_rgb_sample, rgb_u8_tile, RgbSample};
use super::*;
use crate::core::execution_telemetry::{record, Event};

impl ZeissSlide {
    pub(super) fn compose_subblocks_with_sources(
        &self,
        subblocks: &[DirectorySubBlockInfo],
        size: (u32, u32),
        origin: (i32, i32),
        ratio: i64,
        sources: Option<&super::batch::PreparedSubblocks>,
    ) -> Result<CpuTile, WsiError> {
        if subblocks.is_empty() {
            return Err(WsiError::DisplayConversion(
                "CZI composition has no source subblocks".into(),
            ));
        }
        let len = checked_product_to_usize(
            &[u64::from(size.0), u64::from(size.1), 3],
            self.limits
                .decoded_output_bytes()
                .min(MAX_DECODED_IMAGE_BYTES),
            "Zeiss composed level",
        )
        .map_err(WsiError::DisplayConversion)?;
        let mut rgb = vec![0; len];
        // Holding the file seek lock only for I/O lets decoding run independently.
        let mut ordered: Vec<_> = subblocks.iter().collect();
        ordered.sort_by_key(|info| info.paint_order());
        for info in ordered {
            let (left, top) = info.level_origin(self.subblock_origin, ratio);
            let offset = |level: i64, tile: i32| {
                i32::try_from(level - i64::from(tile))
                    .map_err(|_| WsiError::DisplayConversion("CZI subblock offset overflow".into()))
            };
            let x = offset(left, origin.0)?;
            let y = offset(top, origin.1)?;
            if let Some(super::batch::PreparedSubblock::Raw(raw)) =
                sources.and_then(|sources| sources.get(&info.file_position))
            {
                blit_raw_uncompressed_rgb_subblock(&mut rgb, size.0, size.1, raw, x, y)?;
                record(Event::ZeissDirectUncompressedBlits, 1);
            } else if info.compression == CziCompressionMode::UnCompressed {
                let raw = self.read_source_subblock(info)?;
                blit_raw_uncompressed_rgb_subblock(&mut rgb, size.0, size.1, &raw, x, y)?;
                record(Event::ZeissDirectUncompressedBlits, 1);
            } else {
                let tile = match sources.and_then(|sources| sources.get(&info.file_position)) {
                    Some(super::batch::PreparedSubblock::Decoded(tile)) => tile.clone(),
                    _ => self.decoded_subblock(info)?,
                };
                let data = tile.data.as_u8().ok_or_else(|| {
                    WsiError::DisplayConversion("CZI RGB composition requires 8-bit samples".into())
                })?;
                blit_rgb_sample(
                    &mut rgb,
                    size,
                    RgbSample {
                        width: tile.width,
                        height: tile.height,
                        data,
                    },
                    (x, y),
                )?;
            }
        }
        rgb_u8_tile(size.0, size.1, rgb)
    }
}
