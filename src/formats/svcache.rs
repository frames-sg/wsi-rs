mod build;
mod paths;
mod reader;
mod storage;

#[cfg(test)]
mod tests;

pub use build::{
    build_svcache, build_svcache_tile_payloads_merge, build_svcache_tile_payloads_replace,
    build_svcache_tiles, build_svcache_tiles_replace,
};
#[cfg(test)]
pub(crate) use paths::resolve_open_path_with_policy;
pub(crate) use paths::resolve_open_path_with_policy_and_config;
pub use paths::{cache_dir_svcache_path, default_svcache_path, svcache_candidate_paths};
pub use storage::svcache_matches_source;

use crate::core::limits::{ensure_within, entry_bytes, reserved_map, reserved_vec};
use crate::core::positioned_file::PositionedFile;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::core::registry::{
    BackendOpenConfig, ConfiguredDatasetReader, ConfiguredFormatProbe, DatasetReader, FormatProbe,
    FormatRegistry, ManagedSlideReader, OpenBudget, ProbeConfidence, ProbeResult, Slide,
    SlideReader,
};
use crate::core::types::{
    AssociatedImage, AxesShape, ChannelInfo, ColorSpace, CpuTile, CpuTileData, CpuTileLayout,
    Dataset, DatasetId, IccProfileKey, IccProfileProvenance, Level, LevelIdx, PlaneIdx,
    PlaneSelection, RegionRequest, SampleType, Scene, SceneId, Series, SeriesId, SourceIccProfile,
    SourceIccProfileKey, TileLayout, TileRequest, TileViewRequest,
};
use crate::error::WsiError;
use crate::properties::Properties;

const MAGIC: &[u8; 8] = b"SVCACHE1";
const SCHEMA_VERSION: u32 = 6;
const PLANE_SCHEMA_VERSION: u32 = 5;
const LEGACY_SCHEMA_VERSION: u32 = 4;
const DEFAULT_TILE_SIZE: u32 = 256;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SvcachePolicy {
    #[default]
    Off,
    PreferFresh,
    RequireFresh,
}

impl SvcachePolicy {
    pub fn from_env_value(value: Option<&str>) -> Self {
        match value.unwrap_or("off").trim().to_ascii_lowercase().as_str() {
            "prefer" | "on" | "true" | "1" => Self::PreferFresh,
            "required" | "require" => Self::RequireFresh,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SvcacheMetadata {
    /// Exact serialized metadata identity populated after reading. It is not
    /// part of the format and therefore cannot recursively affect itself.
    #[serde(skip)]
    metadata_sha256: Option<[u8; 32]>,
    schema_version: u32,
    #[serde(default = "default_cache_complete")]
    complete: bool,
    source: SourceFingerprint,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_dependencies: Vec<SourceFingerprint>,
    properties: Vec<(String, String)>,
    scenes: Vec<SceneMeta>,
    associated: Vec<AssociatedMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    icc_profile_blobs: Vec<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    icc_profiles: Vec<IccProfileMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_icc_profiles: Vec<SourceIccProfileMeta>,
}

fn default_cache_complete() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SourceFingerprint {
    path: String,
    len: u64,
    modified_unix_nanos: Option<u128>,
    #[serde(alias = "sample_sha256")]
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SceneMeta {
    id: String,
    name: Option<String>,
    series: Vec<SeriesMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SeriesMeta {
    id: String,
    axes: AxesMeta,
    sample_type: SampleTypeMeta,
    channels: Vec<ChannelMeta>,
    levels: Vec<LevelMeta>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct AxesMeta {
    z: u32,
    c: u32,
    t: u32,
}

impl AxesMeta {
    /// Planes each level of the series stores, or `None` on overflow.
    fn plane_count(self) -> Option<u64> {
        u64::from(self.z)
            .checked_mul(u64::from(self.c))?
            .checked_mul(u64::from(self.t))
    }

    /// Position of `plane` among a level's planes, or `None` on overflow: z
    /// varies fastest, then c, then t.
    fn plane_index(self, plane: PlaneSelection) -> Option<u64> {
        u64::from(plane.t)
            .checked_mul(u64::from(self.c))?
            .checked_add(u64::from(plane.c))?
            .checked_mul(u64::from(self.z))?
            .checked_add(u64::from(plane.z))
    }

    /// Every plane, in `plane_index` order.
    fn planes(self) -> impl Iterator<Item = PlaneSelection> {
        (0..self.t).flat_map(move |t| {
            (0..self.c).flat_map(move |c| (0..self.z).map(move |z| PlaneSelection::new(z, c, t)))
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
enum SampleTypeMeta {
    Uint8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChannelMeta {
    name: Option<String>,
    color: Option<[u8; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    excitation_nm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emission_nm: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LevelMeta {
    dimensions: (u64, u64),
    downsample: f64,
    tile_width: u32,
    tile_height: u32,
    tiles_across: u64,
    tiles_down: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tiles: Vec<Option<TileMeta>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sparse_tiles: Vec<SparseTileMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SparseTileMeta {
    index: u64,
    tile: TileMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AssociatedMeta {
    name: String,
    dimensions: (u32, u32),
    tile: TileMeta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icc_profile_blob: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IccProfileMeta {
    scene: usize,
    series: usize,
    blob: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SourceIccProfileMeta {
    scene: usize,
    series: usize,
    optical_path: Option<usize>,
    channel: Option<usize>,
    blob: usize,
    provenance: IccProfileProvenanceMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum IccProfileProvenanceMeta {
    TiffTag {
        ifd_id: u64,
        tag: u16,
    },
    DicomOpticalPath {
        sop_instance_uid: String,
        optical_path_identifier: Option<String>,
    },
    ReaderMetadata {
        source: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TileMeta {
    payload_offset: u64,
    payload_len: u64,
    decoded_len: usize,
    width: u32,
    height: u32,
    channels: u16,
    color_space: ColorSpaceMeta,
    codec: PayloadCodec,
    sha256: String,
}

fn invalid_svcache(path: &Path, message: impl Into<String>) -> WsiError {
    WsiError::invalid_slide(path, message)
}

/// A tile payload's checksum as its metadata records it: lowercase SHA-256
/// hex.
fn payload_sha256(encoded: &[u8]) -> String {
    format!("{:x}", Sha256::digest(encoded))
}

impl SvcacheMetadata {
    /// The level a tile request names and the tile's index among every plane
    /// of that level, or the error for the request's first bad part.
    fn tile_slot(&self, req: &TileRequest) -> Result<(&LevelMeta, u64), WsiError> {
        let scene = self
            .scenes
            .get(req.scene.get())
            .ok_or(WsiError::SceneOutOfRange {
                index: req.scene.get(),
                count: self.scenes.len(),
            })?;
        let series = scene
            .series
            .get(req.series.get())
            .ok_or(WsiError::SeriesOutOfRange {
                index: req.series.get(),
                count: scene.series.len(),
            })?;
        let level =
            series
                .levels
                .get(req.level.get() as usize)
                .ok_or(WsiError::LevelOutOfRange {
                    level: req.level.get(),
                    count: u32::try_from(series.levels.len()).unwrap_or(u32::MAX),
                })?;
        let plane = req.plane.get();
        let axes = series.axes;
        AxesShape::from(axes).validate_plane(plane)?;
        let tile = level.tile_index(req.col, req.row, req.level.get())?;
        let tiles_per_plane = level
            .tiles_per_plane()
            .ok_or_else(|| WsiError::UnsupportedFormat("svcache tile count overflow".into()))?;
        let plane_index = axes
            .plane_index(plane)
            .ok_or_else(|| WsiError::UnsupportedFormat("svcache plane index overflow".into()))?;
        let index = plane_index
            .checked_mul(tiles_per_plane)
            .and_then(|base| base.checked_add(tile))
            .ok_or_else(|| WsiError::UnsupportedFormat("svcache tile index overflow".into()))?;
        Ok((level, index))
    }
}

impl LevelMeta {
    /// Tiles in one plane of the level, or `None` on overflow.
    fn tiles_per_plane(&self) -> Option<u64> {
        self.tiles_across.checked_mul(self.tiles_down)
    }

    /// Tiles the level stores over every plane of `axes`, or `None` on
    /// overflow.
    fn tile_count(&self, axes: AxesMeta) -> Option<u64> {
        self.tiles_per_plane()?
            .checked_mul(u64::from(axes.z))?
            .checked_mul(u64::from(axes.c))?
            .checked_mul(u64::from(axes.t))
    }

    /// Row-major index of the tile at `col`, `row`. `level` only labels the
    /// error.
    fn tile_index(&self, col: i64, row: i64, level: u32) -> Result<u64, WsiError> {
        let error = |reason: &str| WsiError::TileRead {
            col,
            row,
            level,
            reason: reason.into(),
        };
        let (Ok(col_index), Ok(row_index)) = (u64::try_from(col), u64::try_from(row)) else {
            return Err(error("negative .svcache tile coordinate"));
        };
        if col_index >= self.tiles_across || row_index >= self.tiles_down {
            return Err(error(".svcache tile coordinate out of range"));
        }
        row_index
            .checked_mul(self.tiles_across)
            .and_then(|base| base.checked_add(col_index))
            .ok_or_else(|| error(".svcache tile index overflow"))
    }

    /// Whether `other` cuts the same dimensions into the same tiles.
    fn has_tile_grid_of(&self, other: &Self) -> bool {
        self.dimensions == other.dimensions
            && (self.tile_width, self.tile_height) == (other.tile_width, other.tile_height)
            && (self.tiles_across, self.tiles_down) == (other.tiles_across, other.tiles_down)
    }

    /// Every stored tile with its index, dense or sparse.
    fn populated_tiles(&self) -> impl Iterator<Item = (u64, &TileMeta)> {
        let dense = self.tiles.iter().enumerate().filter_map(|(index, tile)| {
            Some((u64::try_from(index).unwrap_or(u64::MAX), tile.as_ref()?))
        });
        let sparse = self
            .sparse_tiles
            .iter()
            .map(|entry| (entry.index, &entry.tile));
        dense.chain(sparse)
    }

    fn tile_meta_for_index(&self, index: u64) -> Option<&TileMeta> {
        if !self.tiles.is_empty() {
            return usize::try_from(index)
                .ok()
                .and_then(|idx| self.tiles.get(idx))
                .and_then(Option::as_ref);
        }
        self.sparse_tiles
            .binary_search_by_key(&index, |entry| entry.index)
            .ok()
            .map(|idx| &self.sparse_tiles[idx].tile)
    }

    fn insert_tile_for_index(&mut self, index: u64, tile: TileMeta) {
        if !self.tiles.is_empty() {
            if let Ok(idx) = usize::try_from(index) {
                if let Some(slot) = self.tiles.get_mut(idx) {
                    *slot = Some(tile);
                }
            }
            return;
        }

        match self
            .sparse_tiles
            .binary_search_by_key(&index, |entry| entry.index)
        {
            Ok(idx) => self.sparse_tiles[idx].tile = tile,
            Err(idx) => self
                .sparse_tiles
                .insert(idx, SparseTileMeta { index, tile }),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum PayloadCodec {
    Zstd,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum ColorSpaceMeta {
    Rgb,
    Rgba,
    Grayscale,
}

pub(crate) struct SvcacheBackend;

pub(crate) struct SvcacheReader {
    /// The cache file, which errors about its contents name.
    path: PathBuf,
    file: PositionedFile,
    payload_start: u64,
    metadata: SvcacheMetadata,
    dataset: Dataset,
    associated_index: HashMap<String, usize>,
    encoded_unit_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SvcacheTileSelection {
    pub scene: SceneId,
    pub series: SeriesId,
    pub level: LevelIdx,
    pub plane: PlaneIdx,
    pub col: i64,
    pub row: i64,
}

impl SvcacheTileSelection {
    pub fn new(
        scene: impl Into<SceneId>,
        series: impl Into<SeriesId>,
        level: impl Into<LevelIdx>,
        col: i64,
        row: i64,
    ) -> Self {
        Self {
            scene: scene.into(),
            series: series.into(),
            level: level.into(),
            plane: PlaneIdx::default(),
            col,
            row,
        }
    }

    pub fn with_plane(mut self, plane: impl Into<PlaneIdx>) -> Self {
        self.plane = plane.into();
        self
    }
}
