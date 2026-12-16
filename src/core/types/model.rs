use std::{error::Error, fmt};

use super::*;

// ── Dataset hierarchy ──────────────────────────────────────────────

/// A whole-slide image file (or set of files for DICOM).
#[derive(Debug)]
#[non_exhaustive]
pub struct Dataset {
    pub id: DatasetId,
    pub scenes: Vec<Scene>,
    pub associated_images: HashMap<String, AssociatedImage>,
    pub properties: Properties,
    pub icc_profiles: HashMap<IccProfileKey, Vec<u8>>,
    /// Source ICC profiles with provenance and optional source-specific
    /// refinements.
    pub source_icc_profiles: Vec<SourceIccProfile>,
}

impl Dataset {
    pub fn new(id: DatasetId, scenes: Vec<Scene>) -> Self {
        Self {
            id,
            scenes,
            associated_images: HashMap::new(),
            properties: Properties::new(),
            icc_profiles: HashMap::new(),
            source_icc_profiles: Vec::new(),
        }
    }

    pub(crate) fn level(
        &self,
        scene: SceneId,
        series: SeriesId,
        level: LevelIdx,
    ) -> Result<(&Scene, &Series, &Level), WsiError> {
        let scene_ref = self
            .scenes
            .get(scene.get())
            .ok_or(WsiError::SceneOutOfRange {
                index: scene.get(),
                count: self.scenes.len(),
            })?;
        let series_ref = scene_ref
            .series
            .get(series.get())
            .ok_or(WsiError::SeriesOutOfRange {
                index: series.get(),
                count: scene_ref.series.len(),
            })?;
        let level_ref =
            series_ref
                .levels
                .get(level.get() as usize)
                .ok_or(WsiError::LevelOutOfRange {
                    level: level.get(),
                    count: u32::try_from(series_ref.levels.len()).unwrap_or(u32::MAX),
                })?;
        Ok((scene_ref, series_ref, level_ref))
    }

    /// The level that `scene`, `series` and `level` name, or `None` where
    /// [`Self::level`] would fail.
    pub(crate) fn find_level(
        &self,
        scene: SceneId,
        series: SeriesId,
        level: LevelIdx,
    ) -> Option<&Level> {
        self.scenes
            .get(scene.get())?
            .series
            .get(series.get())?
            .levels
            .get(level.get() as usize)
    }

    pub fn with_associated_images(
        mut self,
        associated_images: HashMap<String, AssociatedImage>,
    ) -> Self {
        self.associated_images = associated_images;
        self
    }

    pub fn with_properties(mut self, properties: Properties) -> Self {
        self.properties = properties;
        self
    }

    pub fn with_icc_profiles(mut self, icc_profiles: HashMap<IccProfileKey, Vec<u8>>) -> Self {
        self.icc_profiles = icc_profiles;
        self
    }

    /// Adds a source ICC profile and keeps legacy ICC metadata in sync.
    ///
    /// Profiles with no `optical_path` and no `channel` are unqualified
    /// scene/series profiles, so their bytes are also written to
    /// [`Dataset::icc_profiles`]. Qualified profiles are appended only to
    /// [`Dataset::source_icc_profiles`].
    ///
    /// If an unqualified profile would overwrite different existing legacy
    /// bytes for the same typed [`IccProfileKey`], this returns
    /// [`SourceIccProfileConflict`] and leaves both ICC collections unchanged.
    /// Identical unqualified bytes are accepted because they do not create
    /// legacy-map ambiguity.
    pub fn push_source_icc_profile(
        &mut self,
        profile: SourceIccProfile,
    ) -> Result<(), SourceIccProfileConflict> {
        if profile.key.optical_path.is_none() && profile.key.channel.is_none() {
            let legacy_key = IccProfileKey::new(profile.key.scene, profile.key.series);
            if let Some(existing_bytes) = self.icc_profiles.get(&legacy_key) {
                if existing_bytes != &profile.bytes {
                    return Err(SourceIccProfileConflict {
                        scene: profile.key.scene,
                        series: profile.key.series,
                    });
                }
            }
            self.icc_profiles.insert(legacy_key, profile.bytes.clone());
        }
        self.source_icc_profiles.push(profile);
        Ok(())
    }

    /// Iterates over source ICC profiles for a normalized scene/series pair.
    ///
    /// Matching is limited to the `scene` and `series` fields. Optional
    /// `optical_path` and `channel` refinements remain available on each
    /// returned [`SourceIccProfile`].
    pub fn source_icc_profiles_for_series(
        &self,
        scene: impl Into<SceneId>,
        series: impl Into<SeriesId>,
    ) -> impl Iterator<Item = &SourceIccProfile> {
        let scene = scene.into();
        let series = series.into();
        self.source_icc_profiles
            .iter()
            .filter(move |profile| profile.key.scene == scene && profile.key.series == series)
    }
}

/// Identifies the scene and series an ICC profile applies to.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub struct IccProfileKey {
    pub scene: SceneId,
    pub series: SeriesId,
}

impl IccProfileKey {
    pub const fn new(scene: SceneId, series: SeriesId) -> Self {
        Self { scene, series }
    }
}

/// Normalized dataset location for an ICC profile found in source metadata.
///
/// `scene` and `series` identify the normalized dataset hierarchy.
/// `optical_path` and `channel` are optional numeric refinements for source
/// profiles that apply below the scene/series level. DICOM optical path string
/// identifiers are stored in [`IccProfileProvenance::DicomOpticalPath`], not in
/// this key.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub struct SourceIccProfileKey {
    /// Normalized scene index.
    pub scene: SceneId,
    /// Normalized series index within `scene`.
    pub series: SeriesId,
    /// Optional zero-based normalized optical path refinement.
    pub optical_path: Option<usize>,
    /// Optional zero-based normalized channel refinement.
    pub channel: Option<usize>,
}

impl SourceIccProfileKey {
    #[must_use]
    pub const fn new(scene: SceneId, series: SeriesId) -> Self {
        Self {
            scene,
            series,
            optical_path: None,
            channel: None,
        }
    }

    #[must_use]
    pub const fn with_optical_path(mut self, optical_path: usize) -> Self {
        self.optical_path = Some(optical_path);
        self
    }

    #[must_use]
    pub const fn with_channel(mut self, channel: usize) -> Self {
        self.channel = Some(channel);
        self
    }
}

/// Source ICC profile bytes plus the normalized key and extraction provenance.
///
/// Use [`SourceIccProfileKey`] for dataset indices and numeric refinements.
/// Source string identifiers, such as DICOM optical path identifiers, are kept
/// in [`IccProfileProvenance`].
#[derive(Debug, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub struct SourceIccProfile {
    /// Normalized dataset key for this ICC profile.
    pub key: SourceIccProfileKey,
    /// Raw ICC profile bytes from the source metadata.
    pub bytes: Vec<u8>,
    /// Where this profile was found.
    pub provenance: IccProfileProvenance,
}

impl SourceIccProfile {
    #[must_use]
    pub fn new(key: SourceIccProfileKey, bytes: Vec<u8>, provenance: IccProfileProvenance) -> Self {
        Self {
            key,
            bytes,
            provenance,
        }
    }
}

/// Provenance for ICC profile bytes extracted from source metadata.
#[derive(Debug, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub enum IccProfileProvenance {
    /// ICC profile found in a TIFF tag.
    TiffTag {
        /// Normalized TIFF IFD identifier used by the TIFF parser.
        ifd_id: u64,
        /// TIFF tag number that carried the ICC bytes.
        tag: u16,
    },
    /// ICC profile found in DICOM optical path metadata.
    DicomOpticalPath {
        /// SOP Instance UID for the DICOM instance that carried the metadata.
        sop_instance_uid: String,
        /// Source DICOM optical path string identifier, when present.
        optical_path_identifier: Option<String>,
    },
    /// ICC profile reported by reader-level metadata outside a typed container.
    ReaderMetadata {
        /// Reader-specific source description.
        source: String,
    },
}

/// Conflict returned when a source ICC profile would make the legacy map
/// ambiguous.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub struct SourceIccProfileConflict {
    /// Normalized scene index.
    pub scene: SceneId,
    /// Normalized series index within `scene`.
    pub series: SeriesId,
}

impl fmt::Display for SourceIccProfileConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "conflicting source ICC profiles for scene {} series {}",
            self.scene.get(),
            self.series.get()
        )
    }
}

impl Error for SourceIccProfileConflict {}

/// A distinct scan region within a dataset.
#[derive(Debug)]
#[non_exhaustive]
pub struct Scene {
    pub id: String,
    pub name: Option<String>,
    pub series: Vec<Series>,
}

impl Scene {
    pub fn new(id: impl Into<String>, series: Vec<Series>) -> Self {
        Self {
            id: id.into(),
            name: None,
            series,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }
}

/// A coherent image pyramid sharing the same axes and sample type.
#[derive(Debug)]
#[non_exhaustive]
pub struct Series {
    pub id: String,
    pub axes: AxesShape,
    pub levels: Vec<Level>,
    pub sample_type: SampleType,
    pub channels: Vec<ChannelInfo>,
}

impl Series {
    pub fn new(
        id: impl Into<String>,
        axes: AxesShape,
        levels: Vec<Level>,
        sample_type: SampleType,
        channels: Vec<ChannelInfo>,
    ) -> Self {
        Self {
            id: id.into(),
            axes,
            levels,
            sample_type,
            channels,
        }
    }
}

/// Axis extents beyond x/y. Default is 2D (z=1, c=1, t=1).
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub struct AxesShape {
    pub z: u32,
    pub c: u32,
    pub t: u32,
}

impl AxesShape {
    pub const fn new(z: u32, c: u32, t: u32) -> Self {
        Self { z, c, t }
    }

    pub(crate) fn validate_plane(self, plane: PlaneSelection) -> Result<(), WsiError> {
        for (axis, value, extent) in [
            ("z", plane.z, self.z),
            ("c", plane.c, self.c),
            ("t", plane.t, self.t),
        ] {
            if value >= extent {
                return Err(WsiError::PlaneOutOfRange {
                    axis: axis.into(),
                    value,
                    max: extent.saturating_sub(1),
                });
            }
        }
        Ok(())
    }
}

impl Default for AxesShape {
    fn default() -> Self {
        Self { z: 1, c: 1, t: 1 }
    }
}

/// One resolution level in a pyramid.
#[derive(Debug)]
#[non_exhaustive]
pub struct Level {
    pub dimensions: (u64, u64),
    pub downsample: f64,
    pub tile_layout: TileLayout,
}

impl Level {
    pub fn new(dimensions: (u64, u64), downsample: f64, tile_layout: TileLayout) -> Self {
        Self {
            dimensions,
            downsample,
            tile_layout,
        }
    }

    /// Tile (`req.col`, `req.row`) of this level's regular grid, or `None`
    /// when the level has another layout. A tile outside the grid is a
    /// `TileRead` error.
    pub(crate) fn regular_tile(&self, req: &TileRequest) -> Result<Option<RegularTile>, WsiError> {
        let TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } = self.tile_layout
        else {
            return Ok(None);
        };
        let (col, row) = checked_grid_tile(req, tiles_across, tiles_down)?;
        let x = col.saturating_mul(u64::from(tile_width));
        let y = row.saturating_mul(u64::from(tile_height));
        // Each extent is capped by its u32 tile dimension.
        let width = self
            .dimensions
            .0
            .saturating_sub(x)
            .min(u64::from(tile_width)) as u32;
        let height = self
            .dimensions
            .1
            .saturating_sub(y)
            .min(u64::from(tile_height)) as u32;
        Ok(Some(RegularTile {
            x,
            y,
            width,
            height,
            tile_width,
            tile_height,
        }))
    }

    /// The native tile that display request `req` names when its tile size
    /// and position match one tile of this level's regular grid exactly.
    pub(crate) fn native_display_tile(
        &self,
        req: &TileViewRequest,
    ) -> Result<TileRequest, NativeDisplayMismatch> {
        let TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } = self.tile_layout
        else {
            return Err(NativeDisplayMismatch::NotRegular);
        };
        if (req.tile_width, req.tile_height) != (tile_width, tile_height) {
            return Err(NativeDisplayMismatch::TileSize {
                native: (tile_width, tile_height),
            });
        }
        let in_grid = u64::try_from(req.col).is_ok_and(|col| col < tiles_across)
            && u64::try_from(req.row).is_ok_and(|row| row < tiles_down);
        if !in_grid {
            return Err(NativeDisplayMismatch::OutsideGrid);
        }
        Ok(req.source_tile())
    }
}

/// Why a display request is not exactly one native tile of its level.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum NativeDisplayMismatch {
    /// The level has no regular native grid.
    NotRegular,
    /// The display tile size differs from the native tile size.
    TileSize { native: (u32, u32) },
    /// The tile lies outside the native grid.
    OutsideGrid,
}

/// One tile of a regular grid in level pixels; `width` and `height` are
/// clipped to the level edge.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct RegularTile {
    pub(crate) x: u64,
    pub(crate) y: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) tile_width: u32,
    pub(crate) tile_height: u32,
}

/// The column and row of `req` when they lie in a `tiles_across` by
/// `tiles_down` grid, otherwise a `TileRead` error.
pub(crate) fn checked_grid_tile(
    req: &TileRequest,
    tiles_across: u64,
    tiles_down: u64,
) -> Result<(u64, u64), WsiError> {
    match (u64::try_from(req.col), u64::try_from(req.row)) {
        (Ok(col), Ok(row)) if col < tiles_across && row < tiles_down => Ok((col, row)),
        _ => Err(WsiError::tile_read(
            req,
            format!(
                "tile ({},{}) out of range ({tiles_across}x{tiles_down})",
                req.col, req.row
            ),
        )),
    }
}

/// Whether a pyramid level is backed by source pixels or generated by the reader.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum LevelSourceKind {
    /// The level has pixel data backed directly by the source dataset.
    Physical,
    /// The level is synthesized by downsampling another level.
    SyntheticDownsample,
}
// ── Channel / Associated image metadata ────────────────────────────

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ChannelInfo {
    pub name: Option<String>,
    pub color: Option<[u8; 3]>,
    pub excitation_nm: Option<f64>,
    pub emission_nm: Option<f64>,
}

impl ChannelInfo {
    pub fn new() -> Self {
        Self {
            name: None,
            color: None,
            excitation_nm: None,
            emission_nm: None,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn with_color(mut self, color: [u8; 3]) -> Self {
        self.color = Some(color);
        self
    }

    pub fn with_excitation_nm(mut self, excitation_nm: f64) -> Self {
        self.excitation_nm = Some(excitation_nm);
        self
    }

    pub fn with_emission_nm(mut self, emission_nm: f64) -> Self {
        self.emission_nm = Some(emission_nm);
        self
    }
}

impl Default for ChannelInfo {
    fn default() -> Self {
        Self::new()
    }
}

/// Metadata for an associated image (label, macro, thumbnail).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AssociatedImage {
    pub dimensions: (u32, u32),
    pub sample_type: SampleType,
    pub channels: u16,
    /// Raw ICC profile bytes attached to this associated image, when present.
    pub icc_profile: Vec<u8>,
}

impl AssociatedImage {
    pub const fn new(dimensions: (u32, u32), sample_type: SampleType, channels: u16) -> Self {
        Self {
            dimensions,
            sample_type,
            channels,
            icc_profile: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_icc_profile(mut self, icc_profile: Vec<u8>) -> Self {
        self.icc_profile = icc_profile;
        self
    }

    #[must_use]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        (!self.icc_profile.is_empty()).then_some(self.icc_profile.as_slice())
    }

    /// Decoded size of the whole image in bytes.
    #[must_use]
    pub fn decoded_bytes(&self) -> Option<u64> {
        u64::from(self.dimensions.0)
            .checked_mul(u64::from(self.dimensions.1))?
            .checked_mul(u64::from(self.channels))?
            .checked_mul(self.sample_type.byte_size() as u64)
    }
}

// ── Identity / Compression ─────────────────────────────────────────

/// Unique identity for cache keying. 128-bit to avoid truncation collisions.
#[derive(Clone, Copy, Hash, Eq, PartialEq, Debug)]
#[non_exhaustive]
pub struct DatasetId(pub(crate) u128);

impl DatasetId {
    pub const fn new(value: u128) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u128 {
        self.0
    }
}

/// Stable index into `Dataset::scenes`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub struct SceneId(pub(crate) usize);

impl SceneId {
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    pub const fn get(self) -> usize {
        self.0
    }
}

impl From<usize> for SceneId {
    fn from(index: usize) -> Self {
        Self::new(index)
    }
}

/// Stable index into `Scene::series`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub struct SeriesId(pub(crate) usize);

impl SeriesId {
    pub const fn new(index: usize) -> Self {
        Self(index)
    }

    pub const fn get(self) -> usize {
        self.0
    }
}

impl From<usize> for SeriesId {
    fn from(index: usize) -> Self {
        Self::new(index)
    }
}

/// Stable index into `Series::levels`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub struct LevelIdx(pub(crate) u32);

impl LevelIdx {
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

impl From<u32> for LevelIdx {
    fn from(index: u32) -> Self {
        Self::new(index)
    }
}

/// Plane index for multi-dimensional axes (z/c/t).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Default)]
#[non_exhaustive]
pub struct PlaneIdx(pub(crate) PlaneSelection);

impl PlaneIdx {
    pub const fn new(plane: PlaneSelection) -> Self {
        Self(plane)
    }

    pub const fn get(self) -> PlaneSelection {
        self.0
    }
}

impl From<PlaneSelection> for PlaneIdx {
    fn from(plane: PlaneSelection) -> Self {
        Self::new(plane)
    }
}

/// Compression codec for source pixel data.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum Compression {
    None,
    Lzw,
    Deflate,
    Zstd,
    /// TIFF PackBits run-length coding (compression 32773).
    PackBits,
    Jpeg,
    Jp2kYcbcr,
    Jp2kRgb,
    JpegLs,
    /// DICOM run-length encoding (lossless).
    Rle,
    JpegXr,
    /// A complete PNG file.
    Png,
    /// A complete BMP file.
    Bmp,
    Other(u16),
}

/// How an image's pixels are stored in the source file.
///
/// Readers report it without decoding pixels, so callers can record
/// compression history for pixels that are decoded and re-encoded. Byte
/// totals may describe a bounded sample of a large level rather than every
/// stored unit; their ratio estimates the source compression ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourceEncoding {
    /// Codec that stored the pixels.
    pub compression: Compression,
    /// Decoded bytes of the measured units, when stored sizes are known.
    pub decoded_bytes: Option<u64>,
    /// Stored bytes of the same units.
    pub encoded_bytes: Option<u64>,
    /// Whether this encoding discarded information, when established from
    /// authoritative metadata or the codestream. `None` means unknown.
    /// This describes the current encoding, not any earlier lossy generations.
    pub lossy: Option<bool>,
}

impl SourceEncoding {
    /// An encoding whose stored sizes are unknown.
    pub const fn new(compression: Compression) -> Self {
        Self {
            compression,
            decoded_bytes: None,
            encoded_bytes: None,
            lossy: None,
        }
    }

    /// Records the decoded and stored byte totals of the measured units.
    #[must_use]
    pub const fn with_sizes(mut self, decoded_bytes: u64, encoded_bytes: u64) -> Self {
        self.decoded_bytes = Some(decoded_bytes);
        self.encoded_bytes = Some(encoded_bytes);
        self
    }

    /// Records whether this encoding is lossy.
    #[must_use]
    pub const fn with_lossy(mut self, lossy: bool) -> Self {
        self.lossy = Some(lossy);
        self
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum TileCodecKind {
    Jpeg,
    Jp2k,
    Htj2k,
    #[default]
    Other,
}

impl TileCodecKind {
    pub fn from_compression(compression: Compression) -> Self {
        match compression {
            Compression::Jpeg => Self::Jpeg,
            Compression::Jp2kRgb | Compression::Jp2kYcbcr => Self::Jp2k,
            _ => Self::Other,
        }
    }
}

/// Photometric interpretation for an encoded tile payload.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum EncodedTilePhotometricInterpretation {
    /// Grayscale with the minimum sample value displayed as white (DICOM
    /// `MONOCHROME1`, TIFF `MinIsWhite`).
    Monochrome1,
    Monochrome2,
    Rgb,
    YbrFull422,
}

/// Raw compressed tile bytes that can be copied into another container without
/// decoding pixels.
#[derive(Debug, Clone, Eq, PartialEq)]
#[non_exhaustive]
pub struct RawCompressedTile {
    compression: Compression,
    width: u32,
    height: u32,
    bits_allocated: u16,
    significant_bits: Option<u16>,
    samples_per_pixel: u16,
    photometric_interpretation: EncodedTilePhotometricInterpretation,
    tile_region: Option<PixelRect>,
    data: RawCompressedTileData,
}

#[derive(Debug, Clone)]
enum RawCompressedTileData {
    Owned(Vec<u8>),
    Shared(Arc<[u8]>),
}

impl RawCompressedTileData {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(data) => data,
            Self::Shared(data) => data,
        }
    }

    fn into_vec(self) -> Vec<u8> {
        match self {
            Self::Owned(data) => data,
            Self::Shared(data) => data.as_ref().to_vec(),
        }
    }
}

impl PartialEq for RawCompressedTileData {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for RawCompressedTileData {}

impl RawCompressedTile {
    pub fn builder(compression: Compression) -> RawCompressedTileBuilder {
        RawCompressedTileBuilder {
            compression,
            dimensions: None,
            bits_allocated: None,
            significant_bits: None,
            samples_per_pixel: None,
            photometric_interpretation: None,
            tile_region: None,
            data: None,
        }
    }

    pub fn compression(&self) -> Compression {
        self.compression
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn bits_allocated(&self) -> u16 {
        self.bits_allocated
    }

    /// The low bits of each `bits_allocated` sample that carry it, when
    /// fewer (DICOM `BitsStored` 12 in 16-bit words); the high bits must be
    /// ignored.
    pub fn significant_bits(&self) -> Option<u16> {
        self.significant_bits
    }

    pub fn samples_per_pixel(&self) -> u16 {
        self.samples_per_pixel
    }

    pub fn photometric_interpretation(&self) -> EncodedTilePhotometricInterpretation {
        self.photometric_interpretation
    }

    /// The requested tile inside the encoded image. It is the whole image
    /// unless the tile is part of a larger stored image: a tile cut
    /// losslessly from a larger JPEG whose MCU grid does not start at the
    /// tile origin (the image then starts at the previous MCU boundary), or
    /// a whole stored JPEG 2000, JPEG XR or JPEG image returned unchanged,
    /// such as a JPEG too large to crop within
    /// [`crate::SlideLimits::lossless_crop_bytes`]. This rectangle locates
    /// the tile in it.
    pub fn tile_region(&self) -> PixelRect {
        self.tile_region
            .unwrap_or(PixelRect::new(0, 0, self.width, self.height))
    }

    pub fn data(&self) -> &[u8] {
        self.data.as_slice()
    }

    pub fn into_data(self) -> Vec<u8> {
        self.data.into_vec()
    }
}

impl RawCompressedTile {
    /// `tile`'s exact samples as an uncompressed raw tile, when they are
    /// interleaved 8-bit RGB; otherwise `Unsupported` with `reason`.
    pub(crate) fn from_rgb8_samples(
        tile: CpuTile,
        reason: &str,
    ) -> Result<Self, crate::error::WsiError> {
        let (width, height) = (tile.width, tile.height);
        let (3, CpuTileLayout::Interleaved, CpuTileData::U8(samples)) =
            (tile.channels, tile.layout, tile.data)
        else {
            return Err(crate::error::WsiError::Unsupported {
                reason: reason.into(),
            });
        };
        Ok(Self::builder(Compression::None)
            .dimensions(width, height)
            .bits_allocated(8)
            .samples_per_pixel(3)
            .photometric_interpretation(EncodedTilePhotometricInterpretation::Rgb)
            .data(std::sync::Arc::unwrap_or_clone(samples))
            .build()?)
    }
}

/// Builder for [`RawCompressedTile`] that names payload metadata fields.
#[derive(Debug, Clone)]
#[must_use]
pub struct RawCompressedTileBuilder {
    compression: Compression,
    dimensions: Option<(u32, u32)>,
    bits_allocated: Option<u16>,
    significant_bits: Option<u16>,
    samples_per_pixel: Option<u16>,
    photometric_interpretation: Option<EncodedTilePhotometricInterpretation>,
    tile_region: Option<PixelRect>,
    data: Option<RawCompressedTileData>,
}

impl RawCompressedTileBuilder {
    pub fn dimensions(mut self, width: u32, height: u32) -> Self {
        self.dimensions = Some((width, height));
        self
    }

    pub fn bits_allocated(mut self, bits_allocated: u16) -> Self {
        self.bits_allocated = Some(bits_allocated);
        self
    }

    /// See [`RawCompressedTile::significant_bits`].
    pub fn significant_bits(mut self, bits: u16) -> Self {
        self.significant_bits = Some(bits);
        self
    }

    pub fn samples_per_pixel(mut self, samples_per_pixel: u16) -> Self {
        self.samples_per_pixel = Some(samples_per_pixel);
        self
    }

    pub fn photometric_interpretation(
        mut self,
        photometric_interpretation: EncodedTilePhotometricInterpretation,
    ) -> Self {
        self.photometric_interpretation = Some(photometric_interpretation);
        self
    }

    /// Locates the requested tile inside a larger encoded image; see
    /// [`RawCompressedTile::tile_region`].
    pub fn tile_region(mut self, region: PixelRect) -> Self {
        self.tile_region = Some(region);
        self
    }

    pub fn data(mut self, data: Vec<u8>) -> Self {
        self.data = Some(RawCompressedTileData::Owned(data));
        self
    }

    /// Uses immutable encoded bytes already shared by the source reader.
    pub(crate) fn shared_data(mut self, data: Arc<[u8]>) -> Self {
        self.data = Some(RawCompressedTileData::Shared(data));
        self
    }

    pub fn build(self) -> Result<RawCompressedTile, RawCompressedTileBuildError> {
        let (width, height) = self
            .dimensions
            .ok_or(RawCompressedTileBuildError::MissingDimensions)?;
        let bits_allocated = self
            .bits_allocated
            .ok_or(RawCompressedTileBuildError::MissingBitsAllocated)?;
        let samples_per_pixel = self
            .samples_per_pixel
            .ok_or(RawCompressedTileBuildError::MissingSamplesPerPixel)?;
        let photometric_interpretation = self
            .photometric_interpretation
            .ok_or(RawCompressedTileBuildError::MissingPhotometricInterpretation)?;
        let data = self.data.ok_or(RawCompressedTileBuildError::MissingData)?;

        if width == 0 || height == 0 {
            return Err(RawCompressedTileBuildError::InvalidDimensions);
        }
        if bits_allocated == 0 {
            return Err(RawCompressedTileBuildError::InvalidBitsAllocated);
        }
        if samples_per_pixel == 0 {
            return Err(RawCompressedTileBuildError::InvalidSamplesPerPixel);
        }
        if data.as_slice().is_empty() {
            return Err(RawCompressedTileBuildError::EmptyData);
        }
        if self
            .tile_region
            .is_some_and(|region| !region.fits_within(width, height))
        {
            return Err(RawCompressedTileBuildError::InvalidTileRegion);
        }
        if self
            .significant_bits
            .is_some_and(|bits| bits == 0 || bits > bits_allocated)
        {
            return Err(RawCompressedTileBuildError::InvalidSignificantBits);
        }

        Ok(RawCompressedTile {
            compression: self.compression,
            width,
            height,
            bits_allocated,
            significant_bits: self.significant_bits,
            samples_per_pixel,
            photometric_interpretation,
            tile_region: self.tile_region,
            data,
        })
    }
}

/// Error returned by [`RawCompressedTileBuilder`] when required metadata is missing.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum RawCompressedTileBuildError {
    MissingDimensions,
    MissingBitsAllocated,
    MissingSamplesPerPixel,
    MissingPhotometricInterpretation,
    MissingData,
    InvalidDimensions,
    InvalidBitsAllocated,
    InvalidSamplesPerPixel,
    EmptyData,
    InvalidTileRegion,
    InvalidSignificantBits,
}

impl fmt::Display for RawCompressedTileBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::MissingDimensions => "raw compressed tile dimensions are required",
            Self::MissingBitsAllocated => "raw compressed tile bit depth is required",
            Self::MissingSamplesPerPixel => "raw compressed tile sample count is required",
            Self::MissingPhotometricInterpretation => {
                "raw compressed tile photometric interpretation is required"
            }
            Self::MissingData => "raw compressed tile payload data is required",
            Self::InvalidDimensions => "raw compressed tile dimensions must be positive",
            Self::InvalidBitsAllocated => "raw compressed tile bit depth must be positive",
            Self::InvalidSamplesPerPixel => "raw compressed tile sample count must be positive",
            Self::EmptyData => "raw compressed tile payload data must not be empty",
            Self::InvalidTileRegion => {
                "raw compressed tile region must be non-empty and inside the encoded image"
            }
            Self::InvalidSignificantBits => {
                "raw compressed tile significant bits must be between 1 and the bit depth"
            }
        };
        f.write_str(message)
    }
}

impl Error for RawCompressedTileBuildError {}

impl From<RawCompressedTileBuildError> for WsiError {
    fn from(err: RawCompressedTileBuildError) -> Self {
        WsiError::Unsupported {
            reason: format!("invalid raw compressed tile metadata: {err}"),
        }
    }
}
