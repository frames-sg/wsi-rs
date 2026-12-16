use super::storage::{
    cache_was_built_from, fingerprint_slide, read_svcache, MAX_METADATA_BYTES, MAX_TILES_PER_LEVEL,
};
use super::*;

/// The opened source slide, the metadata of a cache of it that holds no
/// tiles yet, and a scratch payload file, with the output directory created.
struct BuildSource {
    slide: Slide,
    metadata: SvcacheMetadata,
    payload: File,
}

impl BuildSource {
    fn open(source_path: &Path, out_path: &Path) -> Result<Self, WsiError> {
        let registry = FormatRegistry::builtin_native();
        let source = registry.open(source_path)?;
        let (fingerprint, dependencies) =
            fingerprint_slide(source_path, source.source_dependencies())?;
        let slide = Slide::from_source_with_cache_bytes(source, 256 * 1024 * 1024);
        let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let payload = tempfile::tempfile()?;
        let metadata = partial_svcache_metadata(
            fingerprint,
            dependencies,
            slide.dataset(),
            metadata_shell(slide.dataset()),
        );
        Ok(Self {
            slide,
            metadata,
            payload,
        })
    }
}

pub fn build_svcache(source_path: &Path, out_path: &Path) -> Result<(), WsiError> {
    let BuildSource {
        slide,
        mut metadata,
        mut payload,
    } = BuildSource::open(source_path, out_path)?;
    for ((scene_idx, series_idx, level_idx), axes, level) in
        indexed_levels_mut(&mut metadata.scenes)
    {
        let tile_count = level
            .tile_count(axes)
            .filter(|count| *count <= MAX_TILES_PER_LEVEL)
            .ok_or(WsiError::ResourceLimit {
                resource: "svcache complete tile index",
                requested: u64::MAX,
                limit: MAX_TILES_PER_LEVEL,
            })?;
        let tile_count = usize::try_from(tile_count).unwrap_or(usize::MAX);
        let index_bytes = entry_bytes::<Option<TileMeta>>(tile_count);
        let index_limit = crate::SlideLimits::default().tile_index_bytes();
        ensure_within("svcache complete tile index", index_bytes, index_limit)?;
        level.tiles = reserved_vec(
            tile_count,
            "svcache complete tile index",
            index_bytes,
            index_limit,
        )?;
        // A dense index stores tiles in tile-index order: planes, then rows.
        for plane in axes.planes() {
            for row in 0..level.tiles_down {
                for col in 0..level.tiles_across {
                    let request = TileViewRequest {
                        scene: scene_idx.into(),
                        series: series_idx.into(),
                        level: (level_idx as u32).into(),
                        plane: plane.into(),
                        col: i64::try_from(col).unwrap_or(i64::MAX),
                        row: i64::try_from(row).unwrap_or(i64::MAX),
                        tile_width: level.tile_width,
                        tile_height: level.tile_height,
                    };
                    let tile = slide.read_display_tile(&request)?;
                    level
                        .tiles
                        .push(Some(write_tile_payload(&mut payload, &tile)?));
                }
            }
        }
    }

    metadata.associated =
        build_associated_payloads(&slide, &mut payload, &mut metadata.icc_profile_blobs)?;
    metadata.complete = true;
    write_svcache_file(out_path, &metadata, payload)
}

pub fn build_svcache_tiles(
    source_path: &Path,
    out_path: &Path,
    selections: &[SvcacheTileSelection],
) -> Result<usize, WsiError> {
    build_svcache_tiles_with_existing_policy(
        source_path,
        out_path,
        selections,
        ExistingTilePolicy::Preserve,
    )
}

pub fn build_svcache_tiles_replace(
    source_path: &Path,
    out_path: &Path,
    selections: &[SvcacheTileSelection],
) -> Result<usize, WsiError> {
    build_svcache_tiles_with_existing_policy(
        source_path,
        out_path,
        selections,
        ExistingTilePolicy::Replace,
    )
}

pub fn build_svcache_tile_payloads_replace(
    source_path: &Path,
    out_path: &Path,
    tiles: &[(SvcacheTileSelection, CpuTile)],
) -> Result<usize, WsiError> {
    build_svcache_tile_payloads_with_existing_policy(
        source_path,
        out_path,
        tiles,
        ExistingTilePolicy::Replace,
    )
}

pub fn build_svcache_tile_payloads_merge(
    source_path: &Path,
    out_path: &Path,
    tiles: &[(SvcacheTileSelection, CpuTile)],
) -> Result<usize, WsiError> {
    build_svcache_tile_payloads_with_existing_policy(
        source_path,
        out_path,
        tiles,
        ExistingTilePolicy::Preserve,
    )
}

fn build_svcache_tile_payloads_with_existing_policy(
    source_path: &Path,
    out_path: &Path,
    tiles: &[(SvcacheTileSelection, CpuTile)],
    existing_tile_policy: ExistingTilePolicy,
) -> Result<usize, WsiError> {
    let inputs = tiles
        .iter()
        .map(|(selection, tile)| PartialTileInput::Provided {
            selection: *selection,
            tile,
        })
        .collect();
    build_partial_svcache_with_existing_policy(source_path, out_path, inputs, existing_tile_policy)
}

fn build_svcache_tiles_with_existing_policy(
    source_path: &Path,
    out_path: &Path,
    selections: &[SvcacheTileSelection],
    existing_tile_policy: ExistingTilePolicy,
) -> Result<usize, WsiError> {
    let inputs = selections
        .iter()
        .copied()
        .map(PartialTileInput::ReadFromSource)
        .collect();
    build_partial_svcache_with_existing_policy(source_path, out_path, inputs, existing_tile_policy)
}

enum PartialTileInput<'a> {
    ReadFromSource(SvcacheTileSelection),
    Provided {
        selection: SvcacheTileSelection,
        tile: &'a CpuTile,
    },
}

impl PartialTileInput<'_> {
    fn selection(&self) -> SvcacheTileSelection {
        match self {
            Self::ReadFromSource(selection) => *selection,
            Self::Provided { selection, .. } => *selection,
        }
    }

    fn write_payload(
        &self,
        slide: &Slide,
        payload: &mut File,
        tile_width: u32,
        tile_height: u32,
    ) -> Result<TileMeta, WsiError> {
        match self {
            Self::ReadFromSource(selection) => {
                let request = TileViewRequest {
                    scene: selection.scene,
                    series: selection.series,
                    level: selection.level,
                    plane: selection.plane,
                    col: selection.col,
                    row: selection.row,
                    tile_width,
                    tile_height,
                };
                let tile = slide.read_display_tile(&request)?;
                write_tile_payload(payload, &tile)
            }
            Self::Provided { tile, .. } => write_tile_payload(payload, tile),
        }
    }
}

fn build_partial_svcache_with_existing_policy(
    source_path: &Path,
    out_path: &Path,
    inputs: Vec<PartialTileInput<'_>>,
    existing_tile_policy: ExistingTilePolicy,
) -> Result<usize, WsiError> {
    let BuildSource {
        slide,
        mut metadata,
        mut payload,
    } = BuildSource::open(source_path, out_path)?;
    let _copied = copy_existing_svcache_tiles_with_policy(
        out_path,
        &metadata.source,
        &metadata.source_dependencies,
        &mut metadata.scenes,
        &mut payload,
        existing_tile_policy,
    )?;

    let mut written = 0usize;
    for input in unique_partial_tile_inputs(inputs) {
        let selection = input.selection();
        let index = selected_tile_index(&metadata, selection)?;
        // The index exists only when the selection's scene, series and level do.
        let level = &mut metadata.scenes[selection.scene.get()].series[selection.series.get()]
            .levels[selection.level.get() as usize];
        if level.tile_meta_for_index(index).is_some() {
            continue;
        }
        let tile_meta =
            input.write_payload(&slide, &mut payload, level.tile_width, level.tile_height)?;
        level.insert_tile_for_index(index, tile_meta);
        written += 1;
    }

    write_svcache_file(out_path, &metadata, payload)?;
    Ok(written)
}

fn unique_partial_tile_inputs(mut inputs: Vec<PartialTileInput<'_>>) -> Vec<PartialTileInput<'_>> {
    inputs.sort_by_key(|input| partial_tile_selection_sort_key(input.selection()));
    inputs.dedup_by_key(|input| input.selection());
    inputs
}

fn partial_tile_selection_sort_key(
    selection: SvcacheTileSelection,
) -> (usize, usize, u32, u32, u32, u32, i64, i64) {
    let plane = selection.plane.get();
    (
        selection.scene.get(),
        selection.series.get(),
        selection.level.get(),
        plane.z,
        plane.c,
        plane.t,
        selection.row,
        selection.col,
    )
}

/// The index `selection` has among its level's tiles, or the error for the
/// first part of the selection that is out of range.
fn selected_tile_index(
    metadata: &SvcacheMetadata,
    selection: SvcacheTileSelection,
) -> Result<u64, WsiError> {
    let request = TileRequest::new(
        selection.scene,
        selection.series,
        selection.level,
        selection.col,
        selection.row,
    )
    .with_plane(selection.plane);
    Ok(metadata.tile_slot(&request)?.1)
}

pub(super) fn partial_svcache_metadata(
    source: SourceFingerprint,
    source_dependencies: Vec<SourceFingerprint>,
    dataset: &Dataset,
    scenes: Vec<SceneMeta>,
) -> SvcacheMetadata {
    let (icc_profile_blobs, icc_profiles, source_icc_profiles) = dataset_icc_metadata(dataset);
    SvcacheMetadata {
        metadata_sha256: None,
        schema_version: SCHEMA_VERSION,
        complete: false,
        source,
        source_dependencies,
        properties: dataset_properties(dataset),
        scenes,
        associated: Vec::new(),
        icc_profile_blobs,
        icc_profiles,
        source_icc_profiles,
    }
}

fn dataset_properties(dataset: &Dataset) -> Vec<(String, String)> {
    let mut properties = dataset
        .properties
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect::<Vec<_>>();
    properties.sort_by(|left, right| left.0.cmp(&right.0));
    properties
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExistingTilePolicy {
    Preserve,
    Replace,
}

pub(super) fn copy_existing_svcache_tiles_with_policy(
    out_path: &Path,
    source: &SourceFingerprint,
    source_dependencies: &[SourceFingerprint],
    scenes: &mut [SceneMeta],
    payload: &mut File,
    policy: ExistingTilePolicy,
) -> Result<usize, WsiError> {
    match policy {
        ExistingTilePolicy::Preserve => copy_existing_svcache_tiles_for_fingerprints(
            out_path,
            source,
            source_dependencies,
            scenes,
            payload,
        ),
        ExistingTilePolicy::Replace => Ok(0),
    }
}

#[cfg(test)]
pub(super) fn copy_existing_svcache_tiles(
    out_path: &Path,
    source_path: &Path,
    scenes: &mut [SceneMeta],
    payload: &mut File,
) -> Result<usize, WsiError> {
    let reader = FormatRegistry::builtin_native().open(source_path)?;
    let (source, dependencies) = fingerprint_slide(source_path, reader.source_dependencies())?;
    copy_existing_svcache_tiles_for_fingerprints(out_path, &source, &dependencies, scenes, payload)
}

fn copy_existing_svcache_tiles_for_fingerprints(
    out_path: &Path,
    source: &SourceFingerprint,
    source_dependencies: &[SourceFingerprint],
    scenes: &mut [SceneMeta],
    payload: &mut File,
) -> Result<usize, WsiError> {
    if !out_path.is_file() {
        return Ok(0);
    }
    let (mut existing_file, payload_start, existing_metadata) = read_svcache(out_path)?;
    // A legacy cache of a multi-plane or multi-file slide records neither the
    // plane of a tile nor the companion files it was read from, so nothing
    // shows which source tile one of its indexes holds.
    if !cache_was_built_from(&existing_metadata, source, source_dependencies) {
        return Ok(0);
    }
    let mut copied = 0usize;

    for ((scene_idx, series_idx, level_idx), axes, level) in indexed_levels_mut(scenes) {
        let Some(existing_series) = existing_metadata
            .scenes
            .get(scene_idx)
            .and_then(|scene| scene.series.get(series_idx))
        else {
            continue;
        };
        let Some(existing_level) = existing_series.levels.get(level_idx) else {
            continue;
        };
        // A tile index names the same tile only on the same grid and planes.
        if existing_series.axes != axes || !existing_level.has_tile_grid_of(level) {
            continue;
        }
        let tile_limit = level
            .tile_count(axes)
            .ok_or_else(|| invalid_svcache(out_path, "svcache level tile count overflow"))?;
        for (idx, existing_tile) in existing_level.populated_tiles() {
            // Validation already bounds every index by the shared grid and planes.
            if idx >= tile_limit {
                return Err(invalid_svcache(out_path, "svcache tile index out of range"));
            }
            if level.tile_meta_for_index(idx).is_some() {
                continue;
            }
            let copied_tile = copy_tile_payload(
                out_path,
                &mut existing_file,
                payload_start,
                existing_tile,
                payload,
            )?;
            level.insert_tile_for_index(idx, copied_tile);
            copied += 1;
        }
    }

    Ok(copied)
}

/// Every level with its scene, series and level indexes and its series' axes.
fn indexed_levels_mut(
    scenes: &mut [SceneMeta],
) -> impl Iterator<Item = ((usize, usize, usize), AxesMeta, &mut LevelMeta)> {
    scenes
        .iter_mut()
        .enumerate()
        .flat_map(|(scene_idx, scene)| {
            scene
                .series
                .iter_mut()
                .enumerate()
                .flat_map(move |(series_idx, series)| {
                    let axes = series.axes;
                    series
                        .levels
                        .iter_mut()
                        .enumerate()
                        .map(move |(level_idx, level)| {
                            ((scene_idx, series_idx, level_idx), axes, level)
                        })
                })
        })
}

fn copy_tile_payload(
    cache_path: &Path,
    existing_file: &mut File,
    payload_start: u64,
    existing_tile: &TileMeta,
    payload: &mut File,
) -> Result<TileMeta, WsiError> {
    let source_offset = payload_start
        .checked_add(existing_tile.payload_offset)
        .ok_or_else(|| invalid_svcache(cache_path, "svcache payload offset overflow"))?;
    existing_file.seek(SeekFrom::Start(source_offset))?;
    let payload_offset = payload.seek(SeekFrom::End(0))?;
    let mut limited = existing_file.take(existing_tile.payload_len);
    let copied_len = std::io::copy(&mut limited, payload)?;
    if copied_len != existing_tile.payload_len {
        return Err(invalid_svcache(
            cache_path,
            format!(
                "svcache payload copy was truncated: expected {}, copied {copied_len}",
                existing_tile.payload_len
            ),
        ));
    }
    let mut copied = existing_tile.clone();
    copied.payload_offset = payload_offset;
    Ok(copied)
}

/// The scenes, series and levels of `dataset` as a cache of it describes
/// them, with no tiles.
pub(super) fn metadata_shell(dataset: &Dataset) -> Vec<SceneMeta> {
    let level_shell = |level: &Level| {
        let (tile_width, tile_height, tiles_across, tiles_down) = cache_grid_for_level(level);
        LevelMeta {
            dimensions: level.dimensions,
            downsample: level.downsample,
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
            tiles: Vec::new(),
            sparse_tiles: Vec::new(),
        }
    };
    let series_shell = |series: &Series| SeriesMeta {
        id: series.id.clone(),
        axes: series.axes.into(),
        sample_type: SampleTypeMeta::Uint8,
        channels: series.channels.iter().map(ChannelMeta::from).collect(),
        levels: series.levels.iter().map(level_shell).collect(),
    };
    dataset
        .scenes
        .iter()
        .map(|scene| SceneMeta {
            id: scene.id.clone(),
            name: scene.name.clone(),
            series: scene.series.iter().map(series_shell).collect(),
        })
        .collect()
}

pub(super) fn cache_grid_for_level(level: &Level) -> (u32, u32, u64, u64) {
    // Levels without a stored regular grid are cached as display tiles.
    let display_grid = |width: u64, height: u64| {
        (
            DEFAULT_TILE_SIZE,
            DEFAULT_TILE_SIZE,
            width.div_ceil(u64::from(DEFAULT_TILE_SIZE)),
            height.div_ceil(u64::from(DEFAULT_TILE_SIZE)),
        )
    };
    match &level.tile_layout {
        TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } => (*tile_width, *tile_height, *tiles_across, *tiles_down),
        TileLayout::WholeLevel { width, height, .. } => display_grid(*width, *height),
        TileLayout::Irregular { .. } => display_grid(level.dimensions.0, level.dimensions.1),
    }
}

pub(super) fn write_tile_payload(file: &mut File, tile: &CpuTile) -> Result<TileMeta, WsiError> {
    let raw = match (tile.layout, &tile.data) {
        (CpuTileLayout::Interleaved, CpuTileData::U8(samples)) => samples.as_slice(),
        _ => {
            return Err(WsiError::UnsupportedFormat(
                ".svcache builder only supports interleaved uint8 display tiles".into(),
            ));
        }
    };
    let color_space = ColorSpaceMeta::try_from(&tile.color_space)?;
    let encoded = crate::core::compression::encode_zstd(raw).map_err(|err| WsiError::Codec {
        codec: "svcache-zstd",
        source: Box::new(err),
    })?;
    let payload_offset = file.stream_position()?;
    file.write_all(&encoded)?;
    Ok(TileMeta {
        payload_offset,
        payload_len: encoded.len() as u64,
        decoded_len: raw.len(),
        width: tile.width,
        height: tile.height,
        channels: tile.channels,
        color_space,
        codec: PayloadCodec::Zstd,
        sha256: payload_sha256(&encoded),
    })
}

fn build_associated_payloads(
    slide: &Slide,
    payload: &mut File,
    icc_profile_blobs: &mut Vec<Vec<u8>>,
) -> Result<Vec<AssociatedMeta>, WsiError> {
    let mut associated = Vec::new();
    let mut names = slide
        .dataset()
        .associated_images
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    if names.is_empty() {
        names.extend(
            ["thumbnail", "macro", "label"]
                .into_iter()
                .map(str::to_string),
        );
    }
    names.sort();
    names.dedup();
    for name in names {
        match slide.read_associated(&name) {
            Ok(tile) => {
                let icc_profile_blob = slide
                    .dataset()
                    .associated_images
                    .get(&name)
                    .and_then(AssociatedImage::icc_profile)
                    .map(|bytes| intern_icc_profile(icc_profile_blobs, bytes));
                associated.push(AssociatedMeta {
                    name,
                    dimensions: (tile.width, tile.height),
                    tile: write_tile_payload(payload, &tile)?,
                    icc_profile_blob,
                });
            }
            Err(WsiError::AssociatedImageNotFound(_)) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(associated)
}

fn dataset_icc_metadata(
    dataset: &Dataset,
) -> (Vec<Vec<u8>>, Vec<IccProfileMeta>, Vec<SourceIccProfileMeta>) {
    let mut blobs = Vec::new();
    // A zero-length profile describes nothing, and a reader rejects a cache
    // that stores one.
    let mut legacy = dataset
        .icc_profiles
        .iter()
        .filter(|(_, bytes)| !bytes.is_empty())
        .map(|(key, bytes)| IccProfileMeta {
            scene: key.scene.get(),
            series: key.series.get(),
            blob: intern_icc_profile(&mut blobs, bytes),
        })
        .collect::<Vec<_>>();
    legacy.sort_by_key(|profile| (profile.scene, profile.series));
    let source = dataset
        .source_icc_profiles
        .iter()
        .filter(|profile| !profile.bytes.is_empty())
        .map(|profile| SourceIccProfileMeta {
            scene: profile.key.scene.get(),
            series: profile.key.series.get(),
            optical_path: profile.key.optical_path,
            channel: profile.key.channel,
            blob: intern_icc_profile(&mut blobs, &profile.bytes),
            provenance: (&profile.provenance).into(),
        })
        .collect();
    (blobs, legacy, source)
}

pub(super) fn intern_icc_profile(blobs: &mut Vec<Vec<u8>>, bytes: &[u8]) -> usize {
    if let Some(index) = blobs.iter().position(|profile| profile == bytes) {
        return index;
    }
    blobs.push(bytes.to_vec());
    blobs.len() - 1
}

pub(super) fn write_svcache_file(
    out_path: &Path,
    metadata: &SvcacheMetadata,
    mut payload: File,
) -> Result<(), WsiError> {
    let metadata_json = serde_json::to_vec(metadata)
        .map_err(|err| invalid_svcache(out_path, format!("serialize svcache metadata: {err}")))?;
    // A reader refuses more metadata than this, so the cache could never be
    // opened and would stand in the way of every cache-preferring open.
    let metadata_len = u64::try_from(metadata_json.len()).unwrap_or(u64::MAX);
    ensure_within("svcache metadata", metadata_len, MAX_METADATA_BYTES)?;
    let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
    let mut out = tempfile::NamedTempFile::new_in(parent)?;
    out.write_all(MAGIC)?;
    out.write_all(&(metadata_json.len() as u64).to_le_bytes())?;
    out.write_all(&metadata_json)?;
    payload.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut payload, &mut out)?;
    out.flush()?;
    out.persist(out_path)
        .map_err(|err| WsiError::Io(err.error))?;
    Ok(())
}
