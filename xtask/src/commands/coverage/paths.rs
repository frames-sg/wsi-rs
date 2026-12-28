use std::path::{Path, PathBuf};

use crate::commands::process::git_in;

pub(super) fn git_repo_root() -> Result<PathBuf, String> {
    Ok(PathBuf::from(
        git_in(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim(),
    ))
}

pub(super) fn path_matches_root(path: &Path, root: &str) -> bool {
    path.starts_with(root) || path == Path::new(root).with_extension("rs")
}

/// Modules compiled only with Metal or CUDA, which CPU-only LCOV cannot
/// cover. Each names a module file without `.rs` or a module folder.
pub(super) const DEVICE_ONLY_MODULES: &[&str] = &[
    "src/decode/jp2k/metal_batch",
    "src/decode/jp2k/cuda",
    "src/decode/jp2k/device",
    "src/decode/jp2k/metal",
    "src/formats/dicom/reader/device",
    "src/output/cuda",
    "src/output/metal",
];

pub(super) fn is_production_coverage_path(path: &Path) -> bool {
    is_workspace_coverage_path(path)
        && !DEVICE_ONLY_MODULES
            .iter()
            .any(|root| path_matches_root(path, root))
}

fn is_workspace_coverage_path(path: &Path) -> bool {
    const WORKSPACE_SOURCE_ROOTS: &[&str] = &[
        "src",
        "wsi-dicom-core/src",
        "wsi-rs-openslide-shim/src",
        "xtask/src",
        "perf-runner/src",
    ];

    path.extension().is_some_and(|ext| ext == "rs")
        && path
            .file_name()
            .is_none_or(|name| name != "tests.rs" && name != "test_support.rs")
        && !path
            .components()
            .any(|component| component.as_os_str() == "tests")
        && WORKSPACE_SOURCE_ROOTS
            .iter()
            .any(|root| path.starts_with(root))
}
