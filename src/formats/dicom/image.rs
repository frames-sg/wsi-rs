use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::core::cache::{
    PrivateCache, PrivateCacheBudget, PRIVATE_CACHE_ENTRY_ACCOUNTING_FLOOR_BYTES,
};
use crate::core::file_identity::FileIdentity;
use crate::core::positioned_file::PositionedFile;
use crate::core::registry::OpenBudget;
use crate::core::types::{CpuTile, PixelRect, RawCompressedTile, SourceEncoding, TileRequest};
use crate::error::WsiError;

use super::decode::{
    crop_or_keep_sample_buffer_rgb, encapsulated_frame_without_padding,
    raw_photometric_interpretation,
};
use super::frame_index::DicomEncapsulatedFrames;
use super::metadata::{parse_sparse_tile_map_with_budget, DicomBitDepth, ParsedDicomMetadata};
use super::preflight::DicomPixelDataLocation;
use super::transfer_syntax::DicomTransferSyntax;

mod frame_decode;
mod frame_io;
mod frame_location;

pub(super) const BATCH_FRAME_READ_MAX_SPAN_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const BATCH_FRAME_READ_MAX_GAP_BYTES: u64 = 64 * 1024;

const SOURCE_CHANGED: &str = "DICOM source changed after metadata was parsed";

#[derive(Debug)]
pub(super) struct DicomImage {
    pub(super) sop_instance_uid: String,
    pub(super) transfer_syntax_uid: String,
    pub(super) transfer_syntax: DicomTransferSyntax,
    pub(super) photometric_interpretation: String,
    pub(super) samples_per_pixel: u16,
    pub(super) planar_configuration: Option<u16>,
    pub(super) bit_depth: DicomBitDepth,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) tile_width: u32,
    pub(super) tile_height: u32,
    pub(super) tiles_across: u32,
    pub(super) tiles_down: u32,
    pub(super) number_of_frames: u32,
    pub(super) grid: DicomGrid,
    pub(super) pixel_spacing: Option<(f64, f64)>,
    pub(super) objective_lens_power: Option<f64>,
    pub(super) icc_profile: Vec<u8>,
    pub(super) frame_store: DicomFrameStore,
    pub(super) decoded_frame_cache: Mutex<PrivateCache<u32, Arc<CpuTile>>>,
}

#[derive(Debug)]
pub(super) struct DicomFrameStore {
    /// Shared with the tile locations that report it.
    pub(super) path: Arc<Path>,
    pub(super) source_identity: FileIdentity,
    /// File size at metadata parse. Locations must fit within it.
    pub(super) source_len: u64,
    /// Opened by the first location that reads a frame's tail.
    pub(super) location_file: OnceLock<PositionedFile>,
    pub(super) encoded_unit_bytes: u64,
    pub(super) native_pixel_data: Option<NativePixelData>,
    pub(super) encapsulated_frames: Mutex<Option<Arc<DicomEncapsulatedFrames>>>,
    pub(super) compressed_frame_cache: Mutex<PrivateCache<u32, Arc<Vec<u8>>>>,
}

impl DicomFrameStore {
    fn open_source(&self) -> Result<File, WsiError> {
        FileIdentity::open_verified(&self.path, &self.source_identity, SOURCE_CHANGED)
    }

    /// A cached handle keeps reading the old file after `path` is replaced, and
    /// callers open a reported location by path, so neither notices the change.
    fn ensure_source_unchanged(&self) -> Result<(), WsiError> {
        self.source_identity
            .ensure_matches(&self.path, SOURCE_CHANGED)
    }
}

#[derive(Debug)]
pub(super) struct NativePixelData {
    source_file: PositionedFile,
    value_offset: u64,
    value_len: u32,
}

#[derive(Debug)]
pub(super) enum DicomGrid {
    Full,
    Sparse(HashMap<(u32, u32), u32>),
}

impl DicomImage {
    pub(super) fn from_metadata_with_private_cache_budget(
        meta: ParsedDicomMetadata,
        private_cache_budget: &mut PrivateCacheBudget,
        open_budget: &OpenBudget,
    ) -> Result<Self, WsiError> {
        let transfer_syntax =
            DicomTransferSyntax::supported(&meta.path, &meta.transfer_syntax_uid)?;
        // OpenSlide's DICOM contract uses the first optical path profile for
        // both main and associated images.
        let icc_profile = meta
            .source_icc_profiles
            .first()
            .map(|profile| profile.bytes.clone())
            .unwrap_or_default();
        let width = meta.total_pixel_matrix_columns.unwrap_or(meta.columns);
        let height = meta.total_pixel_matrix_rows.unwrap_or(meta.rows);
        let tile_width = meta.columns;
        let tile_height = meta.rows;
        let tiles_across = width.div_ceil(tile_width);
        let tiles_down = height.div_ceil(tile_height);
        let frame_index_bytes = u64::from(meta.number_of_frames).saturating_mul(64);
        open_budget.retain_index(frame_index_bytes)?;
        let grid = if meta.dimension_organization_type.as_deref() == Some("TILED_SPARSE") {
            DicomGrid::Sparse(parse_sparse_tile_map_with_budget(
                &meta.obj,
                tile_width,
                tile_height,
                open_budget,
            )?)
        } else {
            DicomGrid::Full
        };
        let encapsulated_frame_cache = PrivateCache::new(private_cache_budget.allocate_share());
        let decoded_frame_cache = PrivateCache::new(private_cache_budget.allocate_share());
        let native_pixel_data = if transfer_syntax.is_encapsulated() {
            if !matches!(meta.pixel_data, DicomPixelDataLocation::Encapsulated { .. }) {
                return Err(WsiError::invalid_slide(
                    &meta.path,
                    "encapsulated transfer syntax does not have encapsulated Pixel Data",
                ));
            }
            None
        } else {
            let DicomPixelDataLocation::Native {
                value_offset,
                value_len,
            } = meta.pixel_data
            else {
                return Err(WsiError::invalid_slide(
                    &meta.path,
                    "native transfer syntax does not have native Pixel Data",
                ));
            };
            let source_file = FileIdentity::open_verified(
                &meta.path,
                &meta.source_identity,
                "DICOM source changed while metadata was parsed",
            )?;
            Some(NativePixelData {
                source_file: PositionedFile::new(source_file),
                value_offset,
                value_len,
            })
        };
        Ok(Self {
            sop_instance_uid: meta.sop_instance_uid,
            transfer_syntax_uid: meta.transfer_syntax_uid,
            transfer_syntax,
            photometric_interpretation: meta.photometric_interpretation,
            samples_per_pixel: meta.samples_per_pixel,
            planar_configuration: meta.planar_configuration,
            bit_depth: meta.bit_depth,
            width,
            height,
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
            number_of_frames: meta.number_of_frames,
            grid,
            pixel_spacing: meta.pixel_spacing,
            objective_lens_power: meta.objective_lens_power,
            icc_profile,
            frame_store: DicomFrameStore {
                path: Arc::from(meta.path),
                source_len: meta.source_identity.length(),
                source_identity: meta.source_identity,
                location_file: OnceLock::new(),
                encoded_unit_bytes: open_budget.limits().encoded_unit_bytes(),
                native_pixel_data,
                encapsulated_frames: Mutex::new(None),
                compressed_frame_cache: Mutex::new(encapsulated_frame_cache),
            },
            decoded_frame_cache: Mutex::new(decoded_frame_cache),
        })
    }

    /// `DicomLevel` resolves `frame_index` and the clipped tile size for `req`.
    pub(super) fn read_tile(
        &self,
        req: &TileRequest,
        frame_index: u32,
        (width, height): (u32, u32),
    ) -> Result<CpuTile, WsiError> {
        let span = tracing::info_span!(
            "dicom_read_tile",
            reader = "wsi_rs",
            transfer_syntax = %self.transfer_syntax_uid,
        );
        let _guard = span.enter();
        let buffer =
            self.decode_frame_sample_buffer(frame_index, req.level.get(), req.col, req.row)?;
        crop_or_keep_sample_buffer_rgb(buffer, width, height)
    }

    /// Encapsulated frames match the bytes at `tile_location`. Codestreams omit
    /// the padding byte after odd lengths. RLE retains its header.
    /// Native samples are interleaved in host byte order with bits above
    /// `BitsStored` cleared. Their location describes the original layout.
    ///
    /// Edge frames keep their stored size. [`RawCompressedTile::tile_region`]
    /// marks the part inside the image. Words with fewer than 16 significant
    /// bits report `BitsStored` in [`RawCompressedTile::significant_bits`].
    /// RLE and compressed frames keep their high bits as stored.
    pub(super) fn read_raw_compressed_tile(
        &self,
        req: &TileRequest,
        frame_index: u32,
        (width, height): (u32, u32),
    ) -> Result<RawCompressedTile, WsiError> {
        let (level, col, row) = (req.level.get(), req.col, req.row);
        let compression = self
            .transfer_syntax
            .source_compression(&self.photometric_interpretation);
        let photometric_interpretation = raw_photometric_interpretation(
            self.samples_per_pixel,
            &self.photometric_interpretation,
        )?;
        let data = match self.transfer_syntax {
            DicomTransferSyntax::Native { .. } => {
                self.read_native_raw_frame(frame_index, level, col, row)?
            }
            DicomTransferSyntax::Jpeg(_)
            | DicomTransferSyntax::Jp2k { .. }
            | DicomTransferSyntax::JpegLs { .. } => {
                let bytes = self.extract_encapsulated_frame(frame_index, level, col, row, true)?;
                let codestream = encapsulated_frame_without_padding(&bytes);
                if matches!(self.transfer_syntax, DicomTransferSyntax::Jpeg(_)) {
                    self.validate_jpeg_frame(codestream)?;
                }
                codestream.to_vec()
            }
            DicomTransferSyntax::Rle => self
                .extract_encapsulated_frame(frame_index, level, col, row, true)?
                .as_ref()
                .clone(),
        };

        let mut builder = RawCompressedTile::builder(compression)
            .dimensions(self.tile_width, self.tile_height)
            .tile_region(PixelRect::new(0, 0, width, height))
            .bits_allocated(self.bit_depth.bits_allocated())
            .samples_per_pixel(self.samples_per_pixel)
            .photometric_interpretation(photometric_interpretation);
        if let Some(bits) = self.bit_depth.significant_bits() {
            builder = builder.significant_bits(bits);
        }
        Ok(builder.data(data).build()?)
    }

    pub(super) fn read_associated(&self, name: &str) -> Result<CpuTile, WsiError> {
        let buffer = self
            .decode_frame_sample_buffer(0, 0, 0, 0)
            .map_err(|err| match err {
                WsiError::TileRead { reason, .. } => {
                    WsiError::AssociatedImageNotFound(format!("{name}: {reason}"))
                }
                other => other,
            })?;
        crop_or_keep_sample_buffer_rgb(buffer, self.width, self.height)
    }

    /// `None` is a sparse gap. A full-grid position past the `u32` range returns
    /// `u32::MAX`, which every frame lookup rejects because frame counts are `u32`.
    pub(super) fn frame_index(&self, col: u32, row: u32) -> Option<u32> {
        match &self.grid {
            DicomGrid::Full => Some(
                row.checked_mul(self.tiles_across)
                    .and_then(|index| index.checked_add(col))
                    .unwrap_or(u32::MAX),
            ),
            DicomGrid::Sparse(map) => map.get(&(col, row)).copied(),
        }
    }

    pub(super) fn is_full_grid(&self) -> bool {
        matches!(self.grid, DicomGrid::Full)
    }

    pub(super) fn cached_decoded_frame(&self, frame_index: u32) -> Option<Arc<CpuTile>> {
        self.decoded_frame_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&frame_index)
            .cloned()
    }

    pub(super) fn cache_decoded_frame(&self, frame_index: u32, tile: Arc<CpuTile>) {
        let retained_bytes = u64::try_from(tile.data.byte_size()).unwrap_or(u64::MAX);
        self.decoded_frame_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(frame_index, tile, retained_bytes);
    }

    pub(super) fn should_cache_decoded_frames_for_batch(&self, batch_len: usize) -> bool {
        let entry_bytes = dicom_frame_cache_entry_bytes(
            self.tile_width,
            self.tile_height,
            self.samples_per_pixel,
            self.bit_depth,
        )
        .saturating_add(PRIVATE_CACHE_ENTRY_ACCOUNTING_FLOOR_BYTES);
        u64::try_from(batch_len)
            .unwrap_or(u64::MAX)
            .saturating_mul(entry_bytes)
            <= self
                .decoded_frame_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .capacity_bytes()
    }

    pub(super) fn source_encoding(&self) -> Result<SourceEncoding, WsiError> {
        let compression = self
            .transfer_syntax
            .source_compression(&self.photometric_interpretation);
        let decoded_bytes = self
            .checked_native_frame_bytes()
            .and_then(|frame_bytes| frame_bytes.checked_mul(u64::from(self.number_of_frames)))
            .ok_or_else(|| {
                WsiError::invalid_slide(
                    &self.frame_store.path,
                    "DICOM decoded image size overflows u64",
                )
            })?;
        let mut encoding = SourceEncoding::new(compression)
            .with_sizes(decoded_bytes, self.source_encoded_bytes()?);
        encoding.lossy = self.transfer_syntax.is_lossy();
        Ok(encoding)
    }
}

pub(super) fn dicom_frame_cache_entry_bytes(
    tile_width: u32,
    tile_height: u32,
    samples_per_pixel: u16,
    bit_depth: DicomBitDepth,
) -> u64 {
    let pixels = u64::from(tile_width).saturating_mul(u64::from(tile_height));
    match bit_depth {
        // Monochrome expands to RGB8, so this estimate can be low.
        DicomBitDepth::Eight => pixels
            .saturating_mul(u64::from(samples_per_pixel))
            .saturating_mul(2),
        // Decoded 16-bit-word frames, monochrome included, are always RGB16.
        DicomBitDepth::Uint16 { .. } => pixels.saturating_mul(3 * 2),
    }
}
