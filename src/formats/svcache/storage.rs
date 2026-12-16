use super::*;
use crate::core::file_identity::FileIdentity;
use std::collections::HashSet;

pub(super) const MAX_METADATA_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SCENES: usize = 1_024;
const MAX_SERIES: usize = 4_096;
const MAX_LEVELS: usize = 16_384;
const MAX_CHANNELS_PER_SERIES: usize = 64;
const MAX_ASSOCIATED_IMAGES: usize = 1_024;
const MAX_PROPERTIES: usize = 100_000;
const MAX_ICC_PROFILES: usize = 4_096;
const MAX_STRING_BYTES: usize = 1024 * 1024;
pub(super) const MAX_TILES_PER_LEVEL: u64 = 16 * 1024 * 1024;
const MAX_TILE_PAYLOAD_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DECODED_TILE_BYTES: u64 = 128 * 1024 * 1024;

pub(super) fn read_svcache(path: &Path) -> Result<(File, u64, SvcacheMetadata), WsiError> {
    let budget = OpenBudget::new(crate::SlideLimits::default());
    read_svcache_with_budget(path, &budget)
}

pub(super) fn read_svcache_with_budget(
    path: &Path,
    budget: &OpenBudget,
) -> Result<(File, u64, SvcacheMetadata), WsiError> {
    read_svcache_impl(path, budget, false)
}

pub(super) fn read_svcache_with_budget_and_identity(
    path: &Path,
    budget: &OpenBudget,
) -> Result<(File, u64, SvcacheMetadata), WsiError> {
    read_svcache_impl(path, budget, true)
}

fn read_svcache_impl(
    path: &Path,
    budget: &OpenBudget,
    capture_metadata_identity: bool,
) -> Result<(File, u64, SvcacheMetadata), WsiError> {
    let mut file = File::open(path).map_err(|e| WsiError::io_with_path(path, e))?;
    let mut magic = [0_u8; 8];
    file.read_exact(&mut magic)
        .map_err(|e| WsiError::io_with_path(path, e))?;
    if &magic != MAGIC {
        return Err(WsiError::UnsupportedFormat(format!(
            "{} is not an .svcache file",
            path.display()
        )));
    }
    let mut len = [0_u8; 8];
    file.read_exact(&mut len)
        .map_err(|e| WsiError::io_with_path(path, e))?;
    let metadata_len = u64::from_le_bytes(len);
    if metadata_len > MAX_METADATA_BYTES {
        return Err(invalid_svcache(path, "svcache metadata is too large"));
    }
    // The length already fits `MAX_METADATA_BYTES`, so this compares it with
    // the configured limit alone.
    let metadata_limit = MAX_METADATA_BYTES.min(budget.limits().metadata_value_bytes());
    ensure_within("individual metadata value", metadata_len, metadata_limit)?;
    budget.retain_metadata(metadata_len)?;
    let metadata_len = usize::try_from(metadata_len).map_err(|_| WsiError::ResourceLimit {
        resource: "svcache metadata",
        requested: metadata_len,
        limit: metadata_limit,
    })?;
    let mut metadata_bytes = reserved_vec(
        metadata_len,
        "svcache metadata",
        u64::try_from(metadata_len).unwrap_or(u64::MAX),
        metadata_limit,
    )?;
    metadata_bytes.resize(metadata_len, 0);
    file.read_exact(&mut metadata_bytes)
        .map_err(|e| WsiError::io_with_path(path, e))?;
    let mut metadata: SvcacheMetadata = serde_json::from_slice(&metadata_bytes)
        .map_err(|err| invalid_svcache(path, format!("parse svcache metadata: {err}")))?;
    if !matches!(
        metadata.schema_version,
        LEGACY_SCHEMA_VERSION | PLANE_SCHEMA_VERSION | SCHEMA_VERSION
    ) {
        return Err(WsiError::UnsupportedFormat(format!(
            "unsupported svcache schema {}",
            metadata.schema_version
        )));
    }
    if capture_metadata_identity {
        metadata.metadata_sha256 = Some(Sha256::digest(&metadata_bytes).into());
    }
    let payload_start = 16_u64
        .checked_add(u64::try_from(metadata_len).unwrap_or(u64::MAX))
        .ok_or_else(|| invalid_svcache(path, "svcache payload start overflow"))?;
    let file_len = file.metadata()?.len();
    validate_svcache_metadata(path, file_len, payload_start, &metadata, budget)?;
    Ok((file, payload_start, metadata))
}

fn validate_svcache_metadata(
    path: &Path,
    file_len: u64,
    payload_start: u64,
    metadata: &SvcacheMetadata,
    budget: &OpenBudget,
) -> Result<(), WsiError> {
    if payload_start > file_len {
        return Err(invalid_svcache(path, "svcache metadata extends past EOF"));
    }
    validate_string(path, "source path", &metadata.source.path)?;
    if !is_sha256_hex(&metadata.source.sha256) {
        return Err(invalid_svcache(path, "svcache source checksum is invalid"));
    }
    let mut dependency_paths = HashSet::new();
    for dependency in &metadata.source_dependencies {
        validate_string(path, "source dependency path", &dependency.path)?;
        if !is_sha256_hex(&dependency.sha256) || !dependency_paths.insert(&dependency.path) {
            return Err(invalid_svcache(
                path,
                "svcache source dependency is duplicated or has an invalid checksum",
            ));
        }
    }
    if metadata.scenes.len() > MAX_SCENES {
        return Err(invalid_svcache(path, "svcache has too many scenes"));
    }
    if metadata.associated.len() > MAX_ASSOCIATED_IMAGES {
        return Err(invalid_svcache(
            path,
            "svcache has too many associated images",
        ));
    }
    if metadata.properties.len() > MAX_PROPERTIES {
        return Err(invalid_svcache(path, "svcache has too many properties"));
    }
    if metadata.icc_profile_blobs.len() > MAX_ICC_PROFILES
        || metadata.icc_profiles.len() > MAX_ICC_PROFILES
        || metadata.source_icc_profiles.len() > MAX_ICC_PROFILES
    {
        return Err(invalid_svcache(path, "svcache has too many ICC profiles"));
    }
    for profile in &metadata.icc_profile_blobs {
        if profile.is_empty() {
            return Err(invalid_svcache(path, "svcache ICC profile is empty"));
        }
    }

    let mut property_names = HashSet::new();
    for (name, value) in &metadata.properties {
        validate_string(path, "property name", name)?;
        validate_string(path, "property value", value)?;
        if !property_names.insert(name.as_str()) {
            return Err(invalid_svcache(
                path,
                format!("duplicate svcache property {name}"),
            ));
        }
    }

    let payload_len = file_len - payload_start;
    let retained_index_bytes = svcache_index_bytes(path, metadata)?;
    budget.retain_index(retained_index_bytes)?;
    let payload_range_count =
        usize::try_from(svcache_payload_count(path, metadata)?).unwrap_or(usize::MAX);
    let mut payload_ranges = reserved_vec(
        payload_range_count,
        "svcache payload range index",
        entry_bytes::<(u64, u64)>(payload_range_count),
        budget.limits().tile_index_bytes(),
    )?;
    let mut series_count = 0usize;
    let mut level_count = 0usize;
    let mut scene_ids = HashSet::new();
    for scene in &metadata.scenes {
        validate_string(path, "scene id", &scene.id)?;
        if let Some(name) = &scene.name {
            validate_string(path, "scene name", name)?;
        }
        if !scene_ids.insert(scene.id.as_str()) {
            return Err(invalid_svcache(
                path,
                format!("duplicate svcache scene id {}", scene.id),
            ));
        }
        series_count = series_count
            .checked_add(scene.series.len())
            .ok_or_else(|| invalid_svcache(path, "svcache series count overflow"))?;
        if series_count > MAX_SERIES {
            return Err(invalid_svcache(path, "svcache has too many series"));
        }
        let mut series_ids = HashSet::new();
        for series in &scene.series {
            validate_string(path, "series id", &series.id)?;
            if !series_ids.insert(series.id.as_str()) {
                return Err(invalid_svcache(
                    path,
                    format!("duplicate svcache series id {}", series.id),
                ));
            }
            if series.axes.z == 0 || series.axes.c == 0 || series.axes.t == 0 {
                return Err(invalid_svcache(
                    path,
                    "svcache series axis extents must be positive",
                ));
            }
            if series.channels.len() > MAX_CHANNELS_PER_SERIES {
                return Err(invalid_svcache(
                    path,
                    "svcache series channel count is invalid",
                ));
            }
            for channel in &series.channels {
                if let Some(name) = &channel.name {
                    validate_string(path, "channel name", name)?;
                }
                if channel
                    .excitation_nm
                    .into_iter()
                    .chain(channel.emission_nm)
                    .any(|wavelength| !wavelength.is_finite())
                {
                    return Err(invalid_svcache(
                        path,
                        "svcache channel wavelength is not finite",
                    ));
                }
            }
            level_count = level_count
                .checked_add(series.levels.len())
                .ok_or_else(|| invalid_svcache(path, "svcache level count overflow"))?;
            if level_count > MAX_LEVELS {
                return Err(invalid_svcache(path, "svcache has too many levels"));
            }
            for level in &series.levels {
                let plane_count = if metadata.schema_version == LEGACY_SCHEMA_VERSION {
                    1
                } else {
                    series
                        .axes
                        .plane_count()
                        .ok_or_else(|| invalid_svcache(path, "svcache plane count overflow"))?
                };
                validate_level(
                    path,
                    payload_len,
                    metadata.complete,
                    level,
                    plane_count,
                    &mut payload_ranges,
                    budget,
                )?;
            }
        }
    }

    let mut associated_names = HashSet::new();
    for associated in &metadata.associated {
        validate_string(path, "associated image name", &associated.name)?;
        if associated.name.is_empty() || !associated_names.insert(associated.name.as_str()) {
            return Err(invalid_svcache(
                path,
                format!(
                    "duplicate or empty svcache associated image name {}",
                    associated.name
                ),
            ));
        }
        if associated.dimensions != (associated.tile.width, associated.tile.height) {
            return Err(invalid_svcache(
                path,
                format!(
                    "svcache associated image {} dimensions do not match its tile",
                    associated.name
                ),
            ));
        }
        validate_icc_blob_reference(path, metadata, associated.icc_profile_blob)?;
        validate_tile(
            path,
            payload_len,
            &associated.tile,
            &mut payload_ranges,
            budget,
        )?;
    }

    let mut legacy_icc_keys = HashSet::new();
    for profile in &metadata.icc_profiles {
        validate_icc_dataset_key(path, metadata, profile.scene, profile.series)?;
        validate_icc_blob_reference(path, metadata, Some(profile.blob))?;
        if !legacy_icc_keys.insert((profile.scene, profile.series)) {
            return Err(invalid_svcache(path, "duplicate svcache ICC profile key"));
        }
    }
    for profile in &metadata.source_icc_profiles {
        validate_icc_dataset_key(path, metadata, profile.scene, profile.series)?;
        validate_icc_blob_reference(path, metadata, Some(profile.blob))?;
        match &profile.provenance {
            IccProfileProvenanceMeta::DicomOpticalPath {
                sop_instance_uid,
                optical_path_identifier,
            } => {
                validate_string(path, "ICC SOP instance UID", sop_instance_uid)?;
                if let Some(identifier) = optical_path_identifier {
                    validate_string(path, "ICC optical path identifier", identifier)?;
                }
            }
            IccProfileProvenanceMeta::ReaderMetadata { source } => {
                validate_string(path, "ICC reader source", source)?;
            }
            IccProfileProvenanceMeta::TiffTag { .. } => {}
        }
    }

    payload_ranges.sort_unstable_by_key(|range| range.0);
    for pair in payload_ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(invalid_svcache(path, "svcache payload ranges overlap"));
        }
    }
    Ok(())
}

fn validate_icc_blob_reference(
    path: &Path,
    metadata: &SvcacheMetadata,
    reference: Option<usize>,
) -> Result<(), WsiError> {
    if reference.is_some_and(|index| index >= metadata.icc_profile_blobs.len()) {
        return Err(invalid_svcache(
            path,
            "svcache ICC profile reference is invalid",
        ));
    }
    Ok(())
}

fn validate_icc_dataset_key(
    path: &Path,
    metadata: &SvcacheMetadata,
    scene: usize,
    series: usize,
) -> Result<(), WsiError> {
    if metadata
        .scenes
        .get(scene)
        .and_then(|scene| scene.series.get(series))
        .is_none()
    {
        return Err(invalid_svcache(
            path,
            "svcache ICC profile key is out of range",
        ));
    }
    Ok(())
}

fn validate_level(
    path: &Path,
    payload_len: u64,
    complete: bool,
    level: &LevelMeta,
    plane_count: u64,
    payload_ranges: &mut Vec<(u64, u64)>,
    budget: &OpenBudget,
) -> Result<(), WsiError> {
    if level.dimensions.0 == 0
        || level.dimensions.1 == 0
        || level.tile_width == 0
        || level.tile_height == 0
        || !level.downsample.is_finite()
        || level.downsample <= 0.0
    {
        return Err(invalid_svcache(path, "svcache level geometry is invalid"));
    }
    let expected_across = level.dimensions.0.div_ceil(u64::from(level.tile_width));
    let expected_down = level.dimensions.1.div_ceil(u64::from(level.tile_height));
    if level.tiles_across != expected_across || level.tiles_down != expected_down {
        return Err(invalid_svcache(
            path,
            "svcache level tile grid does not match dimensions",
        ));
    }
    let tiles_per_plane = level
        .tiles_per_plane()
        .ok_or_else(|| invalid_svcache(path, "svcache level tile count overflow"))?;
    if tiles_per_plane > MAX_TILES_PER_LEVEL {
        return Err(invalid_svcache(
            path,
            "svcache level tile count exceeds safety limit",
        ));
    }
    let tile_count = tiles_per_plane
        .checked_mul(plane_count)
        .ok_or_else(|| invalid_svcache(path, "svcache level plane tile count overflow"))?;
    if tile_count > MAX_TILES_PER_LEVEL {
        return Err(invalid_svcache(
            path,
            "svcache level plane tile count exceeds safety limit",
        ));
    }
    if !level.tiles.is_empty() && !level.sparse_tiles.is_empty() {
        return Err(invalid_svcache(
            path,
            "svcache level mixes dense and sparse tile indexes",
        ));
    }
    if !level.tiles.is_empty() {
        if u64::try_from(level.tiles.len()).ok() != Some(tile_count) {
            return Err(invalid_svcache(
                path,
                "svcache dense tile index has incorrect length",
            ));
        }
        if complete && level.tiles.iter().any(Option::is_none) {
            return Err(invalid_svcache(
                path,
                "complete svcache contains an empty dense tile slot",
            ));
        }
    } else {
        if complete && u64::try_from(level.sparse_tiles.len()).ok() != Some(tile_count) {
            return Err(invalid_svcache(
                path,
                "complete svcache does not contain every tile",
            ));
        }
        let mut previous = None;
        for entry in &level.sparse_tiles {
            if entry.index >= tile_count || previous.is_some_and(|index| entry.index <= index) {
                return Err(invalid_svcache(
                    path,
                    "svcache sparse tile indexes are unordered, duplicated, or out of range",
                ));
            }
            previous = Some(entry.index);
        }
    }
    for (_, tile) in level.populated_tiles() {
        validate_tile(path, payload_len, tile, payload_ranges, budget)?;
    }
    Ok(())
}

fn validate_tile(
    path: &Path,
    payload_file_len: u64,
    tile: &TileMeta,
    payload_ranges: &mut Vec<(u64, u64)>,
    budget: &OpenBudget,
) -> Result<(), WsiError> {
    if tile.width == 0 || tile.height == 0 {
        return Err(invalid_svcache(
            path,
            "svcache tile dimensions must be positive",
        ));
    }
    let expected_channels = match tile.color_space {
        ColorSpaceMeta::Rgb => 3,
        ColorSpaceMeta::Rgba => 4,
        ColorSpaceMeta::Grayscale => 1,
    };
    if tile.channels != expected_channels {
        return Err(invalid_svcache(
            path,
            "svcache tile channel count does not match color space",
        ));
    }
    let decoded_len = u64::from(tile.width)
        .checked_mul(u64::from(tile.height))
        .and_then(|pixels| pixels.checked_mul(u64::from(tile.channels)))
        .ok_or_else(|| invalid_svcache(path, "svcache decoded tile length overflow"))?;
    if decoded_len > MAX_DECODED_TILE_BYTES.min(budget.limits().decoded_output_bytes())
        || usize::try_from(decoded_len).ok() != Some(tile.decoded_len)
    {
        return Err(invalid_svcache(
            path,
            "svcache decoded tile length is invalid",
        ));
    }
    if tile.payload_len == 0
        || tile.payload_len > MAX_TILE_PAYLOAD_BYTES.min(budget.limits().encoded_unit_bytes())
    {
        return Err(invalid_svcache(
            path,
            "svcache encoded tile length is invalid",
        ));
    }
    let payload_end = tile
        .payload_offset
        .checked_add(tile.payload_len)
        .ok_or_else(|| invalid_svcache(path, "svcache tile payload range overflow"))?;
    if payload_end > payload_file_len {
        return Err(invalid_svcache(
            path,
            "svcache tile payload extends past EOF",
        ));
    }
    if !is_sha256_hex(&tile.sha256) {
        return Err(invalid_svcache(path, "svcache tile checksum is invalid"));
    }
    payload_ranges.push((tile.payload_offset, payload_end));
    Ok(())
}

/// Whether `value` is a SHA-256 digest as the cache writes it: 64 lowercase
/// hex digits.
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn svcache_payload_count(path: &Path, metadata: &SvcacheMetadata) -> Result<u64, WsiError> {
    metadata
        .scenes
        .iter()
        .flat_map(|scene| &scene.series)
        .flat_map(|series| &series.levels)
        .map(|level| level.populated_tiles().count())
        .chain([metadata.associated.len()])
        .try_fold(0u64, |total, count| {
            total
                .checked_add(u64::try_from(count).unwrap_or(u64::MAX))
                .ok_or_else(|| invalid_svcache(path, "svcache payload count overflow"))
        })
}

/// Bytes the parsed metadata holds in memory: every table, every stored ICC
/// profile, and the copy of its profile that each reference restores in the
/// dataset.
fn svcache_index_bytes(path: &Path, metadata: &SvcacheMetadata) -> Result<u64, WsiError> {
    let blob_bytes = |profile: &Vec<u8>| u64::try_from(profile.len()).unwrap_or(u64::MAX);
    let mut bytes = 0u64;
    let mut add = |term: u64| {
        bytes = bytes
            .checked_add(term)
            .ok_or_else(|| invalid_svcache(path, "svcache index size overflow"))?;
        Ok::<_, WsiError>(())
    };
    add(entry_bytes::<SceneMeta>(metadata.scenes.len()))?;
    for scene in &metadata.scenes {
        add(entry_bytes::<SeriesMeta>(scene.series.len()))?;
        for series in &scene.series {
            add(entry_bytes::<LevelMeta>(series.levels.len()))?;
            for level in &series.levels {
                add(entry_bytes::<Option<TileMeta>>(level.tiles.len()))?;
                add(entry_bytes::<SparseTileMeta>(level.sparse_tiles.len()))?;
            }
        }
    }
    add(entry_bytes::<AssociatedMeta>(metadata.associated.len()))?;
    for profile in &metadata.icc_profile_blobs {
        add(blob_bytes(profile))?;
    }
    add(entry_bytes::<IccProfileMeta>(metadata.icc_profiles.len()))?;
    add(entry_bytes::<SourceIccProfileMeta>(
        metadata.source_icc_profiles.len(),
    ))?;
    let references = metadata
        .icc_profiles
        .iter()
        .map(|profile| profile.blob)
        .chain(
            metadata
                .source_icc_profiles
                .iter()
                .map(|profile| profile.blob),
        )
        .chain(
            metadata
                .associated
                .iter()
                .filter_map(|image| image.icc_profile_blob),
        );
    for blob in references {
        let profile = metadata
            .icc_profile_blobs
            .get(blob)
            .ok_or_else(|| invalid_svcache(path, "svcache ICC profile reference is invalid"))?;
        add(blob_bytes(profile))?;
    }
    Ok(bytes)
}

fn validate_string(path: &Path, label: &str, value: &str) -> Result<(), WsiError> {
    if value.len() > MAX_STRING_BYTES {
        return Err(invalid_svcache(
            path,
            format!("svcache {label} exceeds string length limit"),
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn is_fresh_svcache(cache_path: &Path, source_path: &Path) -> Result<bool, WsiError> {
    let (_, _, metadata) = read_svcache(cache_path)?;
    Ok(metadata.complete && metadata_matches_current_source(&metadata, source_path)?)
}

pub fn svcache_matches_source(cache_path: &Path, source_path: &Path) -> Result<bool, WsiError> {
    let (_, _, metadata) = read_svcache(cache_path)?;
    metadata_matches_current_source(&metadata, source_path)
}

/// Whether `metadata` was built from the slide at `source_path` as it is now.
fn metadata_matches_current_source(
    metadata: &SvcacheMetadata,
    source_path: &Path,
) -> Result<bool, WsiError> {
    if !cache_names_source(metadata, source_path)? {
        return Ok(false);
    }
    let snapshot = source_snapshot(
        source_path,
        &FormatRegistry::builtin_native(),
        BackendOpenConfig::deterministic(),
    )?;
    Ok(metadata_matches_source(
        metadata,
        &snapshot.source,
        &snapshot.dependencies,
        snapshot.has_display_metadata,
        snapshot.has_associated_icc,
    ))
}

pub(super) fn metadata_matches_source(
    metadata: &SvcacheMetadata,
    source: &SourceFingerprint,
    dependencies: &[SourceFingerprint],
    source_has_display_metadata: bool,
    source_has_associated_icc: bool,
) -> bool {
    cache_was_built_from(metadata, source, dependencies)
        && (metadata.schema_version >= SCHEMA_VERSION
            || (!source_has_display_metadata && (!metadata.complete || !source_has_associated_icc)))
}

/// Whether `metadata` records these fingerprints for its source and the
/// source's dependencies, so its tiles are tiles of that source.
pub(super) fn cache_was_built_from(
    metadata: &SvcacheMetadata,
    source: &SourceFingerprint,
    dependencies: &[SourceFingerprint],
) -> bool {
    cache_can_match_source(metadata)
        && metadata.source == *source
        && metadata.source_dependencies == dependencies
}

pub(super) struct SourceSnapshot {
    pub(super) source: SourceFingerprint,
    pub(super) dependencies: Vec<SourceFingerprint>,
    pub(super) has_display_metadata: bool,
    pub(super) has_associated_icc: bool,
}

pub(super) fn source_snapshot(
    source_path: &Path,
    registry: &FormatRegistry,
    config: BackendOpenConfig,
) -> Result<SourceSnapshot, WsiError> {
    let reader = registry.open_with_config(source_path, config)?;
    let has_display_metadata = reader.dataset().scenes.iter().any(|scene| {
        scene.series.iter().any(|series| {
            series
                .channels
                .iter()
                .any(|channel| channel.excitation_nm.is_some() || channel.emission_nm.is_some())
        })
    }) || !reader.dataset().icc_profiles.is_empty()
        || !reader.dataset().source_icc_profiles.is_empty();
    let has_associated_icc = reader
        .dataset()
        .associated_images
        .values()
        .any(|image| image.icc_profile().is_some());
    let (source, dependencies) = fingerprint_slide(source_path, reader.source_dependencies())?;
    Ok(SourceSnapshot {
        source,
        dependencies,
        has_display_metadata,
        has_associated_icc,
    })
}

/// Whether `metadata` could describe the slide at `source_path`, judged
/// without opening or hashing the slide.
pub(super) fn cache_names_source(
    metadata: &SvcacheMetadata,
    source_path: &Path,
) -> Result<bool, WsiError> {
    if !cache_can_match_source(metadata) {
        return Ok(false);
    }
    let canonical = std::fs::canonicalize(source_path)
        .map_err(|source| WsiError::io_with_path(source_path, source))?;
    Ok(stored_path_names(&metadata.source.path, &canonical))
}

/// Whether the path a fingerprint stored names `canonical`. Fingerprints keep
/// their path lossily, so a path that is not valid UTF-8 is compared the way
/// it was stored. The fingerprint's checksum, not this, proves freshness.
pub(super) fn stored_path_names(stored: &str, canonical: &Path) -> bool {
    canonical.to_string_lossy() == stored
}

/// The fingerprint of the slide opened at `source_path` and of the other
/// files it read, which the opened reader lists as `dependencies`.
pub(super) fn fingerprint_slide(
    source_path: &Path,
    dependencies: Vec<PathBuf>,
) -> Result<(SourceFingerprint, Vec<SourceFingerprint>), WsiError> {
    let dependencies = fingerprint_sources(dependencies, source_path)?;
    Ok((fingerprint_entry(source_path, &dependencies)?, dependencies))
}

fn fingerprint_entry(
    source_path: &Path,
    dependencies: &[SourceFingerprint],
) -> Result<SourceFingerprint, WsiError> {
    let metadata = std::fs::metadata(source_path)
        .map_err(|source| WsiError::io_with_path(source_path, source))?;
    if metadata.is_file() {
        return fingerprint_source(source_path);
    }
    if !metadata.is_dir() {
        return Err(invalid_svcache(
            source_path,
            "svcache source fingerprint requires a regular file or directory",
        ));
    }
    let canonical = std::fs::canonicalize(source_path)
        .map_err(|source| WsiError::io_with_path(source_path, source))?;
    let mut digest = Sha256::new();
    let mut len = 0u64;
    for dependency in dependencies {
        digest.update(dependency.path.as_bytes());
        digest.update([0]);
        digest.update(dependency.len.to_le_bytes());
        digest.update(dependency.sha256.as_bytes());
        len = len.saturating_add(dependency.len);
    }
    Ok(SourceFingerprint {
        path: canonical.to_string_lossy().into_owned(),
        len,
        modified_unix_nanos: None,
        sha256: format!("{:x}", digest.finalize()),
    })
}

pub(super) fn cache_planes_are_addressable(metadata: &SvcacheMetadata) -> bool {
    metadata.schema_version != LEGACY_SCHEMA_VERSION
        || metadata.scenes.iter().all(|scene| {
            scene
                .series
                .iter()
                .all(|series| series.axes.plane_count() == Some(1))
        })
}

fn cache_can_match_source(metadata: &SvcacheMetadata) -> bool {
    cache_planes_are_addressable(metadata)
        && (metadata.schema_version != LEGACY_SCHEMA_VERSION
            || !legacy_source_may_have_companions(Path::new(&metadata.source.path)))
}

fn legacy_source_may_have_companions(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "vms" | "vmu" | "mrxs" | "vsi"
            )
        })
}

fn fingerprint_sources(
    paths: Vec<PathBuf>,
    entry_path: &Path,
) -> Result<Vec<SourceFingerprint>, WsiError> {
    let entry = std::fs::canonicalize(entry_path)
        .map_err(|source| WsiError::io_with_path(entry_path, source))?;
    let mut paths = paths
        .into_iter()
        .map(|path| {
            std::fs::canonicalize(&path).map_err(|source| WsiError::io_with_path(&path, source))
        })
        .collect::<Result<Vec<_>, _>>()?;
    paths.retain(|path| *path != entry);
    paths.sort();
    paths.dedup();
    paths.iter().map(|path| fingerprint_source(path)).collect()
}

pub(super) fn fingerprint_source(path: &Path) -> Result<SourceFingerprint, WsiError> {
    let io_error = |source| WsiError::io_with_path(path, source);
    // Checked before opening: opening a FIFO or device for reading can block.
    if !std::fs::metadata(path).map_err(io_error)?.is_file() {
        return Err(invalid_svcache(
            path,
            "svcache source fingerprint requires a regular file",
        ));
    }
    let mut file = File::open(path).map_err(io_error)?;
    let identity = FileIdentity::from_open_file(path, &file)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    identity.ensure_same(
        &FileIdentity::from_open_file(path, &file)?,
        path,
        "svcache source changed while computing its fingerprint",
    )?;
    Ok(SourceFingerprint {
        path: identity.canonical_path().to_string_lossy().into_owned(),
        len: identity.length(),
        modified_unix_nanos: identity.modified_ns(),
        sha256: format!("{:x}", digest.finalize()),
    })
}

pub(super) fn dataset_from_metadata(path: &Path, metadata: &SvcacheMetadata) -> Dataset {
    let mut hasher = Sha256::new();
    hasher.update(path.to_string_lossy().as_bytes());
    let metadata_identity = metadata.metadata_sha256.unwrap_or_else(|| {
        // Builders and focused tests construct metadata in memory. Production
        // reads always use the exact digest captured from the bytes on disk.
        let serialized = serde_json::to_vec(metadata).expect("svcache metadata serializes");
        Sha256::digest(serialized).into()
    });
    hasher.update(metadata_identity);
    let digest = hasher.finalize();
    let mut id_bytes = [0_u8; 16];
    id_bytes.copy_from_slice(&digest[..16]);
    let mut properties = Properties::new();
    for (key, value) in &metadata.properties {
        properties.insert(key.clone(), value.clone());
    }
    properties.insert("openslide.vendor", "svcache");

    Dataset {
        id: DatasetId::new(u128::from_le_bytes(id_bytes)),
        scenes: metadata
            .scenes
            .iter()
            .map(|scene| Scene {
                id: scene.id.clone(),
                name: scene.name.clone(),
                series: scene
                    .series
                    .iter()
                    .map(|series| Series {
                        id: series.id.clone(),
                        axes: series.axes.into(),
                        levels: series
                            .levels
                            .iter()
                            .map(|level| Level {
                                dimensions: level.dimensions,
                                downsample: level.downsample,
                                tile_layout: TileLayout::Regular {
                                    tile_width: level.tile_width,
                                    tile_height: level.tile_height,
                                    tiles_across: level.tiles_across,
                                    tiles_down: level.tiles_down,
                                },
                            })
                            .collect(),
                        sample_type: SampleType::Uint8,
                        channels: series.channels.iter().map(ChannelInfo::from).collect(),
                    })
                    .collect(),
            })
            .collect(),
        associated_images: metadata
            .associated
            .iter()
            .map(|assoc| {
                (
                    assoc.name.clone(),
                    AssociatedImage {
                        dimensions: assoc.dimensions,
                        sample_type: SampleType::Uint8,
                        channels: assoc.tile.channels,
                        icc_profile: assoc
                            .icc_profile_blob
                            .and_then(|index| metadata.icc_profile_blobs.get(index))
                            .cloned()
                            .unwrap_or_default(),
                    },
                )
            })
            .collect(),
        properties,
        icc_profiles: metadata
            .icc_profiles
            .iter()
            .map(|profile| {
                (
                    IccProfileKey::new(profile.scene.into(), profile.series.into()),
                    metadata.icc_profile_blobs[profile.blob].clone(),
                )
            })
            .collect(),
        source_icc_profiles: metadata
            .source_icc_profiles
            .iter()
            .map(|profile| {
                let mut key = SourceIccProfileKey::new(profile.scene.into(), profile.series.into());
                key.optical_path = profile.optical_path;
                key.channel = profile.channel;
                SourceIccProfile::new(
                    key,
                    metadata.icc_profile_blobs[profile.blob].clone(),
                    (&profile.provenance).into(),
                )
            })
            .collect(),
    }
}

impl TryFrom<&ColorSpace> for ColorSpaceMeta {
    type Error = WsiError;

    fn try_from(value: &ColorSpace) -> Result<Self, Self::Error> {
        match value {
            ColorSpace::Rgb => Ok(Self::Rgb),
            ColorSpace::Rgba => Ok(Self::Rgba),
            ColorSpace::Grayscale => Ok(Self::Grayscale),
            other => Err(WsiError::UnsupportedFormat(format!(
                ".svcache builder does not support {:?} display tiles",
                other
            ))),
        }
    }
}

impl From<ColorSpaceMeta> for ColorSpace {
    fn from(value: ColorSpaceMeta) -> Self {
        match value {
            ColorSpaceMeta::Rgb => ColorSpace::Rgb,
            ColorSpaceMeta::Rgba => ColorSpace::Rgba,
            ColorSpaceMeta::Grayscale => ColorSpace::Grayscale,
        }
    }
}

impl From<AxesShape> for AxesMeta {
    fn from(axes: AxesShape) -> Self {
        Self {
            z: axes.z,
            c: axes.c,
            t: axes.t,
        }
    }
}

impl From<AxesMeta> for AxesShape {
    fn from(axes: AxesMeta) -> Self {
        Self::new(axes.z, axes.c, axes.t)
    }
}

impl From<&ChannelInfo> for ChannelMeta {
    fn from(channel: &ChannelInfo) -> Self {
        Self {
            name: channel.name.clone(),
            color: channel.color,
            excitation_nm: channel.excitation_nm,
            emission_nm: channel.emission_nm,
        }
    }
}

impl From<&ChannelMeta> for ChannelInfo {
    fn from(channel: &ChannelMeta) -> Self {
        Self {
            name: channel.name.clone(),
            color: channel.color,
            excitation_nm: channel.excitation_nm,
            emission_nm: channel.emission_nm,
        }
    }
}

impl From<&IccProfileProvenance> for IccProfileProvenanceMeta {
    fn from(provenance: &IccProfileProvenance) -> Self {
        match provenance {
            IccProfileProvenance::TiffTag { ifd_id, tag } => Self::TiffTag {
                ifd_id: *ifd_id,
                tag: *tag,
            },
            IccProfileProvenance::DicomOpticalPath {
                sop_instance_uid,
                optical_path_identifier,
            } => Self::DicomOpticalPath {
                sop_instance_uid: sop_instance_uid.clone(),
                optical_path_identifier: optical_path_identifier.clone(),
            },
            IccProfileProvenance::ReaderMetadata { source } => Self::ReaderMetadata {
                source: source.clone(),
            },
        }
    }
}

impl From<&IccProfileProvenanceMeta> for IccProfileProvenance {
    fn from(provenance: &IccProfileProvenanceMeta) -> Self {
        match provenance {
            IccProfileProvenanceMeta::TiffTag { ifd_id, tag } => Self::TiffTag {
                ifd_id: *ifd_id,
                tag: *tag,
            },
            IccProfileProvenanceMeta::DicomOpticalPath {
                sop_instance_uid,
                optical_path_identifier,
            } => Self::DicomOpticalPath {
                sop_instance_uid: sop_instance_uid.clone(),
                optical_path_identifier: optical_path_identifier.clone(),
            },
            IccProfileProvenanceMeta::ReaderMetadata { source } => Self::ReaderMetadata {
                source: source.clone(),
            },
        }
    }
}
