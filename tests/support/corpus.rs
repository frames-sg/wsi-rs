use std::path::{Path, PathBuf};

#[allow(unused_imports)]
pub(crate) use wsi_rs_test_support::corpus::{
    alias_selected, apply_alias_filter, corpus_cache_dir, local_testdata_candidates, public_entry,
    selected_aliases, CorpusEntry, CorpusManifest,
};
use wsi_rs_test_support::corpus::{
    load_manifest, public_manifest_path, resolve_entry_path as resolve_shared_entry,
};

pub(crate) fn load_public() -> Result<CorpusManifest, String> {
    let mut manifest = load_public_unfiltered()?;
    apply_alias_filter(&mut manifest, selected_aliases().as_ref());
    Ok(manifest)
}

pub(crate) fn load_public_unfiltered() -> Result<CorpusManifest, String> {
    load_manifest(&public_manifest_path())
}

pub(crate) fn load_private() -> Result<Option<CorpusManifest>, String> {
    let path = std::env::var_os("WSI_RS_PARITY_PRIVATE_MANIFEST")
        .map(PathBuf::from)
        .unwrap_or_else(private_manifest_path);
    path.is_file().then(|| load_manifest(&path)).transpose()
}

pub(crate) fn resolve_entry_path(entry: &CorpusEntry) -> PathBuf {
    resolve_shared_entry(entry, workspace_root())
        .unwrap_or_else(|| corpus_cache_dir().join(&entry.alias))
}

/// Corpus tests require every selected slide, so a missing one is a failure.
pub(crate) fn resolve_present(entry: &CorpusEntry, failures: &mut Vec<String>) -> Option<PathBuf> {
    let path = resolve_entry_path(entry);
    if path.is_file() {
        return Some(path);
    }
    failures.push(format!(
        "{}: corpus slide missing at {}",
        entry.alias,
        path.display()
    ));
    None
}

/// Returns `None` for an absent slide, or panics if a manifest cannot be loaded.
pub(crate) fn find_slide_by_alias(alias: &str) -> Option<PathBuf> {
    let public = load_public().expect("load the public corpus manifest");
    let private = load_private().expect("load the private corpus manifest");
    std::iter::once(public)
        .chain(private)
        .flat_map(|manifest| manifest.slides)
        .find(|entry| entry.alias == alias)
        .map(|entry| resolve_entry_path(&entry))
        .filter(|path| path.is_file())
}

fn private_manifest_path() -> PathBuf {
    workspace_root().join("tests/fixtures/parity_corpus.private.toml")
}

fn workspace_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}
