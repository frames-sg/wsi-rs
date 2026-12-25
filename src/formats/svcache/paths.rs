use super::storage::{
    cache_names_source, metadata_matches_source, read_svcache_with_budget, source_snapshot,
    SourceSnapshot,
};
use super::*;
use std::io::ErrorKind;

pub fn default_svcache_path(source_path: &Path) -> PathBuf {
    let name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("slide");
    source_path.with_file_name(format!("{name}.svcache"))
}

pub fn cache_dir_svcache_path(source_path: &Path) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(source_path.to_string_lossy().as_bytes());
    let hash = format!("{:x}", hasher.finalize());
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache")
        .join("wsi-rs")
        .join("svcache")
        .join(format!("{hash}.svcache"))
}

pub fn svcache_candidate_paths(source_path: &Path) -> [PathBuf; 2] {
    [
        default_svcache_path(source_path),
        cache_dir_svcache_path(source_path),
    ]
}

#[cfg(test)]
pub(crate) fn resolve_open_path_with_policy(
    path: &Path,
    policy: SvcachePolicy,
) -> Result<PathBuf, WsiError> {
    resolve_open_path_with_policy_and_config(
        path,
        policy,
        &FormatRegistry::builtin_native(),
        BackendOpenConfig::deterministic(),
    )
}

pub(crate) fn resolve_open_path_with_policy_and_config(
    path: &Path,
    policy: SvcachePolicy,
    registry: &FormatRegistry,
    config: BackendOpenConfig,
) -> Result<PathBuf, WsiError> {
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svcache"))
    {
        return Ok(path.to_path_buf());
    }
    if matches!(policy, SvcachePolicy::Off) {
        return Ok(path.to_path_buf());
    }

    let mut stale_candidate = None;
    let mut current_snapshot: Option<SourceSnapshot> = None;
    for candidate in svcache_candidate_paths(path) {
        match std::fs::metadata(&candidate) {
            Ok(file_metadata) if file_metadata.is_file() => {
                let budget = OpenBudget::new(config.limits);
                let (_, _, metadata, _) = read_svcache_with_budget(&candidate, budget.as_ref())?;
                if !metadata.complete || !cache_names_source(&metadata, path)? {
                    stale_candidate = Some(candidate);
                    continue;
                }
                let snapshot = match current_snapshot.as_ref() {
                    Some(snapshot) => snapshot,
                    None => current_snapshot.insert(source_snapshot(path, registry, config)?),
                };
                if metadata_matches_source(
                    &metadata,
                    &snapshot.source,
                    &snapshot.dependencies,
                    snapshot.has_display_metadata,
                    snapshot.has_associated_icc,
                ) {
                    return Ok(candidate);
                }
                stale_candidate = Some(candidate);
            }
            Ok(_) => continue,
            Err(source) if source.kind() == ErrorKind::NotFound => continue,
            Err(source) => {
                return Err(WsiError::io_with_path(&candidate, source));
            }
        }
    }

    if matches!(policy, SvcachePolicy::RequireFresh) {
        let detail = stale_candidate
            .map(|candidate| format!("; stale candidate: {}", candidate.display()))
            .unwrap_or_default();
        return Err(WsiError::UnsupportedFormat(format!(
            "fresh .svcache required for {}{}",
            path.display(),
            detail
        )));
    }
    Ok(path.to_path_buf())
}
