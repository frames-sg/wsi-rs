use super::super::ini::*;
use super::super::levels::{
    base_level_dimensions, expanded_levels, total_tiles_across, total_tiles_down,
};
use super::super::model::{VmsAssociatedFile, VmsJpeg, VmsLevel, VmsSlide};
use super::super::*;
use super::vms_image_count;

struct VmsSources {
    group: HashMap<String, String>,
    macro_path: Option<PathBuf>,
    private_cache_budget: PrivateCacheBudget,
    quickhash: String,
    dataset_id: DatasetId,
    base_images: Vec<Arc<VmsJpeg>>,
    map_image: Arc<VmsJpeg>,
    num_cols: u32,
    source_dependencies: Vec<PathBuf>,
}

struct VmsDatasetParts {
    macro_path: Option<PathBuf>,
    private_cache_budget: PrivateCacheBudget,
    dataset_id: DatasetId,
    levels: Vec<VmsLevel>,
    dataset_levels: Vec<Level>,
    properties: Properties,
    source_dependencies: Vec<PathBuf>,
}

impl VmsSlide {
    pub(in crate::formats::hamamatsu_vms) fn parse_with_config(
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Self, WsiError> {
        let budget = OpenBudget::new(config.limits);
        let sources = load_vms_sources(path, config.cache_config, budget.as_ref())?;
        let parts = build_levels_and_properties(path, sources)?;
        assemble_slide(parts)
    }
}

fn load_vms_sources(
    path: &Path,
    cache_config: CacheConfig,
    budget: &OpenBudget,
) -> Result<VmsSources, WsiError> {
    let mut ini = parse_vms_ini_with_budget(path, budget)?;
    let group = ini.groups.remove(GROUP_VMS).ok_or_else(|| {
        WsiError::invalid_slide(path, "missing [Virtual Microscope Specimen] group")
    })?;
    let num_cols = parse_u32(path, &group, KEY_NUM_JPEG_COLS)?;
    let num_rows = parse_u32(path, &group, KEY_NUM_JPEG_ROWS)?;
    if num_cols == 0 || num_rows == 0 {
        return Err(WsiError::invalid_slide(
            path,
            "VMS file has no columns or rows",
        ));
    }

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let image_count = vms_image_count(num_cols, num_rows).ok_or_else(|| {
        WsiError::invalid_slide(path, "VMS JPEG shard count exceeds safety limit")
    })?;
    let mut private_cache_budget = cache_config.private_cache_budget(image_count.saturating_add(2));
    let image_index_bytes = u64::try_from(image_count)
        .unwrap_or(u64::MAX)
        .saturating_mul(64);
    budget.retain_index(image_index_bytes)?;
    let mut image_paths = crate::core::limits::reserved_vec(
        image_count,
        "tile/frame index",
        image_index_bytes,
        budget.limits().tile_index_bytes(),
    )?;
    image_paths.resize(image_count, None);
    for (key, value) in &group {
        if !key.starts_with(KEY_IMAGE_FILE) {
            continue;
        }
        let dims = parse_image_key_suffix(path, key)?;
        if dims.layer != 0 {
            continue;
        }
        if dims.col >= num_cols || dims.row >= num_rows {
            return Err(WsiError::invalid_slide(
                path,
                format!("invalid VMS image coordinates ({},{})", dims.col, dims.row),
            ));
        }
        let idx = (dims.row * num_cols + dims.col) as usize;
        if image_paths[idx].is_some() {
            return Err(WsiError::invalid_slide(
                path,
                format!("duplicate VMS image for ({},{})", dims.col, dims.row),
            ));
        }
        image_paths[idx] = Some(resolve_companion_file(path, dir, value)?);
    }
    let image_paths: Vec<PathBuf> = image_paths
        .into_iter()
        .enumerate()
        .map(|(idx, path_opt)| {
            path_opt.ok_or_else(|| {
                WsiError::invalid_slide(path, format!("missing VMS image filename {idx}"))
            })
        })
        .collect::<Result<_, _>>()?;
    if image_paths.iter().collect::<HashSet<_>>().len() != image_paths.len() {
        return Err(WsiError::invalid_slide(
            path,
            "duplicate VMS image file path",
        ));
    }

    let map_path = resolve_companion_file(
        path,
        dir,
        group
            .get(KEY_MAP_FILE)
            .ok_or_else(|| WsiError::invalid_slide(path, "missing MapFile"))?,
    )?;
    let macro_path = group
        .get(KEY_MACRO_IMAGE)
        .map(|value| resolve_companion_file(path, dir, value))
        .transpose()?;
    let opt_path = group
        .get(KEY_OPTIMISATION_FILE)
        .map(|value| resolve_companion_file(path, dir, value))
        .transpose()?;

    let mut quickhash = Quickhash1::new();
    quickhash.hash_file(path)?;
    quickhash.hash_file(&map_path)?;
    let quickhash = quickhash
        .finish()
        .ok_or_else(|| WsiError::invalid_slide(path, "failed to compute VMS quickhash"))?;
    let dataset_id = dataset_id_from_quickhash(path, &quickhash, "quickhash")?;
    let headers = image_paths
        .iter()
        .map(|image_path| VmsJpeg::read_header(image_path))
        .collect::<Result<Vec<_>, _>>()?;
    let opt_offsets = parse_vms_opt_offsets(opt_path.as_deref(), &headers)?;
    let mut source_dependencies = image_paths.clone();
    source_dependencies.push(map_path.clone());
    source_dependencies.extend(macro_path.iter().cloned());
    source_dependencies.extend(opt_path.iter().cloned());

    let mut base_images = Vec::with_capacity(image_paths.len());
    for ((image_path, header), row_starts) in image_paths.iter().zip(headers).zip(opt_offsets) {
        base_images.push(Arc::new(VmsJpeg::from_header(
            image_path,
            header,
            row_starts,
            &mut private_cache_budget,
            budget.limits().encoded_unit_bytes(),
        )?));
    }
    let map_image = Arc::new(VmsJpeg::parse_with_private_cache_budget(
        &map_path,
        Vec::new(),
        &mut private_cache_budget,
        budget.limits().encoded_unit_bytes(),
    )?);

    Ok(VmsSources {
        group,
        macro_path,
        private_cache_budget,
        quickhash,
        dataset_id,
        base_images,
        map_image,
        num_cols,
        source_dependencies,
    })
}

fn build_levels_and_properties(
    path: &Path,
    sources: VmsSources,
) -> Result<VmsDatasetParts, WsiError> {
    let base_level = VmsLevel::new(path, sources.base_images, sources.num_cols, 1)?;
    let map_level = VmsLevel::new(path, vec![sources.map_image], 1, 1)?;
    let mut properties = key_file_properties(
        &sources.group,
        sources.quickhash,
        base_level_dimensions(&base_level),
    );
    if let Some(first_comment) = base_level
        .jpegs
        .first()
        .and_then(|image| image.comment.as_deref())
    {
        properties.insert("openslide.comment", first_comment);
    }

    let levels = expanded_levels(base_level, map_level);
    let largest = base_level_dimensions(
        levels
            .first()
            .ok_or_else(|| WsiError::invalid_slide(path, "VMS slide created no levels"))?,
    );
    let dataset_levels = levels
        .iter()
        .map(|level| {
            let dimensions = base_level_dimensions(level);
            Level {
                dimensions,
                downsample: largest.0 as f64 / dimensions.0 as f64,
                tile_layout: TileLayout::Regular {
                    tile_width: level.jpegs[0].tile_width / level.scale_denom,
                    tile_height: level.jpegs[0].tile_height / level.scale_denom,
                    tiles_across: total_tiles_across(level),
                    tiles_down: total_tiles_down(level),
                },
            }
        })
        .collect();

    Ok(VmsDatasetParts {
        macro_path: sources.macro_path,
        private_cache_budget: sources.private_cache_budget,
        dataset_id: sources.dataset_id,
        levels,
        dataset_levels,
        properties,
        source_dependencies: sources.source_dependencies,
    })
}

fn assemble_slide(mut parts: VmsDatasetParts) -> Result<VmsSlide, WsiError> {
    let encoded_unit_bytes = parts
        .levels
        .first()
        .and_then(|level| level.jpegs.first())
        .map(|jpeg| jpeg.encoded_unit_bytes)
        .ok_or_else(|| {
            WsiError::invalid_slide(Path::new(""), "VMS slide created no JPEG sources")
        })?;
    let mut associated_images = HashMap::new();
    let mut associated_files = HashMap::new();
    if let Some(macro_path) = parts.macro_path.filter(|path| path.is_file()) {
        let io_error = |source| WsiError::io_with_path(&macro_path, source);
        let file = File::open(&macro_path).map_err(io_error)?;
        let identity = FileIdentity::from_open_file(&macro_path, &file)?;
        let macro_bytes =
            read_to_end_bounded(&file, encoded_unit_bytes, "VMS macro JPEG").map_err(io_error)?;
        let macro_dims = jpeg_dimensions(&macro_bytes)?;
        associated_images.insert(
            "macro".into(),
            AssociatedImage {
                dimensions: macro_dims,
                sample_type: SampleType::Uint8,
                channels: 3,
                icc_profile: Vec::new(),
            },
        );
        associated_files.insert(
            "macro".into(),
            VmsAssociatedFile {
                path: macro_path,
                identity,
            },
        );
    }

    let associated_cache = AssociatedImageCache::new(parts.private_cache_budget.allocate_share());

    let dataset = Dataset {
        id: parts.dataset_id,
        scenes: vec![Scene {
            id: "s0".into(),
            name: None,
            series: vec![Series {
                id: "ser0".into(),
                axes: AxesShape::default(),
                levels: parts.dataset_levels,
                sample_type: SampleType::Uint8,
                channels: vec![],
            }],
        }],
        associated_images,
        properties: parts.properties,
        icc_profiles: HashMap::new(),
        source_icc_profiles: Vec::new(),
    };

    Ok(VmsSlide {
        dataset,
        source_dependencies: parts.source_dependencies,
        levels: parts.levels,
        associated_files,
        associated_cache,
        encoded_unit_bytes,
    })
}
