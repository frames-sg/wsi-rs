use super::locations::plane_bits;
use super::model::{ZviCompression, ZviPlane, ZviSlide};
use super::*;
use crate::core::limits::{checked_product_to_usize, MAX_DECODED_IMAGE_BYTES};

impl ZviSlide {
    /// `window` must lie inside `plane`, as `tile_source` ensures.
    pub(super) fn read_plane_window(
        &self,
        plane: &ZviPlane,
        window: PixelRect,
    ) -> Result<CpuTile, WsiError> {
        if plane.compression == ZviCompression::Jpeg {
            return self.read_jpeg_plane_window(plane, window);
        }
        let bits = plane_bits(plane)?;
        let samples = self.plane_window_bytes(plane, window)?;
        let data = if bits == 8 {
            CpuTileData::u8(samples)
        } else {
            CpuTileData::u16(
                samples
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|sample| u16::from_le_bytes(*sample))
                    .collect(),
            )
        };
        CpuTile::new(
            window.width,
            window.height,
            1,
            ColorSpace::Grayscale,
            CpuTileLayout::Interleaved,
            data,
        )
    }

    fn read_raw_rows(
        &self,
        plane: &ZviPlane,
        window: PixelRect,
        destination: &mut [u8],
    ) -> Result<(), WsiError> {
        let mut compound = self.compound.lock().unwrap_or_else(|e| e.into_inner());
        let mut stream = compound.open_stream(&plane.stream_path)?;
        let sample_bytes = u64::from(plane.bytes_per_sample);
        let row_bytes = zvi_image_len(window.width, 1, sample_bytes)?;
        for row in 0..window.height {
            let src_offset = plane
                .payload_offset
                .checked_add(
                    (u64::from(window.y + row) * u64::from(plane.width) + u64::from(window.x))
                        * sample_bytes,
                )
                .ok_or_else(|| WsiError::DisplayConversion("ZVI raw row offset overflow".into()))?;
            let dst = row as usize * row_bytes;
            stream.seek(SeekFrom::Start(src_offset))?;
            stream.read_exact(&mut destination[dst..dst + row_bytes])?;
        }
        Ok(())
    }

    fn inflate_plane(&self, plane: &ZviPlane) -> Result<Vec<u8>, WsiError> {
        let compressed = self.read_plane_payload(plane)?;
        let expected_len =
            zvi_image_len(plane.width, plane.height, u64::from(plane.bytes_per_sample))?;
        let decompressed = crate::core::compression::decode_zlib_bounded(&compressed, expected_len)
            .map_err(|error| WsiError::Codec {
                codec: "zvi-zlib",
                source: Box::new(error),
            })?;
        if decompressed.len() != expected_len {
            return Err(WsiError::invalid_slide(
                Path::new(&plane.stream_path),
                format!(
                    "ZVI inflated plane has {} bytes, expected {expected_len}",
                    decompressed.len()
                ),
            ));
        }
        Ok(decompressed)
    }

    /// Returns packed little-endian rows. JPEG planes are unsupported. `window` must
    /// lie inside `plane`, as `tile_source` ensures.
    pub(super) fn plane_window_bytes(
        &self,
        plane: &ZviPlane,
        window: PixelRect,
    ) -> Result<Vec<u8>, WsiError> {
        let sample_bytes = u64::from(plane.bytes_per_sample);
        let mut samples = vec![0u8; zvi_image_len(window.width, window.height, sample_bytes)?];
        match plane.compression {
            ZviCompression::Raw => self.read_raw_rows(plane, window, &mut samples)?,
            ZviCompression::Zlib => {
                let inflated = self.inflate_plane(plane)?;
                let row_bytes = zvi_image_len(window.width, 1, sample_bytes)?;
                let stride = zvi_image_len(plane.width, 1, sample_bytes)?;
                let left = zvi_image_len(window.x, 1, sample_bytes)?;
                for (row, destination) in samples.chunks_exact_mut(row_bytes).enumerate() {
                    let start = (window.y as usize + row) * stride + left;
                    let source = inflated.get(start..start + row_bytes).ok_or_else(|| {
                        WsiError::DisplayConversion("ZVI plane window out of bounds".into())
                    })?;
                    destination.copy_from_slice(source);
                }
            }
            ZviCompression::Jpeg => {
                return Err(WsiError::Unsupported {
                    reason: "ZVI JPEG planes store no uncompressed samples".into(),
                })
            }
        }
        Ok(samples)
    }

    fn read_jpeg_plane_window(
        &self,
        plane: &ZviPlane,
        window: PixelRect,
    ) -> Result<CpuTile, WsiError> {
        let jpeg = self.read_plane_payload(plane)?;
        let region = j2k_jpeg::Rect {
            x: window.x,
            y: window.y,
            w: window.width,
            h: window.height,
        };
        decode_jpeg_rgb_region(&jpeg, plane.width, plane.height, region)
    }

    pub(super) fn read_plane_payload(&self, plane: &ZviPlane) -> Result<Vec<u8>, WsiError> {
        self.read_payload_prefix(plane, plane.payload_length)
    }

    /// Returns at most `limit` bytes from the start of the payload.
    pub(super) fn read_payload_prefix(
        &self,
        plane: &ZviPlane,
        limit: u64,
    ) -> Result<Vec<u8>, WsiError> {
        let mut compound = self.compound.lock().unwrap_or_else(|e| e.into_inner());
        let mut stream = compound.open_stream(&plane.stream_path)?;
        stream.seek(SeekFrom::Start(plane.payload_offset))?;
        let mut payload = vec![
            0;
            usize::try_from(plane.payload_length.min(limit)).map_err(|_| {
                WsiError::DisplayConversion("ZVI payload length exceeds address space".into())
            })?
        ];
        stream.read_exact(&mut payload)?;
        Ok(payload)
    }
}

fn zvi_image_len(width: u32, height: u32, bytes_per_pixel: u64) -> Result<usize, WsiError> {
    checked_product_to_usize(
        &[u64::from(width), u64::from(height), bytes_per_pixel],
        MAX_DECODED_IMAGE_BYTES,
        "ZVI image",
    )
    .map_err(WsiError::DisplayConversion)
}

#[cfg(test)]
#[path = "tests/tiles.rs"]
mod tests;
