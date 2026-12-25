use super::*;
use crate::core::registry::ManagedSlideReader;

impl ManagedSlideReader for TiffPixelReader {
    fn tile_encoded_upper_bound(&self, req: &TileRequest) -> Result<u64, WsiError> {
        let TileSource::TiledIfd {
            ifd_id,
            compression,
            jpeg_tables,
        } = self.tile_source_for(req)?
        else {
            // Other sources read at most one encoded unit at a time. Raw lossless crops
            // of them reserve more through `raw_tile_encoded_upper_bound`.
            return Ok(self.container.limits().encoded_unit_bytes());
        };
        let span = self.tiled_ifd_tile_span(req, *ifd_id)?;
        let bytes = span.byte_count;
        Ok(match compression {
            // JPEG preparation can retain the original payload while
            // reconstructing a standalone frame with shared TIFF tables.
            Compression::Jpeg => bytes
                .saturating_mul(2)
                .saturating_add(jpeg_tables.as_ref().map_or(0, |tables| tables.len() as u64)),
            Compression::Jp2kRgb | Compression::Jp2kYcbcr => bytes,
            _ => self.tiled_ifd_raw_payload_bound(req, *ifd_id, *compression, span)?,
        })
    }

    /// Raw reads of Ventana subtiles, JPEG strips and NDPI level JPEGs reserve the
    /// lossless-crop working set, or the preparation bytes when returned whole.
    fn raw_tile_encoded_upper_bound(&self, req: &TileRequest) -> Result<u64, WsiError> {
        match self.raw_jpeg_unit_reservation(req)? {
            Some(reservation) => Ok(reservation),
            None => self.tile_encoded_upper_bound(req),
        }
    }

    fn tile_batch_encoded_upper_bound(&self, reqs: &[TileRequest]) -> Result<u64, WsiError> {
        let mut bytes = 0_u64;
        for req in reqs {
            if !matches!(self.tile_source_for(req)?, TileSource::TiledIfd { .. }) {
                // Other sources are read one encoded unit at a time, so the batch is not summed.
                return Ok(self.container.limits().encoded_unit_bytes());
            }
            bytes = bytes.saturating_add(self.tile_encoded_upper_bound(req)?);
        }
        Ok(bytes)
    }

    fn display_tile_encoded_upper_bound(&self, _: &TileViewRequest) -> Result<u64, WsiError> {
        Ok(self.container.limits().encoded_unit_bytes())
    }
    fn associated_encoded_upper_bound(&self, _: &str) -> Result<u64, WsiError> {
        Ok(self.container.limits().encoded_unit_bytes())
    }
    fn region_fastpath_encoded_upper_bound(&self, _: &RegionRequest) -> Result<u64, WsiError> {
        Ok(self.container.limits().encoded_unit_bytes())
    }
}
