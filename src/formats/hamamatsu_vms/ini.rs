use super::jpeg::VmsJpegHeader;
use super::*;
use crate::formats::ini::{parse_ini_file_with_budget, ParsedIni};

pub(super) const GROUP_VMS: &str = "Virtual Microscope Specimen";
pub(super) const KEY_MAP_FILE: &str = "MapFile";
pub(super) const KEY_IMAGE_FILE: &str = "ImageFile";
pub(super) const KEY_NUM_JPEG_COLS: &str = "NoJpegColumns";
pub(super) const KEY_NUM_JPEG_ROWS: &str = "NoJpegRows";
pub(super) const KEY_OPTIMISATION_FILE: &str = "OptimisationFile";
pub(super) const KEY_MACRO_IMAGE: &str = "MacroImage";
const KEY_PHYSICAL_WIDTH: &str = "PhysicalWidth";
const KEY_PHYSICAL_HEIGHT: &str = "PhysicalHeight";
const KEY_SOURCE_LENS: &str = "SourceLens";
const KEY_FILE_MAX_SIZE: u64 = 64 << 10;

pub(super) fn parse_vms_ini_with_budget(
    path: &Path,
    budget: &OpenBudget,
) -> Result<ParsedIni, WsiError> {
    parse_ini_file_with_budget(
        path,
        KEY_FILE_MAX_SIZE,
        |path| WsiError::invalid_slide(path, "VMS key file too large"),
        false,
        budget,
    )
}

/// Properties that both Hamamatsu key-file formats, VMS and VMU, report:
/// every key of the specimen group, the objective power from `SourceLens`,
/// and microns per pixel from the physical size in nanometers over the base
/// level's `base_dimensions` in pixels.
pub(in crate::formats) fn key_file_properties(
    group: &HashMap<String, String>,
    quickhash: String,
    base_dimensions: (u64, u64),
) -> Properties {
    let mut properties = Properties::new();
    properties.insert("openslide.vendor", "hamamatsu");
    properties.insert("openslide.quickhash-1", quickhash);
    for (key, value) in group {
        properties.insert(format!("hamamatsu.{key}"), value.clone());
    }
    if let Some(source_lens) = group.get(KEY_SOURCE_LENS) {
        properties.insert("openslide.objective-power", source_lens.clone());
    }
    for (key, property, pixels) in [
        (KEY_PHYSICAL_WIDTH, "openslide.mpp-x", base_dimensions.0),
        (KEY_PHYSICAL_HEIGHT, "openslide.mpp-y", base_dimensions.1),
    ] {
        let nanometers = group
            .get(key)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0);
        if let Some(nanometers) = nanometers {
            properties.insert(
                property,
                (nanometers as f64 / (1000.0 * pixels as f64)).to_string(),
            );
        }
    }
    properties
}

pub(super) fn parse_u32(
    path: &Path,
    group: &HashMap<String, String>,
    key: &str,
) -> Result<u32, WsiError> {
    group
        .get(key)
        .ok_or_else(|| WsiError::invalid_slide(path, format!("missing {key}")))?
        .parse::<u32>()
        .map_err(|_| WsiError::invalid_slide(path, format!("invalid integer for {key}")))
}

pub(super) struct ImageDims {
    pub(super) layer: u32,
    pub(super) col: u32,
    pub(super) row: u32,
}

pub(super) fn parse_image_key_suffix(path: &Path, key: &str) -> Result<ImageDims, WsiError> {
    let suffix = &key[KEY_IMAGE_FILE.len()..];
    if suffix.is_empty() {
        return Ok(ImageDims {
            layer: 0,
            col: 0,
            row: 0,
        });
    }
    let trimmed = suffix
        .strip_prefix('(')
        .and_then(|value| value.strip_suffix(')'))
        .ok_or_else(|| {
            WsiError::invalid_slide(path, format!("invalid VMS image key suffix: {suffix}"))
        })?;
    let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
    match parts.as_slice() {
        [col, row] => Ok(ImageDims {
            layer: 0,
            col: col
                .parse()
                .map_err(|_| WsiError::invalid_slide(path, format!("invalid VMS col in {key}")))?,
            row: row
                .parse()
                .map_err(|_| WsiError::invalid_slide(path, format!("invalid VMS row in {key}")))?,
        }),
        [layer, col, row] => Ok(ImageDims {
            layer: layer.parse().map_err(|_| {
                WsiError::invalid_slide(path, format!("invalid VMS layer in {key}"))
            })?,
            col: col
                .parse()
                .map_err(|_| WsiError::invalid_slide(path, format!("invalid VMS col in {key}")))?,
            row: row
                .parse()
                .map_err(|_| WsiError::invalid_slide(path, format!("invalid VMS row in {key}")))?,
        }),
        _ => Err(WsiError::invalid_slide(
            path,
            format!("unknown VMS image coordinate arity in {key}"),
        )),
    }
}

pub(super) fn parse_vms_opt_offsets(
    opt_path: Option<&Path>,
    headers: &[VmsJpegHeader],
) -> Result<Vec<Vec<Option<u64>>>, WsiError> {
    let Some(opt_path) = opt_path.filter(|path| path.is_file()) else {
        return Ok(vec![Vec::new(); headers.len()]);
    };

    let mut file =
        File::open(opt_path).map_err(|source| WsiError::io_with_path(opt_path, source))?;
    let mut per_image = Vec::with_capacity(headers.len());
    for header in headers {
        let geometry = &header.geometry;
        let tiles_down = geometry.height / geometry.tile_height;
        let mut row_starts = Vec::with_capacity(tiles_down as usize);
        let mut block = [0u8; 40];
        for _ in 0..tiles_down {
            match file.read_exact(&mut block) {
                Ok(()) => {
                    let offset = u64::from_le_bytes(block[..8].try_into().unwrap());
                    row_starts.push((offset > 0).then_some(offset));
                }
                Err(_) => {
                    // A missing final record does not invalidate earlier rows.
                    // Each retained offset is still checked against its JPEG
                    // restart marker before the lazy index trusts it.
                    per_image.push(row_starts);
                    per_image.resize_with(headers.len(), Vec::new);
                    return Ok(per_image);
                }
            }
        }
        per_image.push(row_starts);
    }
    Ok(per_image)
}
