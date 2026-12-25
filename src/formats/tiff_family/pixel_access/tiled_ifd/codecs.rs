use super::super::*;
use crate::core::registry::crop_interleaved_samples;
use crate::formats::tiff_family::raw_sample_layout;

fn codec_error(
    codec: &'static str,
    source: impl std::error::Error + Send + Sync + 'static,
) -> WsiError {
    WsiError::Codec {
        codec,
        source: Box::new(source),
    }
}

impl TiffPixelReader {
    pub(in super::super) fn tiff_jpeg_decode_options_for_data(
        &self,
        ifd_id: IfdId,
        force_dimensions: bool,
        data: &[u8],
        tables: Option<&[u8]>,
    ) -> TiffJpegDecodeOptions {
        if self.layout.dataset.properties.vendor() == Some("philips") {
            return TiffJpegDecodeOptions {
                force_dimensions,
                color_transform: J2kColorTransform::Auto,
            };
        }

        let photometric = self
            .container
            .get_u32(ifd_id, tags::PHOTOMETRIC)
            .unwrap_or(2);
        let samples_per_pixel = self
            .container
            .get_u32(ifd_id, tags::SAMPLES_PER_PIXEL)
            .unwrap_or(3);
        TiffJpegDecodeOptions {
            force_dimensions,
            color_transform: tiff_jpeg_color_transform(
                photometric,
                samples_per_pixel,
                jpeg_bitstream_color_hint(data, tables),
            ),
        }
    }

    pub(in super::super) fn decode_tiled_ifd_jpeg_tile_data(
        &self,
        ifd_id: IfdId,
        jpeg_tables: Option<&[u8]>,
        tile_data: &[u8],
        width: u32,
        height: u32,
    ) -> Result<CpuTile, WsiError> {
        let options = self.tiff_jpeg_decode_options_for_data(ifd_id, false, tile_data, jpeg_tables);
        decode_one_jpeg(options.job(Cow::Borrowed(tile_data), jpeg_tables, width, height))
    }

    pub(in super::super) fn empty_tiled_ifd_tile(
        &self,
        width: u32,
        height: u32,
    ) -> Result<CpuTile, WsiError> {
        // Missing Philips and generic TIFF tiles represent transparent holes.
        if matches!(
            self.layout.dataset.properties.vendor(),
            Some("generic-tiff" | "philips")
        ) {
            Self::empty_transparent_tile(width, height)
        } else {
            zero_rgb_interleaved_u8_tile(width, height)
        }
    }

    pub(in super::super) fn empty_transparent_tile(
        width: u32,
        height: u32,
    ) -> Result<CpuTile, WsiError> {
        let byte_len = usize::try_from(width)
            .ok()
            .and_then(|width| {
                usize::try_from(height)
                    .ok()
                    .and_then(|height| width.checked_mul(height))
            })
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| {
                WsiError::UnsupportedFormat(format!(
                    "empty RGBA tile dimensions {width}x{height} overflow output buffer size"
                ))
            })?;
        CpuTile::from_u8_interleaved(width, height, 4, ColorSpace::Rgba, vec![0; byte_len])
    }

    pub(in super::super) fn decode_uncompressed_tile(
        &self,
        ifd_id: IfdId,
        data: &[u8],
        width: u32,
        height: u32,
    ) -> Result<CpuTile, WsiError> {
        use crate::formats::tiff_family::container::Endian;

        let spp = self
            .container
            .get_u32(ifd_id, tags::SAMPLES_PER_PIXEL)
            .unwrap_or(1);
        // Tag 262 PHOTOMETRIC: 0=MinIsWhite, 1=MinIsBlack, 2=RGB, 3=Palette, 6=YCbCr.
        // Real NDPI associated thumbnails omit the tag on 8-bit grayscale strips.
        let photometric = self
            .container
            .get_u32(ifd_id, tags::PHOTOMETRIC)
            .unwrap_or(if spp == 1 { 1 } else { 2 });
        // Tag 284 PLANAR_CONFIGURATION: 1=chunky (default), 2=planar
        let planar = self
            .container
            .get_u32(ifd_id, tags::PLANAR_CONFIGURATION)
            .unwrap_or(1);

        let endian = self.container.endian();

        if planar == 2 {
            return Err(WsiError::UnsupportedFormat(
                "planar TIFF tiles not supported".into(),
            ));
        }

        let bps_val = self
            .container
            .bits_per_sample(ifd_id)
            .map_err(|err| err.into_wsi_error(self.container.path()))?;
        // Tag 339 SAMPLE_FORMAT: 1=unsigned int (default), 2=signed int, 3=float
        let sample_format = self
            .container
            .sample_format(ifd_id)
            .map_err(|err| err.into_wsi_error(self.container.path()))?;

        let Some((sample_type, color_space)) =
            raw_sample_layout(bps_val, sample_format, spp, photometric)
        else {
            return Err(WsiError::UnsupportedFormat(format!(
                "unsupported uncompressed format: bps={}, format={}, spp={}, photometric={}",
                bps_val, sample_format, spp, photometric,
            )));
        };

        let expected_bytes = crate::core::limits::checked_product_to_usize(
            &[
                u64::from(width),
                u64::from(height),
                u64::from(spp),
                sample_type.byte_size() as u64,
            ],
            crate::core::limits::MAX_DECODED_IMAGE_BYTES,
            "uncompressed TIFF tile",
        )
        .map_err(WsiError::DisplayConversion)?;
        if data.len() < expected_bytes {
            return Err(WsiError::TileRead {
                col: 0,
                row: 0,
                level: 0u32,
                reason: format!(
                    "uncompressed tile data too short: {} < {}",
                    data.len(),
                    expected_bytes,
                ),
            });
        }

        let sample_data = match sample_type {
            SampleType::Uint8 => {
                let mut bytes = data[..expected_bytes].to_vec();
                // MinIsWhite: invert grayscale values
                if photometric == 0 {
                    for b in &mut bytes {
                        *b = 255 - *b;
                    }
                }
                CpuTileData::u8(bytes)
            }
            SampleType::Uint16 => {
                let mut samples: Vec<u16> = data[..expected_bytes]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| match endian {
                        Endian::Little => u16::from_le_bytes(*c),
                        Endian::Big => u16::from_be_bytes(*c),
                    })
                    .collect();
                if photometric == 0 {
                    for s in &mut samples {
                        *s = u16::MAX - *s;
                    }
                }
                CpuTileData::u16(samples)
            }
            SampleType::Float32 => {
                let samples: Vec<f32> = data[..expected_bytes]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| match endian {
                        Endian::Little => f32::from_le_bytes(*c),
                        Endian::Big => f32::from_be_bytes(*c),
                    })
                    .collect();
                CpuTileData::f32(samples)
            }
        };

        // MinIsWhite samples were inverted above, so they report as Grayscale.
        Ok(CpuTile {
            width,
            height,
            channels: spp as u16,
            color_space,
            layout: CpuTileLayout::Interleaved,
            data: sample_data,
        })
    }

    pub(in super::super) fn expected_uncompressed_tile_bytes(
        &self,
        ifd_id: IfdId,
        width: u32,
        height: u32,
    ) -> Result<usize, WsiError> {
        let spp = self
            .container
            .get_u32(ifd_id, tags::SAMPLES_PER_PIXEL)
            .unwrap_or(1);
        let bps = self
            .container
            .bits_per_sample(ifd_id)
            .map_err(|err| err.into_wsi_error(self.container.path()))?;
        if bps == 0 || !bps.is_multiple_of(8) {
            return Err(WsiError::UnsupportedFormat(format!(
                "unsupported compressed TIFF bits per sample: {bps}"
            )));
        }
        checked_product_to_usize(
            &[u64::from(width), u64::from(height), u64::from(spp), bps / 8],
            MAX_DECODED_IMAGE_BYTES,
            "compressed TIFF tile",
        )
        .map_err(WsiError::UnsupportedFormat)
    }

    pub(in super::super) fn decompress_tiff_payload(
        &self,
        ifd_id: IfdId,
        compression: Compression,
        input: &[u8],
        expected_bytes: usize,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, WsiError> {
        let mut out = inflate_tiff_payload(compression, input, expected_bytes)?;
        self.apply_tiff_predictor(ifd_id, width, height, &mut out)?;
        Ok(out)
    }

    fn apply_tiff_predictor(
        &self,
        ifd_id: IfdId,
        width: u32,
        height: u32,
        data: &mut [u8],
    ) -> Result<(), WsiError> {
        use crate::formats::tiff_family::container::Endian;

        let predictor = self.container.get_u32(ifd_id, tags::PREDICTOR).unwrap_or(1);
        if predictor == 1 {
            return Ok(());
        }
        if predictor != 2 {
            return Err(WsiError::UnsupportedFormat(format!(
                "unsupported TIFF predictor: {predictor}"
            )));
        }

        let spp = self
            .container
            .get_u32(ifd_id, tags::SAMPLES_PER_PIXEL)
            .unwrap_or(1) as usize;
        let width = width as usize;
        let height = height as usize;
        if width == 0 || height == 0 || spp == 0 {
            return Ok(());
        }
        let bps = self
            .container
            .bits_per_sample(ifd_id)
            .map_err(|err| err.into_wsi_error(self.container.path()))?;

        match bps {
            8 => {
                let row_stride = width.checked_mul(spp).ok_or_else(|| {
                    WsiError::UnsupportedFormat("TIFF predictor row stride overflow".into())
                })?;
                if data.len() < row_stride.saturating_mul(height) {
                    return Err(WsiError::TileRead {
                        col: 0,
                        row: 0,
                        level: 0u32,
                        reason: "TIFF predictor payload is shorter than expected".into(),
                    });
                }
                for row in data.chunks_exact_mut(row_stride).take(height) {
                    for idx in spp..row_stride {
                        let prior = row[idx - spp];
                        row[idx] = row[idx].wrapping_add(prior);
                    }
                }
                Ok(())
            }
            16 => {
                let row_samples = width.checked_mul(spp).ok_or_else(|| {
                    WsiError::UnsupportedFormat("TIFF predictor row sample overflow".into())
                })?;
                let row_stride = row_samples.checked_mul(2).ok_or_else(|| {
                    WsiError::UnsupportedFormat("TIFF predictor row stride overflow".into())
                })?;
                if data.len() < row_stride.saturating_mul(height) {
                    return Err(WsiError::TileRead {
                        col: 0,
                        row: 0,
                        level: 0u32,
                        reason: "TIFF predictor payload is shorter than expected".into(),
                    });
                }
                for row in data.chunks_exact_mut(row_stride).take(height) {
                    for sample_idx in spp..row_samples {
                        let byte_idx = sample_idx * 2;
                        let prior_idx = (sample_idx - spp) * 2;
                        let current = match self.container.endian() {
                            Endian::Little => {
                                u16::from_le_bytes([row[byte_idx], row[byte_idx + 1]])
                            }
                            Endian::Big => u16::from_be_bytes([row[byte_idx], row[byte_idx + 1]]),
                        };
                        let prior = match self.container.endian() {
                            Endian::Little => {
                                u16::from_le_bytes([row[prior_idx], row[prior_idx + 1]])
                            }
                            Endian::Big => u16::from_be_bytes([row[prior_idx], row[prior_idx + 1]]),
                        };
                        let value = current.wrapping_add(prior);
                        let bytes = match self.container.endian() {
                            Endian::Little => value.to_le_bytes(),
                            Endian::Big => value.to_be_bytes(),
                        };
                        row[byte_idx..byte_idx + 2].copy_from_slice(&bytes);
                    }
                }
                Ok(())
            }
            _ => Err(WsiError::UnsupportedFormat(format!(
                "unsupported TIFF predictor bits per sample: {bps}"
            ))),
        }
    }

    pub(in super::super) fn decode_compressed_tiff_tile_data(
        &self,
        ifd_id: IfdId,
        compression: Compression,
        input: &[u8],
        width: u32,
        height: u32,
    ) -> Result<CpuTile, WsiError> {
        let expected_bytes = self.expected_uncompressed_tile_bytes(ifd_id, width, height)?;
        let decoded = self.decompress_tiff_payload(
            ifd_id,
            compression,
            input,
            expected_bytes,
            width,
            height,
        )?;
        self.decode_uncompressed_tile(ifd_id, &decoded, width, height)
    }

    pub(in super::super) fn crop_interleaved_top_left(
        tile: CpuTile,
        width: u32,
        height: u32,
    ) -> Result<CpuTile, WsiError> {
        if tile.width == width && tile.height == height {
            return Ok(tile);
        }
        if tile.layout != CpuTileLayout::Interleaved || width > tile.width || height > tile.height {
            return Err(WsiError::DisplayConversion(format!(
                "TIFF edge crop {width}x{height} is incompatible with {}x{} {:?} source",
                tile.width, tile.height, tile.layout
            )));
        }
        let channels = usize::from(tile.channels);
        let cropped = match &tile.data {
            CpuTileData::U8(samples) => {
                crop_interleaved_samples(samples, channels, tile.width, 0, 0, width, height)
                    .map(CpuTileData::u8)
            }
            CpuTileData::U16(samples) => {
                crop_interleaved_samples(samples, channels, tile.width, 0, 0, width, height)
                    .map(CpuTileData::u16)
            }
            CpuTileData::F32(samples) => {
                crop_interleaved_samples(samples, channels, tile.width, 0, 0, width, height)
                    .map(CpuTileData::f32)
            }
        };
        let data =
            cropped.map_err(|reason| WsiError::DisplayConversion(format!("TIFF crop {reason}")))?;
        CpuTile::new(
            width,
            height,
            tile.channels,
            tile.color_space,
            CpuTileLayout::Interleaved,
            data,
        )
    }
}

/// Leaves any TIFF predictor in place.
pub(in super::super) fn inflate_tiff_payload(
    compression: Compression,
    input: &[u8],
    expected_bytes: usize,
) -> Result<Vec<u8>, WsiError> {
    let mut out = vec![0_u8; expected_bytes];
    let written = match compression {
        Compression::Lzw => {
            let mut pool = LzwPool::new();
            LzwCodec::decompress_into(&mut pool, input, &mut out)
                .map_err(|error| codec_error("tiff-lzw", error))?
        }
        Compression::Deflate => {
            let mut pool = DeflatePool::new();
            DeflateCodec::decompress_into(&mut pool, input, &mut out)
                .map_err(|error| codec_error("tiff-deflate", error))?
        }
        Compression::Zstd => {
            let mut pool = ZstdPool::new();
            ZstdCodec::decompress_into(&mut pool, input, &mut out)
                .map_err(|error| codec_error("tiff-zstd", error))?
        }
        Compression::PackBits => PackBitsCodec::decompress_into(&mut NoPool, input, &mut out)
            .map_err(|error| codec_error("tiff-packbits", error))?,
        other => {
            return Err(WsiError::UnsupportedFormat(format!(
                "compression {:?} is not a tilecodec payload",
                other
            )));
        }
    };
    if written != expected_bytes {
        return Err(WsiError::UnsupportedFormat(format!(
            "decoded TIFF payload produced {written} bytes for a {expected_bytes}-byte tile"
        )));
    }
    Ok(out)
}
