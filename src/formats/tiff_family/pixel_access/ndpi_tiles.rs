use super::ndpi_core::{ndpi_restart_segments_align_to_rows, saturating_u32, NdpiJpegSource};
use super::*;

#[derive(Debug)]
pub(super) enum NdpiRestartTile {
    Decoded(CpuTile),
    /// The MCU-starts table cannot locate the tile's restart segment; only a
    /// full strip decode can serve it.
    NeedsFullDecode,
}

fn ndpi_raw_level_dimensions(level_w: u64, level_h: u64) -> Result<(u32, u32), WsiError> {
    let width = u32::try_from(level_w).map_err(|_| WsiError::Unsupported {
        reason: "NDPI raw JPEG passthrough requires level width to fit in u32".into(),
    })?;
    let height = u32::try_from(level_h).map_err(|_| WsiError::Unsupported {
        reason: "NDPI raw JPEG passthrough requires level height to fit in u32".into(),
    })?;
    Ok((width, height))
}

impl TiffPixelReader {
    pub(super) fn get_or_decode_ndpi_full_image(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
        strip_offset: u64,
        strip_byte_count: u64,
    ) -> Result<Arc<CpuTile>, WsiError> {
        self.full_decode_cache
            .get_or_try_insert_with(FullDecodeKey::Level(ifd_id), || {
                self.decode_ndpi_full_image(req, ifd_id, strip_offset, strip_byte_count)
                    .map_err(|err| err.to_string())
            })
            .map_err(|reason| WsiError::tile_read(req, reason))
    }

    pub(super) fn read_ndpi_restart_tile(
        &self,
        req: &TileRequest,
        source: NdpiJpegSource<'_>,
    ) -> Result<NdpiRestartTile, WsiError> {
        let (col, row) = checked_grid_tile(
            req,
            u64::from(source.tiles_across),
            u64::from(source.tiles_down),
        )?;

        let (level_w, level_h, vtw, vth) = self.ndpi_whole_level_geometry(
            req.scene,
            req.series,
            req.level,
            req.col,
            req.row,
            "NdpiJpeg expects WholeLevel tile layout",
        )?;

        let strip_key = NdpiStripKey {
            ifd_id: source.ifd_id,
            col: col as u32,
            native_row: row as u32,
            scale_denom: 1,
        };
        let strip = match self.get_or_decode_ndpi_strip(
            req,
            source,
            strip_key,
            (vtw, vth),
            (saturating_u32(level_w), saturating_u32(level_h)),
        ) {
            Ok(strip) => strip,
            // Checked only after a failed decode, so cached strips skip the
            // table lookup. The decode runs the same lookup before reading the
            // strip, so an unlocatable segment is what failed it.
            Err(_) if self.ndpi_restart_segment_is_unlocatable(source, strip_key) => {
                return Ok(NdpiRestartTile::NeedsFullDecode);
            }
            Err(err) => return Err(err),
        };

        Ok(NdpiRestartTile::Decoded(strip.as_ref().clone()))
    }

    pub(super) fn read_ndpi_raw_compressed_display_tile(
        &self,
        req: &TileViewRequest,
        source: NdpiJpegSource<'_>,
    ) -> Result<RawCompressedTile, WsiError> {
        let restart_interval = source.restart_interval;
        let (level_w, level_h, virtual_tile_width, virtual_tile_height) = self
            .ndpi_whole_level_geometry(
                req.scene,
                req.series,
                req.level,
                req.col,
                req.row,
                "NDPI raw JPEG retile expects WholeLevel tile layout",
            )?;
        let tile_req = req.source_tile();
        let tile_error = |reason: &str| WsiError::tile_read(&tile_req, reason);
        if virtual_tile_width == 0 || virtual_tile_height == 0 {
            return Err(tile_error(
                "NDPI raw JPEG retile requires nonzero WholeLevel virtual tile dimensions",
            ));
        }
        if !ndpi_restart_segments_align_to_rows(level_w, virtual_tile_width, restart_interval) {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "NDPI raw JPEG retile requires restart segments to align to image rows (level width {level_w}, virtual tile width {virtual_tile_width}, restart interval {restart_interval})"
                ),
            });
        }

        if req.col.checked_mul(i64::from(req.tile_width)).is_none() {
            return Err(tile_error("NDPI raw JPEG retile tile x offset overflow"));
        }
        if req.row.checked_mul(i64::from(req.tile_height)).is_none() {
            return Err(tile_error("NDPI raw JPEG retile tile y offset overflow"));
        }
        let region = clipped_display_region(req, (level_w, level_h))
            .filter(|region| region.origin_px.0 >= 0 && region.origin_px.1 >= 0)
            .ok_or_else(|| tile_error("NDPI raw JPEG retile origin out of bounds"))?;
        let (content_width, content_height) = region.size_px;
        if content_width == 0 || content_height == 0 {
            return Err(tile_error("NDPI raw JPEG retile requested empty frame"));
        }
        // The clipped tile lies inside the level, so its origin and end fit in `u32` too.
        ndpi_raw_level_dimensions(level_w, level_h)?;
        let (x, y) = region.origin_px;
        let (tile_origin_x, tile_origin_y) = (x as u32, y as u32);

        let mut segments = Vec::new();
        let tile_end_x = tile_origin_x + content_width;
        let tile_end_y = tile_origin_y + content_height;
        let native_col_start = tile_origin_x / virtual_tile_width;
        let native_col_end = tile_end_x.saturating_sub(1) / virtual_tile_width;
        let native_row_start = tile_origin_y / virtual_tile_height;
        let native_row_end = tile_end_y.saturating_sub(1) / virtual_tile_height;

        for native_row in native_row_start..=native_row_end {
            for native_col in native_col_start..=native_col_end {
                let strip_origin_x = native_col * virtual_tile_width;
                let crop_start_x = tile_origin_x.saturating_sub(strip_origin_x);
                let crop_end_x = tile_end_x.min(strip_origin_x.saturating_add(virtual_tile_width));
                let crop_width = crop_end_x.saturating_sub(strip_origin_x + crop_start_x);
                let strip_req = TileRequest {
                    col: i64::from(native_col),
                    row: i64::from(native_row),
                    ..tile_req
                };
                let raw = self.read_ndpi_raw_jpeg_tile(&strip_req, source)?;
                segments.push(NdpiDctRetileSegment {
                    native_row,
                    image: extract_ndpi_retile_window(
                        raw.data(),
                        (tile_origin_x, tile_origin_y),
                        crop_start_x,
                        crop_width,
                    )?,
                });
            }
        }

        let image = build_ndpi_retiled_dct_image(
            req,
            content_width,
            content_height,
            native_col_start,
            native_col_end,
            native_row_start,
            native_row_end,
            &segments,
        )?;
        let data = encode_baseline_dct_image(&image)
            .map_err(|err| WsiError::Jpeg(format!("NDPI raw JPEG retile encode failed: {err}")))?;
        let mut info = parse_baseline_jpeg_frame_info(&data)?;
        if image.color_space == j2k_jpeg::ColorSpace::Rgb {
            info.photometric_interpretation = EncodedTilePhotometricInterpretation::Rgb;
        }
        Ok(RawCompressedTile::builder(Compression::Jpeg)
            .dimensions(info.width, info.height)
            .bits_allocated(info.bits_allocated)
            .samples_per_pixel(info.samples_per_pixel)
            .photometric_interpretation(info.photometric_interpretation)
            .data(data)
            .build()?)
    }

    pub(super) fn read_ndpi_raw_jpeg_tile(
        &self,
        req: &TileRequest,
        source: NdpiJpegSource<'_>,
    ) -> Result<RawCompressedTile, WsiError> {
        let restart_interval = source.restart_interval;
        let (col, row) = checked_grid_tile(
            req,
            u64::from(source.tiles_across),
            u64::from(source.tiles_down),
        )?;
        // Both are below the grid's `u32` size.
        let (col, row) = (col as u32, row as u32);

        let (level_w, level_h, virtual_tile_width, virtual_tile_height) = self
            .ndpi_whole_level_geometry(
                req.scene,
                req.series,
                req.level,
                req.col,
                req.row,
                "NDPI raw JPEG passthrough expects WholeLevel tile layout",
            )?;
        if virtual_tile_width == 0 || virtual_tile_height == 0 {
            return Err(WsiError::tile_read(
                req,
                "NDPI raw JPEG passthrough requires nonzero WholeLevel virtual tile dimensions",
            ));
        }
        if !ndpi_restart_segments_align_to_rows(level_w, virtual_tile_width, restart_interval) {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "NDPI raw JPEG passthrough requires restart segments to align to image rows (level width {level_w}, virtual tile width {virtual_tile_width}, restart interval {restart_interval})"
                ),
            });
        }

        let level = ndpi_raw_level_dimensions(level_w, level_h)?;
        let payload = self.ndpi_jpeg_tile_payload(
            req,
            source,
            NdpiStripKey {
                ifd_id: source.ifd_id,
                col,
                native_row: row,
                scale_denom: 1,
            },
            (virtual_tile_width, virtual_tile_height),
            level,
        )?;
        let mut data = payload.jpeg;
        patch_jpeg_sof0_dimensions(&mut data, virtual_tile_width, virtual_tile_height)?;
        let info = parse_baseline_jpeg_frame_info(&data)?;
        if info.width != virtual_tile_width || info.height != virtual_tile_height {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "NDPI raw JPEG passthrough SOF dimensions {}x{} do not match virtual tile {}x{}",
                    info.width, info.height, virtual_tile_width, virtual_tile_height
                ),
            });
        }

        // Color follows the whole header (Adobe APP14, then SOF component
        // ids and sampling), as the NDPI decoder reads it.
        let photometric = self.tiff_jpeg_raw_photometric(source.ifd_id, &data, &info)?;
        let builder = RawCompressedTile::builder(Compression::Jpeg)
            .dimensions(info.width, info.height)
            .bits_allocated(info.bits_allocated)
            .samples_per_pixel(info.samples_per_pixel)
            .photometric_interpretation(photometric)
            .data(data);
        // Right and bottom tiles keep the full virtual tile, padding
        // included; tile_region marks the part inside the level.
        let clipped = |extent: u64, index: u32, size: u32| {
            extent
                .checked_sub(u64::from(index) * u64::from(size))
                .filter(|&left| left > 0)
                .map(|left| left.min(u64::from(size)) as u32)
        };
        let (Some(width), Some(height)) = (
            clipped(level_w, col, virtual_tile_width),
            clipped(level_h, row, virtual_tile_height),
        ) else {
            return Err(WsiError::tile_read(
                req,
                format!(
                    "NDPI raw JPEG tile ({col},{row}) lies outside the {level_w}x{level_h} level"
                ),
            ));
        };
        Ok(builder
            .tile_region_unless_whole(PixelRect::new(0, 0, width, height))
            .build()?)
    }
}
