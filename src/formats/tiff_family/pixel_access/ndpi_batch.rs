use super::ndpi_core::ndpi_display_rect;
use super::*;

const NDPI_DISPLAY_WIDE_STRIP_WIDTH: u32 = 1024;
const NDPI_DISPLAY_WIDE_STRIP_BATCH: usize = 4;
const NDPI_DISPLAY_NARROW_STRIP_BATCH: usize = 8;

/// Leaves [`SlideReader::read_tiles_cpu`] at its in-order default so NDPI region
/// batches decode on the composing thread instead of through `TiffPixelReader`'s
/// batched decode. This keeps concurrent reads off the shared pool.
pub(super) struct NdpiRegionReader<'a>(pub(super) &'a TiffPixelReader);

impl SlideReader for NdpiRegionReader<'_> {
    fn dataset(&self) -> &Dataset {
        self.0.dataset()
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        self.0.read_tile_cpu(req)
    }
}

impl TiffPixelReader {
    pub(super) fn read_ndpi_region(
        &self,
        ctx: &mut crate::core::registry::SlideReadContext<'_>,
        req: &RegionRequest,
        virtual_tile: (u32, u32),
    ) -> Option<Result<CpuTile, WsiError>> {
        // Slide admits max(output RGBA bytes, one source tile) as staging.
        // Split that existing space among RGB strips; a wide strip runs alone.
        let tile_pixels = u64::from(virtual_tile.0) * u64::from(virtual_tile.1);
        if tile_pixels == 0 {
            return None;
        }
        let output_pixels = u64::from(req.size_px.0) * u64::from(req.size_px.1);
        let max_batch = if virtual_tile.0 > NDPI_DISPLAY_WIDE_STRIP_WIDTH {
            NDPI_DISPLAY_WIDE_STRIP_BATCH
        } else {
            NDPI_DISPLAY_NARROW_STRIP_BATCH
        };
        let batch_size = (output_pixels / tile_pixels).clamp(1, max_batch as u64) as usize;
        Some(
            crate::core::registry::composite_region_from_source_in_batches(
                &NdpiRegionReader(self),
                ctx.tile_cache(),
                req,
                ctx.max_region_pixels(),
                batch_size,
            ),
        )
    }

    fn crop_ndpi_full_image_tile(
        full_image: &CpuTile,
        req: &TileRequest,
        src_x: u32,
        src_y: u32,
        tile_w: u32,
        tile_h: u32,
    ) -> Result<CpuTile, WsiError> {
        checked_product_to_usize(
            &[u64::from(tile_w), u64::from(tile_h), 3],
            MAX_DECODED_IMAGE_BYTES,
            "NDPI decoded tile",
        )
        .map_err(|reason| WsiError::tile_read(req, reason))?;
        crop_rgb_interleaved_u8_buffer(full_image, src_x, src_y, tile_w, tile_h)
            .map_err(|err| err.or_tile_read(req))
    }

    /// The decoded level is cached for later tiles. A level over the cache limit is
    /// decoded again for every request.
    pub(super) fn read_ndpi_full_decode_tile(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
        strip_offset: u64,
        strip_byte_count: u64,
    ) -> Result<CpuTile, WsiError> {
        let RegularTile {
            x,
            y,
            width,
            height,
        } = self.ndpi_virtual_tile(req, "NdpiFullDecode expects WholeLevel tile layout")?;
        let src_x =
            u32::try_from(x).map_err(|_| WsiError::tile_read(req, "NDPI tile x exceeds u32"))?;
        let src_y =
            u32::try_from(y).map_err(|_| WsiError::tile_read(req, "NDPI tile y exceeds u32"))?;

        let full_image =
            self.get_or_decode_ndpi_full_image(req, ifd_id, strip_offset, strip_byte_count)?;
        Self::crop_ndpi_full_image_tile(full_image.as_ref(), req, src_x, src_y, width, height)
    }

    pub(super) fn read_ndpi_full_display_tile(
        &self,
        req: &TileViewRequest,
        ifd_id: IfdId,
        strip_offset: u64,
        strip_byte_count: u64,
    ) -> Result<CpuTile, WsiError> {
        let tile_req = req.source_tile();
        let (_, _, level) = self
            .layout
            .dataset
            .level(req.scene, req.series, req.level)?;
        let rect = ndpi_display_rect(req, level.dimensions)?;
        let full_image =
            self.get_or_decode_ndpi_full_image(&tile_req, ifd_id, strip_offset, strip_byte_count)?;
        Self::crop_ndpi_full_image_tile(
            full_image.as_ref(),
            &tile_req,
            rect.x,
            rect.y,
            rect.width,
            rect.height,
        )
    }
}
