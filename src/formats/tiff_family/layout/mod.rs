//! Interpreters map TIFF IFDs to a normalized `Dataset` and the pixel source of
//! each plane.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::core::hash::{dataset_id_from_quickhash, Quickhash1};
use crate::core::types::{Compression, Dataset, DatasetId, TileRequest};
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{optional_tag, IfdId, TiffParseError};

pub(crate) mod aperio;
pub(crate) mod argos;
mod common;
pub(crate) mod generic;
pub(crate) mod huron;
mod ifd;
pub(crate) mod leica;
mod metadata;
pub(crate) mod ndpi;
pub(crate) mod ome;
pub(crate) mod philips;
pub(crate) mod trestle;
pub(crate) mod ventana;

const QUICKHASH_MAX_LEVEL_BYTES: u64 = 5 << 20;

pub(crate) struct DatasetIdentity {
    pub dataset_id: DatasetId,
    pub quickhash1: Option<String>,
}

pub(crate) trait TiffLayoutInterpreter: Send + Sync {
    /// Must be cheap and inspect only tags already loaded into `container`.
    fn detect(&self, container: &TiffContainer) -> bool;

    /// Callers convert errors to `WsiError` at the `TiffFamilyBackend` boundary.
    fn interpret(&self, container: &TiffContainer) -> Result<DatasetLayout, TiffParseError>;

    /// Identifier used in probe results.
    fn vendor_name(&self) -> &'static str;
}

#[derive(Debug)]
pub(crate) struct DatasetLayout {
    pub dataset: Dataset,

    pub tile_sources: HashMap<TileSourceKey, TileSource>,

    /// Pixel sources by associated image name. `Dataset::associated_images` holds
    /// only metadata.
    pub associated_sources: HashMap<String, TileSource>,
}

/// Identifies a plane, not a tile.
#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub(crate) struct TileSourceKey {
    pub scene: usize,
    pub series: usize,
    pub level: u32,
    pub z: u32,
    pub c: u32,
    pub t: u32,
}

impl TileSourceKey {
    pub(crate) fn plane0(level: u32) -> Self {
        Self {
            scene: 0,
            series: 0,
            level,
            z: 0,
            c: 0,
            t: 0,
        }
    }
}

impl From<&TileRequest> for TileSourceKey {
    fn from(req: &TileRequest) -> Self {
        let plane = req.plane.get();
        Self {
            scene: req.scene.get(),
            series: req.series.get(),
            level: req.level.get(),
            z: plane.z,
            c: plane.c,
            t: plane.t,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum TileSource {
    /// Tiled IFD, including SubIFD pyramid levels.
    TiledIfd {
        ifd_id: IfdId,
        jpeg_tables: Option<Vec<u8>>,
        compression: Compression,
    },

    /// NDPI giant JPEG whose virtual tiles are extracted at MCU boundaries. Tiles are
    /// indexed row-major and the last ends at `strip_offset + strip_byte_count`. The
    /// pixel reader resolves the MCU starts on first tile access.
    NdpiJpeg {
        ifd_id: IfdId,
        /// SOI through the end of the SOS segment.
        jpeg_header: Vec<u8>,
        tiles_across: u32,
        tiles_down: u32,
        /// In MCUs, from the DRI marker.
        restart_interval: u16,
        strip_offset: u64,
        strip_byte_count: u64,
    },

    /// NDPI level without restart markers. The pixel reader decodes the whole JPEG
    /// once into `FullDecodeCache` and extracts virtual tiles on demand.
    NdpiFullDecode {
        ifd_id: IfdId,
        jpeg_header: Vec<u8>,
        strip_offset: u64,
        strip_byte_count: u64,
    },

    /// Ventana BIF reduced level in OpenSlide's subtile model: the level uses
    /// the level-0 tilemap scaled by its downsample, and irregular cell
    /// `(col, row)` crops the `1 / subtiles_per_tile` share of stored TIFF
    /// tile `(col / subtiles_per_tile, row / subtiles_per_tile)`.
    TiledIfdSubtiles {
        ifd_id: IfdId,
        jpeg_tables: Option<Vec<u8>>,
        compression: Compression,
        subtiles_per_tile: u32,
    },

    /// Fill gaps in NDPI's power-of-two pyramid. For `base_level`, prefer the
    /// nearest higher physical level if `factor` is 2, 4 or 8. Otherwise halve
    /// the previous public level.
    SyntheticDownsample { base_level: u32, factor: u32 },

    /// Stripped TIFF (associated images, older formats).
    Stripped {
        ifd_id: IfdId,
        jpeg_tables: Option<Vec<u8>>,
        compression: Compression,
        strip_offsets: Vec<u64>,
        strip_byte_counts: Vec<u64>,
    },

    /// Strip-based level exposed as a regular tile grid. A tile read decodes only
    /// the strips its rows fall in. Planar images store `strip_offsets.len() / 3`
    /// strips per sample plane, plane by plane.
    StrippedLevel {
        ifd_id: IfdId,
        compression: Compression,
        jpeg_tables: Option<Vec<u8>>,
        /// Rows in every strip but the last, clamped to the image height.
        rows_per_strip: u32,
        strip_offsets: Vec<u64>,
        strip_byte_counts: Vec<u64>,
    },

    /// Associated image stored as an external JPEG sidecar file.
    ExternalJpeg { path: PathBuf },
}

pub(crate) fn compute_tiff_dataset_identity(
    container: &TiffContainer,
    lowest_resolution_ifd: IfdId,
    property_ifd: IfdId,
) -> Result<DatasetIdentity, TiffParseError> {
    compute_tiff_dataset_identity_with_extra_strings(
        container,
        lowest_resolution_ifd,
        property_ifd,
        &[],
    )
}

pub(crate) fn compute_tiff_dataset_identity_with_extra_strings(
    container: &TiffContainer,
    lowest_resolution_ifd: IfdId,
    property_ifd: IfdId,
    extra_strings: &[&str],
) -> Result<DatasetIdentity, TiffParseError> {
    let quickhash1 = compute_tiff_quickhash(
        container,
        lowest_resolution_ifd,
        property_ifd,
        extra_strings,
    )?;
    let dataset_id = match quickhash1.as_deref() {
        Some(hash) => dataset_id_from_quickhash(container.path(), hash, "quickhash")?,
        None => fallback_dataset_id(
            container,
            lowest_resolution_ifd,
            property_ifd,
            extra_strings,
        )?,
    };
    Ok(DatasetIdentity {
        dataset_id,
        quickhash1,
    })
}

fn compute_tiff_quickhash(
    container: &TiffContainer,
    lowest_resolution_ifd: IfdId,
    property_ifd: IfdId,
    extra_strings: &[&str],
) -> Result<Option<String>, TiffParseError> {
    let mut hash = Quickhash1::new();

    if !hash_tiff_level(&mut hash, container, lowest_resolution_ifd)? {
        return Ok(None);
    }

    hash_tiff_string_properties(&mut hash, container, property_ifd);
    for value in extra_strings {
        hash.hash_string(value);
    }
    Ok(hash.finish())
}

fn hash_tiff_level(
    hash: &mut Quickhash1,
    container: &TiffContainer,
    ifd_id: IfdId,
) -> Result<bool, TiffParseError> {
    let ranges = tiff_data_ranges(container, ifd_id)?;
    let total_bytes = ranges
        .iter()
        .fold(0u64, |total, (_, len)| total.saturating_add(*len));
    if total_bytes > QUICKHASH_MAX_LEVEL_BYTES {
        hash.disable();
        return Ok(false);
    }

    for (mut offset, mut len) in ranges {
        if len > container.file_len().saturating_sub(offset) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("TIFF quickhash range at offset {offset} requires {len} bytes"),
            )
            .into());
        }
        while len > 0 {
            let chunk = len.min(64 * 1024);
            hash.update(&container.pread(offset, chunk)?);
            offset += chunk;
            len -= chunk;
        }
    }

    Ok(true)
}

fn tiff_data_ranges(
    container: &TiffContainer,
    ifd_id: IfdId,
) -> Result<Vec<(u64, u64)>, TiffParseError> {
    let ifd = container.ifd_by_id(ifd_id)?;
    let (offset_tag, length_tag) = if ifd.tags.contains_key(&tags::TILE_WIDTH) {
        (tags::TILE_OFFSETS, tags::TILE_BYTE_COUNTS)
    } else {
        (tags::STRIP_OFFSETS, tags::STRIP_BYTE_COUNTS)
    };
    let Some(offsets) = optional_tag(container.get_u64_array(ifd_id, offset_tag))? else {
        return Ok(Vec::new());
    };
    let Some(lengths) = optional_tag(container.get_u64_array(ifd_id, length_tag))? else {
        return Ok(Vec::new());
    };

    if offsets.len() != lengths.len() {
        return Err(TiffParseError::Structure(format!(
            "IFD {} has {} offsets but {} byte counts",
            ifd_id,
            offsets.len(),
            lengths.len()
        )));
    }

    Ok(offsets
        .iter()
        .copied()
        .zip(lengths.iter().copied())
        .collect())
}

fn hash_tiff_string_properties(hash: &mut Quickhash1, container: &TiffContainer, ifd_id: IfdId) {
    const STRING_PROPS: [(&str, u16); 8] = [
        ("tiff.ImageDescription", tags::IMAGE_DESCRIPTION),
        ("tiff.Make", tags::MAKE),
        ("tiff.Model", tags::MODEL),
        ("tiff.Software", tags::SOFTWARE),
        ("tiff.DateTime", tags::DATETIME),
        ("tiff.Artist", tags::ARTIST),
        ("tiff.HostComputer", tags::HOST_COMPUTER),
        ("tiff.Copyright", tags::COPYRIGHT),
    ];

    for (name, tag) in STRING_PROPS {
        hash_named_tiff_string_property(hash, container, ifd_id, name, tag);
    }
    hash_named_tiff_string_property(
        hash,
        container,
        ifd_id,
        "tiff.DocumentName",
        tags::DOCUMENT_NAME,
    );
}

fn hash_named_tiff_string_property(
    hash: &mut Quickhash1,
    container: &TiffContainer,
    ifd_id: IfdId,
    name: &str,
    tag: u16,
) {
    hash.hash_string(name);
    hash.hash_string(container.get_string(ifd_id, tag).unwrap_or(""));
}

fn fallback_dataset_id(
    container: &TiffContainer,
    lowest_resolution_ifd: IfdId,
    property_ifd: IfdId,
    extra_strings: &[&str],
) -> Result<DatasetId, TiffParseError> {
    let mut hash = Quickhash1::new();
    // Hash the main-chain count twice, excluding SubIFDs, to keep dataset IDs stable.
    hash.update(&container.top_ifds().len().to_le_bytes());
    hash.update(&(container.top_ifds().len() as u64).to_le_bytes());
    hash.update(&[match container.endian() {
        crate::formats::tiff_family::container::Endian::Little => 0,
        crate::formats::tiff_family::container::Endian::Big => 1,
    }]);
    hash.update(&[u8::from(container.is_bigtiff())]);

    let ifd = container.ifd_by_id(lowest_resolution_ifd)?;
    hash.update(&ifd.offset.to_le_bytes());
    for (offset, len) in tiff_data_ranges(container, lowest_resolution_ifd)? {
        hash.update(&offset.to_le_bytes());
        hash.update(&len.to_le_bytes());
    }
    hash_tiff_string_properties(&mut hash, container, property_ifd);
    for value in extra_strings {
        hash.hash_string(value);
    }

    let hex = hash.finish().ok_or_else(|| {
        TiffParseError::Structure("fallback dataset hash unexpectedly disabled".into())
    })?;
    dataset_id_from_quickhash(container.path(), &hex, "quickhash").map_err(TiffParseError::from)
}

#[cfg(test)]
mod tests;
