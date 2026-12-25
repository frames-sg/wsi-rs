use std::borrow::Cow;
use std::sync::Arc;

use j2k_core::BackendRequest;

use crate::core::types::CpuTile;
use crate::decode::jp2k::{decode_batch_jp2k, Jp2kDecodeJob};
use crate::decode::jpeg::JpegDecodeJob;
use crate::error::WsiError;

use super::DicomImage;
use crate::formats::dicom::decode::{
    decode_dicom_jp2k_u16, decode_dicom_jpeg_batch, decode_jpegls_frame, decode_rle_lossless_frame,
    dicom_jpeg_color_transform, jp2k_photometric_is_ycbcr, native_frame_to_rgb,
    validate_jpeg_transfer_syntax_frame,
};
use crate::formats::dicom::metadata::DicomBitDepth;
use crate::formats::dicom::transfer_syntax::DicomTransferSyntax;

impl DicomImage {
    pub(in super::super) fn decode_uncompressed_frame_sample_buffer(
        &self,
        frame_index: u32,
        level: u32,
        col: i64,
        row: i64,
    ) -> Result<CpuTile, WsiError> {
        let native = self.read_native_raw_frame(frame_index, level, col, row)?;
        native_frame_to_rgb(
            native,
            self.tile_width,
            self.tile_height,
            self.samples_per_pixel,
            &self.photometric_interpretation,
            self.bit_depth,
        )
        .map_err(|err| WsiError::TileRead {
            col,
            row,
            level,
            reason: err.to_string(),
        })
    }

    /// The frame's bytes exactly as stored.
    fn read_native_frame(
        &self,
        frame_index: u32,
        level: u32,
        col: i64,
        row: i64,
    ) -> Result<Vec<u8>, WsiError> {
        let tile_read = |reason: String| WsiError::TileRead {
            col,
            row,
            level,
            reason,
        };
        let frame_len = crate::core::limits::checked_product_to_usize(
            &[
                u64::from(self.tile_width),
                u64::from(self.tile_height),
                u64::from(self.samples_per_pixel),
                u64::from(self.bit_depth.bytes_per_sample()),
            ],
            crate::core::limits::MAX_DECODED_IMAGE_BYTES,
            "native DICOM frame",
        )
        .map_err(tile_read)?;
        let native_pixel_data =
            self.frame_store.native_pixel_data.as_ref().ok_or_else(|| {
                tile_read("native DICOM Pixel Data location is unavailable".into())
            })?;
        let range = self.native_frame_range(frame_index).map_err(tile_read)?;
        let mut frame = crate::core::limits::reserved_vec(
            frame_len,
            "native DICOM frame",
            frame_len as u64,
            crate::core::limits::MAX_DECODED_IMAGE_BYTES,
        )?;
        frame.resize(frame_len, 0);
        self.frame_store.ensure_source_unchanged()?;
        native_pixel_data
            .source_file
            .read_exact_at(&mut frame, range.offset)
            .map_err(|source| WsiError::io_with_path(&self.frame_store.path, source))?;
        Ok(frame)
    }

    /// A native frame's interleaved samples, with 16-bit samples in host byte
    /// order and bits above `BitsStored` cleared. Raw and decoded reads share it.
    pub(in super::super) fn read_native_raw_frame(
        &self,
        frame_index: u32,
        level: u32,
        col: i64,
        row: i64,
    ) -> Result<Vec<u8>, WsiError> {
        let mut frame = self.read_native_frame(frame_index, level, col, row)?;
        let planar = self.samples_per_pixel == 3 && self.planar_configuration == Some(1);
        Ok(match self.bit_depth {
            DicomBitDepth::Eight if planar => interleave_rgb_planes(&frame),
            DicomBitDepth::Eight => frame,
            DicomBitDepth::Uint16 { .. } => {
                let from_stored =
                    if self.transfer_syntax == (DicomTransferSyntax::Native { big_endian: true }) {
                        u16::from_be_bytes
                    } else {
                        u16::from_le_bytes
                    };
                let mask = self.bit_depth.unsigned_sample_mask();
                for word in frame.as_chunks_mut::<2>().0 {
                    *word = (from_stored(*word) & mask).to_ne_bytes();
                }
                if planar {
                    interleave_rgb_planes(frame.as_chunks::<2>().0).into_flattened()
                } else {
                    frame
                }
            }
        })
    }

    pub(in super::super) fn validate_jpeg_frame(&self, frame: &[u8]) -> Result<(), WsiError> {
        validate_jpeg_transfer_syntax_frame(
            self.transfer_syntax,
            &self.transfer_syntax_uid,
            self.bit_depth,
            frame,
        )
    }

    pub(in super::super) fn decode_jp2k_u16_frame(
        &self,
        bytes: &[u8],
        parallelism: j2k::CpuDecodeParallelism,
    ) -> Result<CpuTile, WsiError> {
        decode_dicom_jp2k_u16(
            bytes,
            self.tile_width,
            self.tile_height,
            self.samples_per_pixel,
            &self.photometric_interpretation,
            self.bit_depth.bits_stored(),
            parallelism,
        )
    }

    pub(in super::super) fn jpeg_job<'a>(
        &self,
        bytes: &'a [u8],
    ) -> Result<JpegDecodeJob<'a>, WsiError> {
        self.validate_jpeg_frame(bytes)?;
        Ok(JpegDecodeJob {
            data: Cow::Borrowed(bytes),
            tables: None,
            expected_width: self.tile_width,
            expected_height: self.tile_height,
            color_transform: dicom_jpeg_color_transform(&self.photometric_interpretation),
            force_dimensions: false,
        })
    }

    /// For 8-bit frames only. 16-bit words use `decode_jp2k_u16_frame`.
    pub(in super::super) fn jp2k_job<'a>(&self, bytes: &'a [u8]) -> Jp2kDecodeJob<'a> {
        Jp2kDecodeJob {
            data: Cow::Borrowed(bytes),
            expected_width: self.tile_width,
            expected_height: self.tile_height,
            rgb_color_space: !jp2k_photometric_is_ycbcr(&self.photometric_interpretation),
            backend: BackendRequest::Cpu,
        }
    }

    pub(in super::super) fn decode_rle(&self, bytes: &[u8]) -> Result<CpuTile, WsiError> {
        decode_rle_lossless_frame(
            bytes,
            self.tile_width,
            self.tile_height,
            self.samples_per_pixel,
            &self.photometric_interpretation,
            self.bit_depth,
        )
    }

    pub(in super::super) fn decode_jpegls(&self, bytes: &[u8]) -> Result<CpuTile, WsiError> {
        decode_jpegls_frame(
            bytes,
            self.tile_width,
            self.tile_height,
            self.samples_per_pixel,
            &self.photometric_interpretation,
            self.bit_depth,
        )
    }

    pub(in super::super) fn decode_frame_sample_buffer(
        &self,
        frame_index: u32,
        level: u32,
        col: i64,
        row: i64,
    ) -> Result<CpuTile, WsiError> {
        let use_decoded_cache = self.transfer_syntax.is_encapsulated();
        if use_decoded_cache {
            if let Some(cached) = self.cached_decoded_frame(frame_index) {
                return Ok(cached.as_ref().clone());
            }
        }

        let extract = || self.extract_encapsulated_frame(frame_index, level, col, row, false);
        let tile_read = |err: WsiError| WsiError::TileRead {
            col,
            row,
            level,
            reason: err.to_string(),
        };
        let buffer = match self.transfer_syntax {
            DicomTransferSyntax::Jpeg(_) => {
                let bytes = extract()?;
                let job = self.jpeg_job(bytes.as_slice()).map_err(tile_read)?;
                crate::core::batch::exactly_one(
                    decode_dicom_jpeg_batch(self.bit_depth, &[job]),
                    "DICOM JPEG frame decode",
                )?
                .map_err(tile_read)?
            }
            DicomTransferSyntax::Jp2k { .. } => {
                let bytes = extract()?;
                match self.bit_depth {
                    DicomBitDepth::Eight => crate::core::batch::exactly_one(
                        decode_batch_jp2k(&[self.jp2k_job(bytes.as_slice())]),
                        "DICOM JP2K frame decode",
                    )?,
                    DicomBitDepth::Uint16 { .. } => crate::core::batch::install_codec_cpu(|| {
                        self.decode_jp2k_u16_frame(
                            bytes.as_slice(),
                            j2k::CpuDecodeParallelism::Auto,
                        )
                    }),
                }
                .map_err(tile_read)?
            }
            DicomTransferSyntax::Rle => {
                self.decode_rle(extract()?.as_slice()).map_err(tile_read)?
            }
            DicomTransferSyntax::JpegLs { .. } => self
                .decode_jpegls(extract()?.as_slice())
                .map_err(tile_read)?,
            DicomTransferSyntax::Native { .. } => {
                self.decode_uncompressed_frame_sample_buffer(frame_index, level, col, row)?
            }
        };

        if use_decoded_cache {
            self.cache_decoded_frame(frame_index, Arc::new(buffer.clone()));
        }
        Ok(buffer)
    }
}

fn interleave_rgb_planes<T: Copy>(planar: &[T]) -> Vec<T> {
    let (r_plane, rest) = planar.split_at(planar.len() / 3);
    let (g_plane, b_plane) = rest.split_at(r_plane.len());
    r_plane
        .iter()
        .zip(g_plane)
        .zip(b_plane)
        .flat_map(|((&r, &g), &b)| [r, g, b])
        .collect()
}
