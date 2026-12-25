use super::super::*;
use crate::decode::jpeg::frame::JpegFrameInfo;

#[derive(Clone, Copy)]
pub(in super::super) struct TiledIfdTileSpan {
    pub(in super::super) offset: u64,
    pub(in super::super) byte_count: u64,
    pub(in super::super) width: u32,
    pub(in super::super) height: u32,
}

impl TiffPixelReader {
    pub(in super::super) fn tiled_ifd_tile_index_and_dimensions(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
    ) -> Result<(usize, u32, u32), WsiError> {
        let col = req.col;
        let row = req.row;

        let (_, _, level) = self
            .layout
            .dataset
            .level(req.scene, req.series, req.level)?;

        // Both calls below follow a check that rejects negative coordinates.
        let tile_index = |tiles_across: u64| {
            (row as u64)
                .checked_mul(tiles_across)
                .and_then(|row_start| row_start.checked_add(col as u64))
                .and_then(|index| usize::try_from(index).ok())
                .ok_or_else(|| WsiError::tile_read(req, "TIFF tile index overflows usize"))
        };

        match (&level.tile_layout, level.regular_tile(req)?) {
            (TileLayout::Regular { tiles_across, .. }, Some(tile)) => {
                Ok((tile_index(*tiles_across)?, tile.width, tile.height))
            }
            (TileLayout::Irregular { tiles, .. }, _) => {
                let entry = tiles.get(&(col, row)).ok_or_else(|| {
                    WsiError::tile_read(req, format!("no irregular tile at ({},{})", col, row))
                })?;
                let geometry = self
                    .stored_tile_geometry(ifd_id)
                    .map_err(|reason| WsiError::tile_read(req, reason))?;
                let tile_idx = match entry.tiff_tile_index {
                    Some(tile_idx) => tile_idx,
                    None if col < 0 || row < 0 => {
                        return Err(WsiError::tile_read(
                            req,
                            "irregular tile row/col out of range for TIFF tile grid",
                        ));
                    }
                    None => tile_index(geometry.tiles_across)?,
                };
                let clip = |extent: u64, position: i64, size: u32| {
                    let start = (position.max(0) as u64).saturating_mul(u64::from(size));
                    extent.saturating_sub(start).min(u64::from(size)) as u32
                };
                Ok((
                    tile_idx,
                    clip(geometry.width, col, geometry.tile_width),
                    clip(geometry.height, row, geometry.tile_height),
                ))
            }
            _ => Err(WsiError::tile_read(
                req,
                "TiledIfd does not use WholeLevel layout",
            )),
        }
    }

    pub(in super::super) fn read_tiled_ifd_tile(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
        jpeg_tables: Option<&[u8]>,
        compression: Compression,
    ) -> Result<CpuTile, WsiError> {
        let span = self.tiled_ifd_tile_span(req, ifd_id)?;
        self.decode_tiled_ifd_tile_span(ifd_id, span, jpeg_tables, compression)
            .map_err(|err| err.or_tile_read(req))
    }

    pub(in super::super) fn tiled_ifd_offsets_and_byte_counts(
        &self,
        ifd_id: IfdId,
    ) -> Result<(&[u64], &[u64]), WsiError> {
        let offsets = self
            .container
            .get_u64_array(ifd_id, tags::TILE_OFFSETS)
            .map_err(|e| e.into_wsi_error(self.container.path()))?;
        let byte_counts = self
            .container
            .get_u64_array(ifd_id, tags::TILE_BYTE_COUNTS)
            .map_err(|e| e.into_wsi_error(self.container.path()))?;
        Ok((offsets, byte_counts))
    }

    pub(in super::super) fn tiled_ifd_tile_span(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
    ) -> Result<TiledIfdTileSpan, WsiError> {
        let (tile_idx, width, height) = self.tiled_ifd_tile_index_and_dimensions(req, ifd_id)?;
        let (offsets, byte_counts) = self.tiled_ifd_offsets_and_byte_counts(ifd_id)?;
        if tile_idx >= offsets.len() || tile_idx >= byte_counts.len() {
            return Err(WsiError::tile_read(
                req,
                format!(
                    "tile index {} out of range (offsets={}, byte_counts={})",
                    tile_idx,
                    offsets.len(),
                    byte_counts.len()
                ),
            ));
        }
        Ok(TiledIfdTileSpan {
            offset: offsets[tile_idx],
            byte_count: byte_counts[tile_idx],
            width,
            height,
        })
    }

    pub(in super::super) fn read_tiled_ifd_tile_span(
        &self,
        span: TiledIfdTileSpan,
    ) -> Result<Vec<u8>, WsiError> {
        self.container
            .pread(span.offset, span.byte_count)
            .map_err(|err| err.into_wsi_error(self.container.path()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn decode_tiled_ifd_tile_index(
        &self,
        ifd_id: IfdId,
        tile_idx: usize,
        jpeg_tables: Option<&[u8]>,
        compression: Compression,
        width: u32,
        height: u32,
        offsets: &[u64],
        byte_counts: &[u64],
    ) -> Result<CpuTile, WsiError> {
        if tile_idx >= offsets.len() || tile_idx >= byte_counts.len() {
            return Err(WsiError::UnsupportedFormat(format!(
                "tile index {} out of range (offsets={}, byte_counts={})",
                tile_idx,
                offsets.len(),
                byte_counts.len(),
            )));
        }

        let span = TiledIfdTileSpan {
            offset: offsets[tile_idx],
            byte_count: byte_counts[tile_idx],
            width,
            height,
        };
        self.decode_tiled_ifd_tile_span(ifd_id, span, jpeg_tables, compression)
    }

    pub(in super::super) fn decode_tiled_ifd_tile_span(
        &self,
        ifd_id: IfdId,
        span: TiledIfdTileSpan,
        jpeg_tables: Option<&[u8]>,
        compression: Compression,
    ) -> Result<CpuTile, WsiError> {
        let TiledIfdTileSpan { width, height, .. } = span;
        if span.byte_count == 0 {
            return self.empty_tiled_ifd_tile(width, height);
        }

        let tile_data = self.read_tiled_ifd_tile_span(span)?;
        match compression {
            Compression::Jpeg => {
                self.decode_tiled_ifd_jpeg_tile_data(ifd_id, jpeg_tables, &tile_data, width, height)
            }
            Compression::Jp2kRgb | Compression::Jp2kYcbcr => decode_one_jp2k(Jp2kDecodeJob {
                data: Cow::Borrowed(&tile_data),
                expected_width: width,
                expected_height: height,
                rgb_color_space: compression == Compression::Jp2kRgb,
                backend: BackendRequest::Cpu,
            }),
            Compression::None
            | Compression::Lzw
            | Compression::Deflate
            | Compression::Zstd
            | Compression::PackBits
            | Compression::JpegXr => {
                let physical_width = self
                    .container
                    .get_u32(ifd_id, tags::TILE_WIDTH)
                    .unwrap_or(width);
                let physical_height = self
                    .container
                    .get_u32(ifd_id, tags::TILE_LENGTH)
                    .unwrap_or(height);
                let physical = if compression == Compression::JpegXr {
                    self.decode_jpegxr_tile(ifd_id, &tile_data, physical_width, physical_height)?
                } else if compression == Compression::None {
                    self.decode_uncompressed_tile(
                        ifd_id,
                        &tile_data,
                        physical_width,
                        physical_height,
                    )?
                } else {
                    self.decode_compressed_tiff_tile_data(
                        ifd_id,
                        compression,
                        &tile_data,
                        physical_width,
                        physical_height,
                    )?
                };
                Self::crop_interleaved_top_left(physical, width, height)
            }
            other => Err(WsiError::UnsupportedFormat(format!(
                "unsupported TiledIfd compression: {:?}",
                other,
            ))),
        }
    }

    pub(in super::super) fn read_tiled_ifd_raw_jpeg_tile(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
        jpeg_tables: Option<&[u8]>,
    ) -> Result<RawCompressedTile, WsiError> {
        let span = self.tiled_ifd_tile_span(req, ifd_id)?;
        if span.byte_count == 0 {
            return Err(WsiError::Unsupported {
                reason: "JPEG passthrough does not support empty TIFF tiles".into(),
            });
        }
        let tile_data = self.read_tiled_ifd_tile_span(span)?;
        let (data, info) = standalone_jpeg_frame_owned(tile_data, jpeg_tables)?;
        let photometric_interpretation =
            self.tiff_jpeg_raw_photometric_with_tables(ifd_id, &data, jpeg_tables, &info)?;
        if info.width < span.width || info.height < span.height {
            return Err(WsiError::tile_read(
                req,
                format!(
                    "TIFF JPEG tile is {}x{}, smaller than its {}x{} tile",
                    info.width, info.height, span.width, span.height
                ),
            ));
        }
        Ok(RawCompressedTile::builder(Compression::Jpeg)
            .dimensions(info.width, info.height)
            .bits_allocated(info.bits_allocated)
            .samples_per_pixel(info.samples_per_pixel)
            .photometric_interpretation(photometric_interpretation)
            // Edge JPEGs commonly keep the whole stored tile.
            .tile_region_unless_whole(PixelRect::new(0, 0, span.width, span.height))
            .data(data)
            .build()?)
    }

    /// [`Self::tiff_jpeg_raw_photometric_with_tables`] for IFDs without shared
    /// tables, such as NDPI's.
    pub(in super::super) fn tiff_jpeg_raw_photometric(
        &self,
        ifd_id: IfdId,
        data: &[u8],
        info: &JpegFrameInfo,
    ) -> Result<EncodedTilePhotometricInterpretation, WsiError> {
        self.tiff_jpeg_raw_photometric_with_tables(ifd_id, data, None, info)
    }

    /// `jpeg_tables` are the IFD's stored tables. Merging them into `data` keeps
    /// only DQT and DHT, but the decoder also follows their color markers.
    pub(in super::super) fn tiff_jpeg_raw_photometric_with_tables(
        &self,
        ifd_id: IfdId,
        data: &[u8],
        jpeg_tables: Option<&[u8]>,
        info: &JpegFrameInfo,
    ) -> Result<EncodedTilePhotometricInterpretation, WsiError> {
        self.tiff_jpeg_photometric(
            self.container.get_u32(ifd_id, tags::PHOTOMETRIC).ok(),
            u32::from(info.samples_per_pixel),
            jpeg_bitstream_color_hint(data, jpeg_tables),
        )
    }

    pub(in super::super) fn read_tiled_ifd_raw_jp2k_tile(
        &self,
        req: &TileRequest,
        ifd_id: IfdId,
        compression: Compression,
    ) -> Result<RawCompressedTile, WsiError> {
        let span = self.tiled_ifd_tile_span(req, ifd_id)?;
        if span.byte_count == 0 {
            return Err(WsiError::Unsupported {
                reason: "J2K passthrough does not support empty TIFF tiles".into(),
            });
        }

        let data = self.read_tiled_ifd_tile_span(span)?;
        let (bits_allocated, samples_per_pixel, photometric_interpretation) =
            self.tiled_ifd_jp2k_format(ifd_id, compression)?;
        let (width, height) = j2k::J2kDecoder::inspect(&data)
            .map_err(|err| WsiError::tile_read(req, format!("J2K tile header: {err}")))?
            .dimensions;
        if width < span.width || height < span.height {
            return Err(WsiError::tile_read(
                req,
                format!(
                    "TIFF J2K tile is {width}x{height}, smaller than its {}x{} tile",
                    span.width, span.height
                ),
            ));
        }

        Ok(RawCompressedTile::builder(compression)
            .dimensions(width, height)
            .bits_allocated(bits_allocated)
            .samples_per_pixel(samples_per_pixel)
            .photometric_interpretation(photometric_interpretation)
            // Like JPEG, an edge codestream commonly keeps the whole stored tile.
            .tile_region_unless_whole(PixelRect::new(0, 0, span.width, span.height))
            .data(data)
            .build()?)
    }

    /// Uses TIFF tags and the compression code, not the codestream header.
    pub(in super::super) fn tiled_ifd_jp2k_format(
        &self,
        ifd_id: IfdId,
        compression: Compression,
    ) -> Result<(u16, u16, EncodedTilePhotometricInterpretation), WsiError> {
        let samples_per_pixel = self
            .container
            .get_u32(ifd_id, tags::SAMPLES_PER_PIXEL)
            .unwrap_or(3);
        if samples_per_pixel == 0 || samples_per_pixel > u32::from(u16::MAX) {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "J2K passthrough requires samples per pixel to fit in u16, got {samples_per_pixel}"
                ),
            });
        }
        let bits_allocated =
            self.container
                .bits_per_sample(ifd_id)
                .map_err(|err| WsiError::Unsupported {
                    reason: format!("J2K passthrough requires uniform bits per sample: {err}"),
                })?;
        if bits_allocated == 0 || bits_allocated > u64::from(u16::MAX) {
            return Err(WsiError::Unsupported {
                reason: format!(
                    "J2K passthrough requires bits per sample to fit in u16, got {bits_allocated}"
                ),
            });
        }
        let photometric_interpretation = match samples_per_pixel {
            1 => EncodedTilePhotometricInterpretation::Monochrome2,
            3 if compression == Compression::Jp2kRgb => EncodedTilePhotometricInterpretation::Rgb,
            3 => EncodedTilePhotometricInterpretation::YbrFull422,
            other => {
                return Err(WsiError::Unsupported {
                    reason: format!("J2K passthrough supports 1 or 3 samples, got {other}"),
                });
            }
        };

        Ok((
            bits_allocated as u16,
            samples_per_pixel as u16,
            photometric_interpretation,
        ))
    }
}
