//! Hamamatsu VMU key files and uncompressed, native RGB16 NGR companions.
mod ngr;

use crate::core::hash::{dataset_id_from_quickhash, Quickhash1};
use crate::core::limits::read_file_bounded;
use crate::core::registry::{
    BackendOpenConfig, ConfiguredDatasetReader, ConfiguredFormatProbe, FormatProbe,
    ManagedSlideReader, OpenBudget, ProbeConfidence, ProbeResult, SlideReader,
};
use crate::core::types::*;
use crate::decode::jpeg::{decode_standalone_jpeg, jpeg_dimensions};
use crate::error::WsiError;
use crate::formats::companion_path::resolve_companion_file;
use crate::formats::hamamatsu_vms::{
    key_file_properties, parse_image_key, parse_key_file, ImageCoordinates, ImageKeyError,
    KEY_IMAGE_FILE, KEY_MACRO_IMAGE, KEY_MAP_FILE,
};
use ngr::{tile_bytes, Ngr, MAX_TILE_HEIGHT, MAX_TILE_WIDTH};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const GROUP: &str = "Uncompressed Virtual Microscope Specimen";
const KEY_FILE_TOO_LARGE: &str = "VMU key file too large";

pub(crate) struct HamamatsuVmuBackend;

impl FormatProbe for HamamatsuVmuBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        self.probe_with_config(path, BackendOpenConfig::deterministic())
    }
}
impl ConfiguredFormatProbe for HamamatsuVmuBackend {
    fn probe_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<ProbeResult, WsiError> {
        let budget = OpenBudget::new(config.limits);
        Ok(
            match parse_key_file(path, KEY_FILE_TOO_LARGE, budget.as_ref()) {
                Ok(ini) if ini.groups.contains_key(GROUP) => {
                    ProbeResult::detected("hamamatsu", ProbeConfidence::Definite)
                }
                _ => ProbeResult::not_detected("hamamatsu"),
            },
        )
    }
}
impl ConfiguredDatasetReader for HamamatsuVmuBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        Ok(Box::new(VmuReader::open(path, config)?))
    }
}

struct VmuReader {
    dataset: Dataset,
    source_dependencies: Vec<PathBuf>,
    levels: [Ngr; 2],
    macro_bytes: Option<Vec<u8>>,
    encoded_limit: u64,
}

impl VmuReader {
    fn open(path: &Path, config: BackendOpenConfig) -> Result<Self, WsiError> {
        let budget = OpenBudget::new(config.limits);
        let group = parse_key_file(path, KEY_FILE_TOO_LARGE, budget.as_ref())?
            .groups
            .remove(GROUP)
            .ok_or_else(|| WsiError::invalid_slide(path, "missing VMU specimen group"))?;
        if group
            .get("BitsPerPixel")
            .and_then(|s| s.parse::<u32>().ok())
            != Some(36)
            || group.get("PixelOrder").map(String::as_str) != Some("RGB")
        {
            return Err(WsiError::invalid_slide(
                path,
                "VMU requires BitsPerPixel=36 and PixelOrder=RGB",
            ));
        }
        let root = path.parent().unwrap_or_else(|| Path::new("."));
        let mut image = None;
        for (key, value) in &group {
            if !key.starts_with(KEY_IMAGE_FILE) {
                continue;
            }
            let ImageCoordinates { layer, col, row } = image_coordinates(path, key)?;
            if layer != 0 {
                continue;
            }
            if col != 0 || row != 0 || image.is_some() {
                return Err(WsiError::invalid_slide(
                    path,
                    "VMU requires exactly one base image at (0,0)",
                ));
            }
            image = Some(resolve_companion_file(path, root, value)?);
        }
        let image = image.ok_or_else(|| WsiError::invalid_slide(path, "missing VMU ImageFile"))?;
        let map = resolve_companion_file(
            path,
            root,
            group
                .get(KEY_MAP_FILE)
                .ok_or_else(|| WsiError::invalid_slide(path, "missing VMU MapFile"))?,
        )?;
        let levels = [Ngr::open(&image)?, Ngr::open(&map)?];
        if levels[1].width > levels[0].width || levels[1].height > levels[0].height {
            return Err(WsiError::invalid_slide(
                path,
                "VMU map dimensions exceed base image",
            ));
        }
        let mut quickhash = Quickhash1::new();
        quickhash.hash_file(path)?;
        quickhash.hash_file(&map)?;
        let hash = quickhash
            .finish()
            .ok_or_else(|| WsiError::invalid_slide(path, "VMU quickhash unavailable"))?;
        let id = dataset_id_from_quickhash(path, &hash, "VMU quickhash")?;
        let properties = key_file_properties(
            &group,
            hash,
            (u64::from(levels[0].width), u64::from(levels[0].height)),
        );
        let mut associated_images = HashMap::new();
        let macro_image = load_macro(path, root, &group, budget.as_ref())?;
        let mut source_dependencies = vec![image, map];
        source_dependencies.extend(macro_image.iter().map(|image| image.path.clone()));
        let macro_bytes = macro_image.map(|image| {
            associated_images.insert("macro".into(), image.info);
            image.bytes
        });
        let downsample = (f64::from(levels[0].width) / f64::from(levels[1].width)
            + f64::from(levels[0].height) / f64::from(levels[1].height))
            / 2.0;
        let dataset = Dataset {
            id,
            scenes: vec![Scene {
                id: "s0".into(),
                name: None,
                series: vec![Series {
                    id: "ser0".into(),
                    axes: AxesShape::default(),
                    levels: vec![levels[0].level(1.0), levels[1].level(downsample)],
                    sample_type: SampleType::Uint16,
                    channels: vec![],
                }],
            }],
            associated_images,
            properties,
            icc_profiles: HashMap::new(),
            source_icc_profiles: Vec::new(),
        };
        Ok(Self {
            dataset,
            source_dependencies,
            levels,
            macro_bytes,
            encoded_limit: config.limits.encoded_unit_bytes(),
        })
    }

    fn resolve(&self, req: &TileRequest) -> Result<(&Ngr, RegularTile), WsiError> {
        let (_, _, level) = self.dataset.level(req.scene, req.series, req.level)?;
        if req.plane.get() != PlaneSelection::default() {
            return Err(WsiError::Unsupported {
                reason: "VMU exposes only focal plane zero and interleaved RGB".into(),
            });
        }
        let tile = level
            .regular_tile(req)?
            .ok_or_else(|| WsiError::tile_read(req, "VMU levels are regular grids"))?;
        // Dataset levels are built in the order of `levels`.
        Ok((&self.levels[req.level.get() as usize], tile))
    }
}

fn image_coordinates(path: &Path, key: &str) -> Result<ImageCoordinates, WsiError> {
    parse_image_key(key).map_err(|error| {
        let message = match error {
            ImageKeyError::Syntax => "invalid VMU ImageFile coordinates",
            ImageKeyError::Arity => "VMU ImageFile needs two or three coordinates",
            ImageKeyError::Integer(_) => "invalid VMU ImageFile coordinate integer",
        };
        WsiError::invalid_slide(path, message)
    })
}

struct MacroImage {
    path: PathBuf,
    bytes: Vec<u8>,
    info: AssociatedImage,
}

fn load_macro(
    path: &Path,
    root: &Path,
    group: &HashMap<String, String>,
    budget: &OpenBudget,
) -> Result<Option<MacroImage>, WsiError> {
    let Some(value) = group.get(KEY_MACRO_IMAGE) else {
        return Ok(None);
    };
    let macro_path = resolve_companion_file(path, root, value)?;
    // Retained compressed bytes count against the metadata budget at open.
    let limit = budget
        .limits()
        .encoded_unit_bytes()
        .min(budget.limits().aggregate_metadata_bytes());
    let length = std::fs::metadata(&macro_path)
        .map_err(|source| WsiError::io_with_path(&macro_path, source))?
        .len();
    budget.retain_metadata(length)?;
    let bytes = read_file_bounded(&macro_path, limit.min(length), "VMU macro JPEG")
        .map_err(|source| WsiError::io_with_path(&macro_path, source))?;
    let info = AssociatedImage {
        dimensions: jpeg_dimensions(&bytes)?,
        sample_type: SampleType::Uint8,
        channels: 3,
        icc_profile: Vec::new(),
    };
    Ok(Some(MacroImage {
        path: macro_path,
        bytes,
        info,
    }))
}

impl SlideReader for VmuReader {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }
    fn source_dependencies(&self) -> Vec<PathBuf> {
        self.source_dependencies.clone()
    }
    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        let (level, tile) = self.resolve(req)?;
        level.read_tile(tile, self.encoded_limit)
    }
    fn read_raw_compressed_tile(&self, req: &TileRequest) -> Result<RawCompressedTile, WsiError> {
        let (level, tile) = self.resolve(req)?;
        level.read_raw_tile(tile, self.encoded_limit)
    }
    fn tile_location(&self, req: &TileRequest) -> Result<TileLocation, WsiError> {
        let (level, tile) = self.resolve(req)?;
        level.tile_location(tile)
    }
    fn read_associated(&self, name: &str) -> Result<CpuTile, WsiError> {
        let bytes = self
            .macro_bytes
            .as_ref()
            .filter(|_| name == "macro")
            .ok_or_else(|| WsiError::AssociatedImageNotFound(name.into()))?;
        decode_standalone_jpeg(bytes)
    }
    fn associated_encoding(&self, name: &str) -> Result<Option<SourceEncoding>, WsiError> {
        let decoded = self
            .dataset
            .associated_images
            .get(name)
            .and_then(|image| image.decoded_bytes());
        let (Some(bytes), Some(decoded)) = (
            self.macro_bytes.as_ref().filter(|_| name == "macro"),
            decoded,
        ) else {
            return Ok(None);
        };
        Ok(Some(
            SourceEncoding::new(Compression::Jpeg).with_sizes(decoded, bytes.len() as u64),
        ))
    }
}
impl ManagedSlideReader for VmuReader {
    fn tile_encoded_upper_bound(&self, req: &TileRequest) -> Result<u64, WsiError> {
        let (_, tile) = self.resolve(req)?;
        Ok(tile_bytes(tile.width, tile.height))
    }
    fn tile_batch_encoded_upper_bound(&self, reqs: &[TileRequest]) -> Result<u64, WsiError> {
        reqs.iter().try_fold(0u64, |total, req| {
            Ok(total.saturating_add(self.tile_encoded_upper_bound(req)?))
        })
    }
    fn display_tile_encoded_upper_bound(&self, _req: &TileViewRequest) -> Result<u64, WsiError> {
        Ok(tile_bytes(MAX_TILE_WIDTH, MAX_TILE_HEIGHT))
    }
    fn associated_encoded_upper_bound(&self, name: &str) -> Result<u64, WsiError> {
        Ok(self
            .macro_bytes
            .as_ref()
            .filter(|_| name == "macro")
            .map_or(0, |b| b.len() as u64))
    }
    fn region_fastpath_encoded_upper_bound(&self, _req: &RegionRequest) -> Result<u64, WsiError> {
        Ok(0)
    }
}
