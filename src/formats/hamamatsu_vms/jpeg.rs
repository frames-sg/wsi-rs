use super::model::VmsJpeg;
use super::*;
use crate::decode::jpeg::frame::{
    disable_jpeg_restart_interval, jpeg_mcu_dimensions, jpeg_segment_color_hint,
    JpegBitstreamColorHint,
};
use crate::decode::jpeg::{log_recovered_jpeg, slide_jpeg_decode_options};
use memchr::memchr;

const JPEG_HEADER_MAX_BYTES: usize = 1 << 20;
const JPEG_SCAN_CHUNK_BYTES: usize = 64 << 10;
const MAX_VMS_TILE_INDEX_BYTES: u64 = 128 * 1024 * 1024;
impl VmsJpeg {
    pub(super) fn parse_with_private_cache_budget(
        path: &Path,
        row_starts: Vec<Option<u64>>,
        private_cache_budget: &mut PrivateCacheBudget,
        encoded_unit_bytes: u64,
    ) -> Result<Self, WsiError> {
        let header = Self::read_header(path)?;
        Self::from_header(
            path,
            header,
            row_starts,
            private_cache_budget,
            encoded_unit_bytes,
        )
    }

    pub(super) fn read_header(path: &Path) -> Result<VmsJpegHeader, WsiError> {
        read_vms_jpeg_header(path).map_err(|err| {
            WsiError::invalid_slide(
                path,
                format!("failed to derive VMS JPEG tile geometry: {err}"),
            )
        })
    }

    pub(super) fn from_header(
        path: &Path,
        header: VmsJpegHeader,
        row_starts: Vec<Option<u64>>,
        private_cache_budget: &mut PrivateCacheBudget,
        encoded_unit_bytes: u64,
    ) -> Result<Self, WsiError> {
        let geometry = header.geometry;
        let tiles_across = geometry.width.div_ceil(geometry.tile_width);
        let tiles_down = geometry.height.div_ceil(geometry.tile_height);
        let tile_count = checked_vms_tile_count(path, tiles_across, tiles_down)?;
        let mut unreliable_mcu_starts = Vec::new();
        unreliable_mcu_starts
            .try_reserve_exact(tile_count)
            .map_err(|_| WsiError::ResourceLimit {
                resource: "VMS JPEG tile index",
                requested: MAX_VMS_TILE_INDEX_BYTES,
                limit: MAX_VMS_TILE_INDEX_BYTES,
            })?;
        unreliable_mcu_starts.resize(tile_count, None);
        for (row, offset) in row_starts.into_iter().enumerate().take(tiles_down as usize) {
            let idx = row * tiles_across as usize;
            if idx < unreliable_mcu_starts.len() {
                unreliable_mcu_starts[idx] = offset;
            }
        }
        let mut mcu_starts = Vec::new();
        mcu_starts
            .try_reserve_exact(tile_count)
            .map_err(|_| WsiError::ResourceLimit {
                resource: "VMS JPEG tile index",
                requested: MAX_VMS_TILE_INDEX_BYTES,
                limit: MAX_VMS_TILE_INDEX_BYTES,
            })?;
        mcu_starts.resize(tile_count, None);
        if !mcu_starts.is_empty() {
            mcu_starts[0] = Some(header.scan_data_offset);
        }
        let scan_file = header.file;
        #[cfg(unix)]
        let payload_file = scan_file
            .try_clone()
            .map_err(|source| WsiError::io_with_path(path, source))?;
        // PositionedFile's non-Unix fallback seeks its handle. Keep that cursor
        // independent from the lazy restart scanner's cursor.
        #[cfg(not(unix))]
        let payload_file =
            File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;

        let photometric = match (header.components, jpeg_segment_color_hint(&header.header)) {
            (1, _) => EncodedTilePhotometricInterpretation::Monochrome2,
            (_, JpegBitstreamColorHint::Rgb) => EncodedTilePhotometricInterpretation::Rgb,
            _ => EncodedTilePhotometricInterpretation::YbrFull422,
        };
        Ok(Self {
            path: path.to_path_buf(),
            location_path: Arc::from(path),
            codec: EncodedCodec::new(
                Compression::Jpeg,
                8,
                u16::from(header.components),
                photometric,
            ),
            tile_prefixes: Default::default(),
            file: Mutex::new(scan_file),
            payload_file: crate::core::positioned_file::PositionedFile::new(payload_file),
            header: header.header,
            sof_dimensions_offset: header.sof_dimensions_offset,
            file_len: header.file_len,
            width: geometry.width,
            height: geometry.height,
            tile_width: geometry.tile_width,
            tile_height: geometry.tile_height,
            tiles_across,
            tiles_down,
            mcu_starts: Mutex::new(mcu_starts),
            unreliable_mcu_starts,
            decoded_tile_cache: Mutex::new(PrivateCache::new(
                private_cache_budget.allocate_share(),
            )),
            comment: header.comment,
            encoded_unit_bytes,
        })
    }

    /// Size of tile (`tile_col`, `tile_row`) of this JPEG, clipped to its edge.
    pub(super) fn tile_size(&self, tile_col: u32, tile_row: u32) -> (u32, u32) {
        (
            self.tile_width
                .min(self.width.saturating_sub(tile_col * self.tile_width)),
            self.tile_height
                .min(self.height.saturating_sub(tile_row * self.tile_height)),
        )
    }

    pub(super) fn decode_tile(
        &self,
        tile_index: usize,
        scale_denom: u32,
    ) -> Result<CpuTile, WsiError> {
        let cache_key = (tile_index, scale_denom);
        if let Some(cached) = self
            .decoded_tile_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&cache_key)
        {
            return Ok(cached.as_ref().clone());
        }

        let scale = match scale_denom {
            1 => J2kDownscale::None,
            2 => J2kDownscale::Half,
            4 => J2kDownscale::Quarter,
            8 => J2kDownscale::Eighth,
            other => {
                return Err(WsiError::Jpeg(format!(
                    "unsupported VMS j2k downscale denominator {other}"
                )));
            }
        };
        let (width, height) = self.tile_size(
            tile_index as u32 % self.tiles_across,
            tile_index as u32 / self.tiles_across,
        );
        let data = self.tile_jpeg_bytes(tile_index, width, height)?;
        let view = j2k_jpeg::JpegView::parse_with_options(
            &data,
            slide_jpeg_decode_options(j2k_jpeg::ColorTransform::Auto),
        )
        .map_err(|err| WsiError::Jpeg(err.to_string()))?;
        let decoder =
            J2kJpegDecoder::from_view(view).map_err(|err| WsiError::Jpeg(err.to_string()))?;
        let roi = J2kRect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        };
        let (pixels, outcome) = decoder
            .decode_request(J2kJpegDecodeRequest::region_scaled(
                J2kPixelFormat::Rgb8,
                roi,
                scale,
            ))
            .map_err(|err| WsiError::Jpeg(err.to_string()))?;
        log_recovered_jpeg(&outcome);
        let scale_denom = scale.denominator();
        let width = width.div_ceil(scale_denom);
        let height = height.div_ceil(scale_denom);
        let tile = CpuTile {
            width,
            height,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(pixels),
        };
        let retained_bytes = u64::try_from(tile.data.byte_size()).unwrap_or(u64::MAX);
        self.decoded_tile_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(cache_key, Arc::new(tile.clone()), retained_bytes);
        Ok(tile)
    }

    /// A standalone JPEG of one tile: [`Self::tile_prefix`], the tile's
    /// restart interval, and EOI in place of the trailing marker.
    pub(super) fn tile_jpeg_bytes(
        &self,
        tile_index: usize,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, WsiError> {
        let (start, stop) = self.checked_tile_entropy_bounds(tile_index)?;
        let prefix = self.tile_prefix(width, height)?;
        let data_len = checked_vms_entropy_len_with_limit(
            stop - start,
            prefix.len(),
            self.encoded_unit_bytes,
        )?;
        let mut tile = Vec::new();
        tile.try_reserve_exact(prefix.len() + data_len)
            .map_err(|_| WsiError::ResourceLimit {
                resource: "VMS JPEG tile",
                requested: (prefix.len() + data_len) as u64,
                limit: self.encoded_unit_bytes,
            })?;
        tile.extend_from_slice(&prefix);
        tile.resize(prefix.len() + data_len, 0);
        self.payload_file
            .read_exact_at(&mut tile[prefix.len()..], start)
            .map_err(|source| WsiError::io_with_path(&self.path, source))?;
        if data_len < 2 || tile[tile.len() - 2] != 0xFF {
            return Err(WsiError::Jpeg(format!(
                "VMS JPEG entropy segment for {} does not end at a marker",
                self.path.display()
            )));
        }
        let last = tile.len() - 1;
        tile[last] = 0xD9;
        Ok(tile)
    }

    /// The file header for a `width` x `height` tile: SOF patched to the
    /// tile size and the restart interval removed, since a tile is exactly
    /// one restart interval.
    pub(super) fn tile_prefix(&self, width: u32, height: u32) -> Result<Arc<[u8]>, WsiError> {
        let shape =
            usize::from(width != self.tile_width) | usize::from(height != self.tile_height) << 1;
        if let Some(prefix) = self.tile_prefixes[shape].get() {
            return Ok(Arc::clone(prefix));
        }
        let mut header = self.header.clone();
        patch_sof_dimensions(&mut header, self.sof_dimensions_offset, width, height)?;
        disable_jpeg_restart_interval(&mut header);
        let prefix: Arc<[u8]> = header.into();
        Ok(Arc::clone(self.tile_prefixes[shape].get_or_init(|| prefix)))
    }

    /// Entropy bytes of one tile: from the byte after the previous restart
    /// marker to the end of its own trailing marker (RSTn, or EOI for the
    /// last tile), found through the lazy restart-marker index.
    pub(super) fn checked_tile_entropy_bounds(
        &self,
        tile_index: usize,
    ) -> Result<(u64, u64), WsiError> {
        let (start, stop) = self.tile_entropy_bounds(tile_index)?;
        if stop <= start || stop > self.file_len {
            return Err(WsiError::Jpeg(format!(
                "invalid VMS JPEG entropy bounds {}..{} for {}",
                start,
                stop,
                self.path.display()
            )));
        }
        Ok((start, stop))
    }

    fn tile_entropy_bounds(&self, tile_index: usize) -> Result<(u64, u64), WsiError> {
        let mut starts = self.mcu_starts.lock().unwrap_or_else(|e| e.into_inner());
        let tile_count = starts.len();
        if tile_index >= tile_count {
            return Err(WsiError::Jpeg(format!(
                "VMS JPEG tile index {tile_index} out of range {tile_count}"
            )));
        }
        self.ensure_mcu_start(&mut starts, tile_index)?;
        let Some(start) = starts[tile_index] else {
            return Err(WsiError::Jpeg(format!(
                "missing VMS JPEG MCU start for tile {tile_index}"
            )));
        };
        let stop = if tile_index + 1 == tile_count {
            self.file_len
        } else {
            self.ensure_mcu_start(&mut starts, tile_index + 1)?;
            let Some(stop) = starts[tile_index + 1] else {
                return Err(WsiError::Jpeg(format!(
                    "missing VMS JPEG MCU stop for tile {}",
                    tile_index + 1
                )));
            };
            stop
        };
        Ok((start, stop))
    }

    fn ensure_mcu_start(&self, starts: &mut [Option<u64>], target: usize) -> Result<(), WsiError> {
        if target >= starts.len() || starts[target].is_some() {
            return Ok(());
        }
        if starts[0].is_none() {
            starts[0] = Some(self.header.len() as u64);
        }

        let mut first_good = target;
        loop {
            if starts[first_good].is_some() {
                break;
            }
            if let Some(offset) = self
                .unreliable_mcu_starts
                .get(first_good)
                .and_then(|offset| *offset)
            {
                if first_good == 0 || self.valid_recorded_restart_offset(offset)? {
                    starts[first_good] = Some(offset);
                    break;
                }
            }
            if first_good == 0 {
                starts[0] = Some(self.header.len() as u64);
                break;
            }
            first_good -= 1;
        }

        let Some(offset) = starts[first_good] else {
            return Err(WsiError::Jpeg(format!(
                "missing VMS JPEG known MCU start before tile {target}"
            )));
        };
        if first_good == target {
            return Ok(());
        }
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.seek(SeekFrom::Start(offset))
            .map_err(|source| WsiError::io_with_path(&self.path, source))?;
        let requested = target - first_good;
        let found = find_restart_offsets(
            &mut file,
            self.file_len,
            &self.path,
            &mut starts[first_good + 1..],
            requested,
        )?;
        if found < requested {
            return Err(WsiError::Jpeg(format!(
                "could not find restart marker for VMS JPEG tile {} in {}",
                first_good + found + 1,
                self.path.display()
            )));
        }
        Ok(())
    }

    fn valid_recorded_restart_offset(&self, offset: u64) -> Result<bool, WsiError> {
        if offset == self.header.len() as u64 {
            return Ok(true);
        }
        if offset < 2 || offset > self.file_len {
            return Ok(false);
        }
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.seek(SeekFrom::Start(offset - 2))
            .map_err(|source| WsiError::io_with_path(&self.path, source))?;
        let mut marker = [0u8; 2];
        file.read_exact(&mut marker)
            .map_err(|source| WsiError::io_with_path(&self.path, source))?;
        Ok(marker[0] == 0xFF && (0xD0..=0xD7).contains(&marker[1]))
    }
}

fn checked_vms_tile_count(
    path: &Path,
    tiles_across: u32,
    tiles_down: u32,
) -> Result<usize, WsiError> {
    // Both factors are u32, so their product always fits in u64.
    let tile_count = u64::from(tiles_across) * u64::from(tiles_down);
    let index_bytes = tile_count
        .checked_mul(2)
        .and_then(|count| count.checked_mul(std::mem::size_of::<Option<u64>>() as u64))
        .ok_or_else(|| WsiError::invalid_slide(path, "VMS JPEG tile index size overflow"))?;
    if index_bytes > MAX_VMS_TILE_INDEX_BYTES {
        return Err(WsiError::ResourceLimit {
            resource: "VMS JPEG tile index",
            requested: index_bytes,
            limit: MAX_VMS_TILE_INDEX_BYTES,
        });
    }
    // The byte budget above bounds this well below usize::MAX even on 32-bit.
    Ok(tile_count as usize)
}

fn checked_vms_entropy_len_with_limit(
    segment_len: u64,
    header_len: usize,
    limit: u64,
) -> Result<usize, WsiError> {
    // Rust's supported address spaces are no wider than u64.
    let header_len = header_len as u64;
    let total_len = segment_len
        .checked_add(header_len)
        .ok_or_else(|| WsiError::Jpeg("VMS JPEG tile length overflow".into()))?;
    if total_len > limit {
        return Err(WsiError::ResourceLimit {
            resource: "VMS JPEG tile",
            requested: total_len,
            limit,
        });
    }
    // The compressed-input budget above is below the 32-bit address-space limit.
    Ok(segment_len as usize)
}

pub(super) struct VmsJpegHeader {
    file: File,
    pub(super) header: Vec<u8>,
    pub(super) components: u8,
    pub(super) geometry: JpegTileGeometry,
    pub(super) sof_dimensions_offset: usize,
    pub(super) scan_data_offset: u64,
    pub(super) file_len: u64,
    pub(super) comment: Option<String>,
}

pub(super) fn read_vms_jpeg_header(path: &Path) -> Result<VmsJpegHeader, WsiError> {
    let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
    let file_len = file
        .metadata()
        .map_err(|source| WsiError::io_with_path(path, source))?
        .len();
    let mut header = Vec::with_capacity(4096);
    let mut soi = [0u8; 2];
    read_exact_header(&mut file, path, &mut header, &mut soi)?;
    if soi != [0xFF, 0xD8] {
        return Err(WsiError::Jpeg("VMS JPEG missing SOI marker".into()));
    }

    let mut dimensions = None;
    let mut components = 0u8;
    let mut sof_dimensions_offset = None;
    let mut mcu_dimensions = None;
    let mut restart_interval = None;
    let mut comment = None;

    loop {
        let marker = read_next_header_marker(&mut file, path, &mut header)?;
        match marker {
            0xD9 => return Err(WsiError::Jpeg("VMS JPEG ended before SOS".into())),
            0x01 | 0xD0..=0xD7 => continue,
            _ => {}
        }

        let mut len_bytes = [0u8; 2];
        read_exact_header(&mut file, path, &mut header, &mut len_bytes)?;
        let seg_len = u16::from_be_bytes(len_bytes) as usize;
        if seg_len < 2 {
            return Err(WsiError::Jpeg(format!(
                "invalid VMS JPEG segment length {seg_len}"
            )));
        }
        let payload_start = header.len();
        let mut payload = vec![0u8; seg_len - 2];
        read_exact_header(&mut file, path, &mut header, &mut payload)?;

        match marker {
            0xC0..=0xC2 => {
                if payload.len() < 6 {
                    return Err(WsiError::Jpeg("truncated VMS JPEG SOF segment".into()));
                }
                if payload[0] != 8 {
                    return Err(WsiError::Jpeg(format!(
                        "unsupported VMS JPEG precision {}",
                        payload[0]
                    )));
                }
                let height = u16::from_be_bytes([payload[1], payload[2]]) as u32;
                let width = u16::from_be_bytes([payload[3], payload[4]]) as u32;
                components = payload[5];
                let component_count = usize::from(components);
                if component_count == 0 || payload.len() < 6 + component_count * 3 {
                    return Err(WsiError::Jpeg("truncated VMS JPEG component list".into()));
                }
                let sampling: Vec<(u8, u8)> = payload[6..6 + component_count * 3]
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|component| (component[1] >> 4, component[1] & 0x0F))
                    .collect();
                mcu_dimensions = jpeg_mcu_dimensions(&sampling);
                if width == 0 || height == 0 || mcu_dimensions.is_none() {
                    return Err(WsiError::Jpeg(
                        "invalid VMS JPEG dimensions or sampling".into(),
                    ));
                }
                dimensions = Some((width, height));
                sof_dimensions_offset = Some(payload_start + 1);
            }
            0xDD => {
                if payload.len() < 2 {
                    return Err(WsiError::Jpeg("truncated VMS JPEG DRI segment".into()));
                }
                let interval = u16::from_be_bytes([payload[0], payload[1]]);
                if interval != 0 {
                    restart_interval = Some(interval);
                }
            }
            0xFE if comment.is_none() => {
                let end = payload
                    .iter()
                    .position(|b| *b == 0)
                    .unwrap_or(payload.len());
                comment = Some(String::from_utf8_lossy(&payload[..end]).into_owned());
            }
            0xFE => {}
            0xDA => {
                let (width, height) = dimensions
                    .ok_or_else(|| WsiError::Jpeg("VMS JPEG missing SOF before SOS".into()))?;
                let restart_interval = restart_interval.ok_or_else(|| {
                    WsiError::Jpeg(
                        "VMS JPEG missing restart interval required for tile geometry".into(),
                    )
                })?;
                let (mcu_width, mcu_height) =
                    mcu_dimensions.expect("SOF dimensions and MCU geometry are recorded together");
                let mcus_per_row = width.div_ceil(mcu_width);
                let restart = u32::from(restart_interval);
                if restart > mcus_per_row {
                    return Err(WsiError::Jpeg(
                        "VMS JPEG restart interval greater than MCUs per row".into(),
                    ));
                }
                if mcus_per_row % restart != 0 {
                    return Err(WsiError::Jpeg(
                        "VMS JPEG restart interval does not align to MCU rows".into(),
                    ));
                }
                // Sampling factors are four-bit values and the restart interval
                // is u16, so this product is bounded well below u32::MAX.
                let tile_width = mcu_width * restart;
                let scan_data_offset = header.len() as u64;
                let sof_dimensions_offset = sof_dimensions_offset
                    .expect("SOF dimensions and their byte offset are recorded together");
                return Ok(VmsJpegHeader {
                    file,
                    header,
                    components,
                    geometry: JpegTileGeometry {
                        width,
                        height,
                        tile_width,
                        tile_height: mcu_height,
                    },
                    sof_dimensions_offset,
                    scan_data_offset,
                    file_len,
                    comment,
                });
            }
            _ => {}
        }
    }
}

fn read_exact_header(
    file: &mut File,
    path: &Path,
    header: &mut Vec<u8>,
    buf: &mut [u8],
) -> Result<(), WsiError> {
    if header.len().saturating_add(buf.len()) > JPEG_HEADER_MAX_BYTES {
        return Err(WsiError::Jpeg(format!(
            "VMS JPEG header exceeds {} bytes: {}",
            JPEG_HEADER_MAX_BYTES,
            path.display()
        )));
    }
    file.read_exact(buf)
        .map_err(|source| WsiError::io_with_path(path, source))?;
    header.extend_from_slice(buf);
    Ok(())
}

fn read_next_header_marker(
    file: &mut File,
    path: &Path,
    header: &mut Vec<u8>,
) -> Result<u8, WsiError> {
    let mut byte = [0u8; 1];
    loop {
        read_exact_header(file, path, header, &mut byte)?;
        if byte[0] == 0xFF {
            break;
        }
    }
    loop {
        read_exact_header(file, path, header, &mut byte)?;
        if byte[0] != 0xFF {
            return Ok(byte[0]);
        }
    }
}

fn patch_sof_dimensions(
    header: &mut [u8],
    dimensions_offset: usize,
    width: u32,
    height: u32,
) -> Result<(), WsiError> {
    let width = u16::try_from(width)
        .map_err(|_| WsiError::Jpeg(format!("VMS JPEG tile width {width} exceeds u16")))?;
    let height = u16::try_from(height)
        .map_err(|_| WsiError::Jpeg(format!("VMS JPEG tile height {height} exceeds u16")))?;
    let Some(dimensions_end) = dimensions_offset.checked_add(4) else {
        return Err(WsiError::Jpeg(
            "VMS JPEG SOF dimensions offset is outside header".into(),
        ));
    };
    if dimensions_end > header.len() {
        return Err(WsiError::Jpeg(
            "VMS JPEG SOF dimensions offset is outside header".into(),
        ));
    }
    header[dimensions_offset..dimensions_offset + 2].copy_from_slice(&height.to_be_bytes());
    header[dimensions_offset + 2..dimensions_end].copy_from_slice(&width.to_be_bytes());
    Ok(())
}

// Once the requested boundary is found, retain the other markers already in
// that read chunk. Later tile reads can use them without rereading the chunk.
fn find_restart_offsets(
    file: &mut File,
    file_len: u64,
    path: &Path,
    offsets: &mut [Option<u64>],
    minimum: usize,
) -> Result<usize, WsiError> {
    if offsets.is_empty() {
        return Ok(0);
    }
    let mut buf = [0u8; JPEG_SCAN_CHUNK_BYTES];
    let mut pending_ff = false;
    let mut found = 0;
    let mut base = file
        .stream_position()
        .map_err(|source| WsiError::io_with_path(path, source))?;
    loop {
        if base >= file_len {
            return Ok(found);
        }
        let n = file
            .read(&mut buf)
            .map_err(|source| WsiError::io_with_path(path, source))?;
        if n == 0 {
            return Ok(found);
        }
        let mut position = 0;
        while position < n {
            if !pending_ff {
                let Some(relative) = memchr(0xFF, &buf[position..n]) else {
                    break;
                };
                position += relative + 1;
                pending_ff = true;
            }

            if position == n {
                break;
            }
            let byte = buf[position];
            position += 1;
            if byte == 0xFF {
                continue;
            }
            pending_ff = false;
            if byte == 0x00 {
                continue;
            }
            if (0xD0..=0xD7).contains(&byte) {
                offsets[found] = Some(base + position as u64);
                found += 1;
                if found == offsets.len() {
                    return Ok(found);
                }
                continue;
            }
            if byte == 0xD9 || found >= minimum {
                return Ok(found);
            }
            return Err(WsiError::Jpeg(format!(
                "unexpected JPEG marker FF{byte:02X} while scanning {}",
                path.display()
            )));
        }
        if found >= minimum {
            return Ok(found);
        }
        base = base.saturating_add(n as u64);
    }
}

#[cfg(test)]
mod tests;
