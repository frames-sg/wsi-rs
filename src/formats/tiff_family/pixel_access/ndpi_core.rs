use super::*;
use crate::core::execution_telemetry::{record, Event};

/// Borrows the TIFF arrays because a tile needs at most two adjacent offsets.
#[derive(Debug)]
pub(super) struct NdpiMcuStarts<'a> {
    pub(super) low: &'a [u64],
    high: Option<&'a [u64]>,
    base: u64,
}

impl NdpiMcuStarts<'_> {
    fn offset(&self, idx: usize) -> u64 {
        let low = self.low[idx];
        let start = match self.high {
            Some(high) => low | (high[idx] << 32),
            None => low,
        };
        // A nonzero base is selected only if every start is at least that large.
        start - self.base
    }

    pub(super) fn get(&self, idx: usize) -> Option<u64> {
        (idx < self.low.len()).then(|| self.offset(idx))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        (0..self.low.len()).map(|idx| self.offset(idx))
    }
}

/// The fields of a [`TileSource::NdpiJpeg`] level.
#[derive(Clone, Copy)]
pub(super) struct NdpiJpegSource<'a> {
    pub(super) ifd_id: IfdId,
    pub(super) jpeg_header: &'a [u8],
    pub(super) tiles_across: u32,
    pub(super) tiles_down: u32,
    pub(super) restart_interval: u16,
    pub(super) strip_offset: u64,
    pub(super) strip_byte_count: u64,
}

impl TiffPixelReader {
    pub(super) fn get_cached_ndpi_strip(&self, strip_key: NdpiStripKey) -> Option<Arc<CpuTile>> {
        self.ndpi_strip_cache.get(&strip_key)
    }

    /// Locates a tile in its level's virtual grid without reading the file.
    pub(super) fn ndpi_virtual_tile(
        &self,
        req: &TileRequest,
        invalid_layout_reason: &'static str,
    ) -> Result<RegularTile, WsiError> {
        let (level_w, level_h, vtw, vth) = self.ndpi_whole_level_geometry(
            req.scene,
            req.series,
            req.level,
            req.col,
            req.row,
            invalid_layout_reason,
        )?;
        if vtw == 0 || vth == 0 {
            return Err(WsiError::tile_read(req, "tile has zero dimensions"));
        }
        let (col, row) = checked_grid_tile(
            req,
            level_w.div_ceil(u64::from(vtw)),
            level_h.div_ceil(u64::from(vth)),
        )?;
        let (x, y) = (col * u64::from(vtw), row * u64::from(vth));
        Ok(RegularTile {
            x,
            y,
            width: (level_w - x).min(u64::from(vtw)) as u32,
            height: (level_h - y).min(u64::from(vth)) as u32,
        })
    }

    /// The outer error means the MCU-starts table failed to load, the inner one that it
    /// cannot locate the segment.
    pub(super) fn ndpi_restart_segment(
        &self,
        ifd_id: IfdId,
        tiles_across: u32,
        strip_offset: u64,
        strip_byte_count: u64,
        strip_key: NdpiStripKey,
    ) -> Result<Result<(u64, u64), NdpiMcuSegmentError>, WsiError> {
        let mcu_starts = self.ndpi_mcu_starts(ifd_id, strip_offset, strip_byte_count)?;
        let idx =
            (strip_key.native_row as u64 * tiles_across as u64 + strip_key.col as u64) as usize;
        Ok(ndpi_mcu_segment(&mcu_starts, idx, strip_byte_count))
    }

    /// False when the MCU-starts table itself fails to load, so that error surfaces.
    pub(super) fn ndpi_restart_segment_is_unlocatable(
        &self,
        source: NdpiJpegSource<'_>,
        strip_key: NdpiStripKey,
    ) -> bool {
        matches!(
            self.ndpi_restart_segment(
                source.ifd_id,
                source.tiles_across,
                source.strip_offset,
                source.strip_byte_count,
                strip_key,
            ),
            Ok(Err(_))
        )
    }

    fn ndpi_mcu_starts_are_file_absolute(
        starts: impl Iterator<Item = u64>,
        strip_offset: u64,
        strip_byte_count: u64,
    ) -> bool {
        if strip_offset == 0 {
            return false;
        }

        let mut any_outside_relative_strip = false;
        let mut any_normalized_inside_strip = false;
        for start in starts {
            if start < strip_offset {
                return false;
            }
            if start >= strip_byte_count {
                any_outside_relative_strip = true;
            }
            if start.saturating_sub(strip_offset) < strip_byte_count {
                any_normalized_inside_strip = true;
            }
        }

        any_outside_relative_strip && any_normalized_inside_strip
    }

    pub(super) fn ndpi_mcu_starts(
        &self,
        ifd_id: IfdId,
        strip_offset: u64,
        strip_byte_count: u64,
    ) -> Result<NdpiMcuStarts<'_>, WsiError> {
        let read_tag = |tag| {
            self.container
                .get_u64_array(ifd_id, tag)
                .map_err(|e| e.into_wsi_error(self.container.path()))
        };
        let low = read_tag(tags::NDPI_MCU_STARTS)?;
        let high = if self
            .container
            .ifd_by_id(ifd_id)
            .map_err(|e| e.into_wsi_error(self.container.path()))?
            .tags
            .contains_key(&tags::NDPI_MCU_STARTS_HIGH)
        {
            Some(read_tag(tags::NDPI_MCU_STARTS_HIGH)?)
        } else {
            None
        };
        let cache_key = (ifd_id, strip_offset, strip_byte_count);
        if let Some(base) = self
            .ndpi_mcu_starts_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
        {
            return Ok(NdpiMcuStarts { low, high, base });
        }

        // Validate the entire immutable pair before caching its addressing mode,
        // even if the first offset already proves it is strip-relative.
        if let Some(high) = high {
            if high.len() != low.len() {
                return Err(WsiError::UnsupportedFormat(format!(
                    "NDPI high MCU-start count {} does not match low MCU-start count {}",
                    high.len(),
                    low.len()
                )));
            }
            if low
                .iter()
                .chain(high)
                .any(|&word| word > u64::from(u32::MAX))
            {
                return Err(WsiError::UnsupportedFormat(
                    "NDPI MCU-start words must fit in 32 bits".into(),
                ));
            }
        }
        let mut starts = NdpiMcuStarts { low, high, base: 0 };
        if Self::ndpi_mcu_starts_are_file_absolute(starts.iter(), strip_offset, strip_byte_count) {
            starts.base = strip_offset;
        }
        self.ndpi_mcu_starts_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(cache_key, starts.base);
        Ok(starts)
    }

    pub(super) fn decode_ndpi_full_image(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
        strip_offset: u64,
        strip_byte_count: u64,
    ) -> Result<Arc<CpuTile>, WsiError> {
        let (_, _, level) = self
            .layout
            .dataset
            .level(req.scene, req.series, req.level)?;
        let (level_w, level_h) = level.dimensions;
        let decoded = self.decode_ndpi_full_jpeg(
            ifd_id,
            strip_offset,
            strip_byte_count,
            J2kDownscale::None,
            Some((saturating_u32(level_w), saturating_u32(level_h))),
        )?;

        Ok(Arc::new(decoded))
    }

    /// `crop_to` crops a larger output to `(width, height)` from the origin.
    pub(super) fn decode_ndpi_full_jpeg(
        &self,
        ifd_id: IfdId,
        strip_offset: u64,
        strip_byte_count: u64,
        scale: J2kDownscale,
        crop_to: Option<(u32, u32)>,
    ) -> Result<CpuTile, WsiError> {
        let data = self
            .container
            .pread(strip_offset, strip_byte_count)
            .map_err(|e| e.into_wsi_error(self.container.path()))?;
        let options = j2k_decode_options(
            self.tiff_jpeg_decode_options_for_data(ifd_id, false, &data, None)
                .color_transform,
        );
        let view = J2kJpegView::parse_with_options(&data, options)
            .map_err(|err| WsiError::Jpeg(err.to_string()))?;
        let (source_w, source_h) = view.info().dimensions;
        let scale_denom = scale.denominator();
        let (pixels, _) = crate::decode::jpeg::decode_jpeg_view(
            view,
            J2kJpegDecodeRequest::scaled(J2kPixelFormat::Rgb8, scale),
        )?;
        let decoded = cpu_tile_from_rgb_pixels(
            source_w.div_ceil(scale_denom),
            source_h.div_ceil(scale_denom),
            pixels,
        )?;
        match crop_to {
            Some((w, h)) if decoded.width > w || decoded.height > h => {
                crop_rgb_interleaved_u8_buffer(&decoded, 0, 0, w, h)
            }
            _ => Ok(decoded),
        }
    }

    pub(super) fn read_ndpi_display_tile(
        &self,
        req: &TileViewRequest,
        source: NdpiJpegSource<'_>,
    ) -> Result<CpuTile, WsiError> {
        let (level_w, level_h, vtw, vth) = self.ndpi_whole_level_geometry(
            req.scene,
            req.series,
            req.level,
            req.col,
            req.row,
            "NdpiJpeg display tile expects WholeLevel layout",
        )?;

        let PixelRect {
            x: tile_origin_x,
            y: tile_origin_y,
            width: content_width,
            height: content_height,
        } = ndpi_display_rect(req, (level_w, level_h))?;
        let (level_w, level_h) = (saturating_u32(level_w), saturating_u32(level_h));
        let tile_end_x = tile_origin_x + content_width;
        let tile_end_y = tile_origin_y + content_height;
        let native_col_start = tile_origin_x / vtw;
        let native_col_end = tile_end_x.saturating_sub(1) / vtw;
        let native_row_start = tile_origin_y / vth;
        let native_row_end = tile_end_y.saturating_sub(1) / vth;

        struct NeededNdpiStrip {
            strip_key: NdpiStripKey,
            strip_req: TileRequest,
            copy_start_x: u32,
            copy_start_y: u32,
            copy_width: u32,
            copy_height: u32,
            dest_x: u32,
            dest_y: u32,
            strip: Option<Arc<CpuTile>>,
        }

        let mut needed_strips = Vec::new();
        for native_row in native_row_start..=native_row_end {
            let strip_origin_y = native_row * vth;

            for native_col in native_col_start..=native_col_end {
                let strip_origin_x = native_col * vtw;
                let strip_width = vtw.min(level_w.saturating_sub(strip_origin_x));
                let strip_height = vth.min(level_h.saturating_sub(strip_origin_y));
                let copy_start_x = tile_origin_x.saturating_sub(strip_origin_x);
                let copy_start_y = tile_origin_y.saturating_sub(strip_origin_y);
                let copy_end_x = tile_end_x.min(strip_origin_x + strip_width);
                let copy_end_y = tile_end_y.min(strip_origin_y + strip_height);
                let copy_width = copy_end_x.saturating_sub(strip_origin_x + copy_start_x);
                let copy_height = copy_end_y.saturating_sub(strip_origin_y + copy_start_y);
                if copy_width == 0 || copy_height == 0 {
                    continue;
                }

                let strip_key = NdpiStripKey {
                    ifd_id: source.ifd_id,
                    col: native_col,
                    native_row,
                    scale_denom: 1,
                };
                let dest_x = strip_origin_x
                    .saturating_add(copy_start_x)
                    .saturating_sub(tile_origin_x);
                let dest_y = strip_origin_y
                    .saturating_add(copy_start_y)
                    .saturating_sub(tile_origin_y);
                needed_strips.push(NeededNdpiStrip {
                    strip_key,
                    strip_req: TileRequest {
                        col: i64::from(native_col),
                        row: i64::from(native_row),
                        ..req.source_tile()
                    },
                    copy_start_x,
                    copy_start_y,
                    copy_width,
                    copy_height,
                    dest_x,
                    dest_y,
                    strip: self.get_cached_ndpi_strip(strip_key),
                });
            }
        }

        let tile_len = checked_product_to_usize(
            &[u64::from(content_width), u64::from(content_height), 3],
            self.container.limits().decoded_output_bytes(),
            "NDPI display tile",
        )
        .map_err(|reason| WsiError::display_tile_read(req, reason))?;
        let mut tile_data = vec![255u8; tile_len];
        let dst_stride = content_width as usize * 3;

        // Uncached strips decode in order on this thread; see `NdpiRegionReader`.
        for needed in needed_strips {
            let strip = match needed.strip {
                Some(strip) => strip,
                None => self.get_or_decode_ndpi_strip(
                    &needed.strip_req,
                    source,
                    needed.strip_key,
                    (vtw, vth),
                    (level_w, level_h),
                )?,
            };

            let copy_start_x = needed.copy_start_x;
            let copy_start_y = needed.copy_start_y;
            let copy_width = needed.copy_width;
            let copy_height = needed.copy_height;
            let dest_x = needed.dest_x;
            let dest_y = needed.dest_y;

            if strip.layout != CpuTileLayout::Interleaved || strip.channels != 3 {
                return Err(WsiError::TileRead {
                    col: req.col,
                    row: req.row,
                    level: req.level.get(),
                    reason: "NDPI display tile expected interleaved RGB strips".into(),
                });
            }
            let CpuTileData::U8(strip_rgb) = &strip.data else {
                return Err(WsiError::TileRead {
                    col: req.col,
                    row: req.row,
                    level: req.level.get(),
                    reason: "NDPI display tile expected U8 RGB strip data".into(),
                });
            };
            let src_stride = strip.width as usize * 3;
            let copy_row_bytes = copy_width as usize * 3;
            for row in 0..copy_height as usize {
                let src_off =
                    (copy_start_y as usize + row) * src_stride + copy_start_x as usize * 3;
                let dst_off = (dest_y as usize + row) * dst_stride + dest_x as usize * 3;
                tile_data[dst_off..dst_off + copy_row_bytes]
                    .copy_from_slice(&strip_rgb[src_off..src_off + copy_row_bytes]);
            }
        }

        Ok(CpuTile {
            width: content_width,
            height: content_height,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(tile_data),
        })
    }

    pub(super) fn ndpi_jpeg_tile_payload(
        &self,
        req: &TileRequest,
        source: NdpiJpegSource<'_>,
        strip_key: NdpiStripKey,
        (virtual_tile_width, virtual_tile_height): (u32, u32),
        (level_width, level_height): (u32, u32),
    ) -> Result<NdpiJpegTilePayload, WsiError> {
        if strip_key.native_row >= source.tiles_down {
            return Err(WsiError::tile_read(
                req,
                format!("NDPI strip row {} out of range", strip_key.native_row),
            ));
        }
        if strip_key.col >= source.tiles_across {
            return Err(WsiError::tile_read(
                req,
                format!("NDPI strip column {} out of range", strip_key.col),
            ));
        }

        let strip_origin_y = strip_key.native_row * virtual_tile_height;
        let strip_height = virtual_tile_height.min(level_height.saturating_sub(strip_origin_y));
        let strip_width =
            virtual_tile_width.min(level_width.saturating_sub(strip_key.col * virtual_tile_width));

        let (segment_start, segment_end) = self
            .ndpi_restart_segment(
                source.ifd_id,
                source.tiles_across,
                source.strip_offset,
                source.strip_byte_count,
                strip_key,
            )?
            .map_err(|err| WsiError::tile_read(req, err.to_string()))?;
        let jpeg_header = source.jpeg_header;
        if jpeg_header.is_empty() {
            return Err(WsiError::tile_read(req, "NDPI JPEG header is empty"));
        }

        let segment_len = segment_end.saturating_sub(segment_start);
        let read_offset = source
            .strip_offset
            .checked_add(segment_start)
            .ok_or_else(|| WsiError::tile_read(req, "NDPI strip offset overflow"))?;
        let segment = self
            .container
            .pread(read_offset, segment_len)
            .map_err(|e| e.into_wsi_error(self.container.path()))?;
        let entropy = strip_trailing_eoi_marker(strip_trailing_restart_marker(
            strip_leading_restart_marker(&segment),
        ));
        let mut tile_jpeg = Vec::with_capacity(jpeg_header.len() + entropy.len() + 2);
        tile_jpeg.extend_from_slice(jpeg_header);
        disable_jpeg_restart_interval(&mut tile_jpeg);
        tile_jpeg.extend_from_slice(entropy);
        tile_jpeg.extend_from_slice(&[0xFF, 0xD9]);

        Ok(NdpiJpegTilePayload {
            jpeg: tile_jpeg,
            width: strip_width,
            height: strip_height,
        })
    }

    pub(super) fn decode_ndpi_strip(
        &self,
        req: &TileRequest,
        source: NdpiJpegSource<'_>,
        strip_key: NdpiStripKey,
        virtual_tile: (u32, u32),
        level: (u32, u32),
    ) -> Result<Arc<CpuTile>, WsiError> {
        record(Event::NdpiStripDecodes, 1);
        let payload = self.ndpi_jpeg_tile_payload(req, source, strip_key, virtual_tile, level)?;
        let color_transform = self
            .tiff_jpeg_decode_options_for_data(source.ifd_id, false, &payload.jpeg, None)
            .color_transform;
        let decoded = if strip_key.scale_denom == 1 {
            decode_jpeg_rgb_with_size_override(
                &payload.jpeg,
                None,
                payload.width,
                payload.height,
                color_transform,
            )?
        } else {
            let scale = j2k_downscale_for_factor(strip_key.scale_denom).ok_or_else(|| {
                WsiError::tile_read(
                    req,
                    format!(
                        "invalid NDPI strip scale denominator {}",
                        strip_key.scale_denom
                    ),
                )
            })?;
            decode_jpeg_rgb_downscaled_with_size_override(
                &payload.jpeg,
                payload.width,
                payload.height,
                scale,
                color_transform,
            )?
        };
        let decoded = cpu_tile_from_rgb_pixels(decoded.width, decoded.height, decoded.pixels)?;

        Ok(Arc::new(decoded))
    }

    pub(super) fn get_or_decode_ndpi_strip(
        &self,
        req: &TileRequest,
        source: NdpiJpegSource<'_>,
        strip_key: NdpiStripKey,
        virtual_tile: (u32, u32),
        level: (u32, u32),
    ) -> Result<Arc<CpuTile>, WsiError> {
        self.ndpi_strip_cache
            .get_or_try_insert_with(strip_key, || {
                self.decode_ndpi_strip(req, source, strip_key, virtual_tile, level)
                    .map_err(|err| err.to_string())
            })
            .map_err(|reason| WsiError::tile_read(req, reason))
    }
}

/// Strip and image coordinates are `u32`, so a larger level saturates instead of
/// wrapping to a small one.
pub(super) fn saturating_u32(extent: u64) -> u32 {
    u32::try_from(extent).unwrap_or(u32::MAX)
}

/// Clips a display tile to its level, rejecting tiles that start left of or above it.
/// Both ends of the returned rectangle fit in `u32`.
pub(super) fn ndpi_display_rect(
    req: &TileViewRequest,
    level_dimensions: (u64, u64),
) -> Result<PixelRect, WsiError> {
    let region = clipped_display_region(req, level_dimensions)
        .filter(|region| region.origin_px.0 >= 0 && region.origin_px.1 >= 0)
        .ok_or_else(|| WsiError::display_tile_read(req, "display tile origin out of bounds"))?;
    let (width, height) = region.size_px;
    let bounded_origin = |origin: i64, extent: u32| {
        u32::try_from(origin)
            .ok()
            .filter(|origin| origin.checked_add(extent).is_some())
    };
    let (Some(x), Some(y)) = (
        bounded_origin(region.origin_px.0, width),
        bounded_origin(region.origin_px.1, height),
    ) else {
        return Err(WsiError::display_tile_read(
            req,
            "NDPI display tile exceeds u32",
        ));
    };
    Ok(PixelRect::new(x, y, width, height))
}

pub(super) fn ndpi_restart_segments_align_to_rows(
    level_width: u64,
    virtual_tile_width: u32,
    restart_interval: u16,
) -> bool {
    if level_width == 0 || virtual_tile_width == 0 || restart_interval == 0 {
        return false;
    }
    let restart_interval = u64::from(restart_interval);
    let virtual_tile_width = u64::from(virtual_tile_width);
    if !virtual_tile_width.is_multiple_of(restart_interval) {
        return false;
    }
    let mcu_width = virtual_tile_width / restart_interval;
    if mcu_width == 0 {
        return false;
    }
    level_width
        .div_ceil(mcu_width)
        .is_multiple_of(restart_interval)
}

#[derive(Debug)]
pub(super) enum NdpiMcuSegmentError {
    IndexOutOfRange {
        idx: usize,
        len: usize,
    },
    NotIncreasing {
        idx: usize,
    },
    OutsideStrip {
        start: u64,
        end: u64,
        strip_byte_count: u64,
    },
}

impl std::fmt::Display for NdpiMcuSegmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexOutOfRange { idx, len } => {
                write!(f, "NDPI MCU-starts index {idx} out of range (len={len})")
            }
            Self::NotIncreasing { idx } => write!(
                f,
                "NDPI MCU-starts table is not strictly increasing at index {idx}"
            ),
            Self::OutsideStrip {
                start,
                end,
                strip_byte_count,
            } => write!(
                f,
                "NDPI MCU segment [{start}, {end}) exceeds strip byte count {strip_byte_count}"
            ),
        }
    }
}

/// Strip-relative byte range of restart segment `idx`.
fn ndpi_mcu_segment(
    mcu_starts: &NdpiMcuStarts<'_>,
    idx: usize,
    strip_byte_count: u64,
) -> Result<(u64, u64), NdpiMcuSegmentError> {
    let Some(start) = mcu_starts.get(idx) else {
        return Err(NdpiMcuSegmentError::IndexOutOfRange {
            idx,
            len: mcu_starts.low.len(),
        });
    };
    let next = mcu_starts.get(idx + 1);
    if next.is_some_and(|next| next <= start) {
        return Err(NdpiMcuSegmentError::NotIncreasing { idx });
    }
    let end = next.unwrap_or(strip_byte_count);
    if start >= strip_byte_count || end > strip_byte_count || end <= start {
        return Err(NdpiMcuSegmentError::OutsideStrip {
            start,
            end,
            strip_byte_count,
        });
    }
    Ok((start, end))
}
