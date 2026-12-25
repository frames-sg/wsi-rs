mod acceptance;
mod capture;
mod checksum;
mod comparison;
mod manifest;
mod metadata;
mod process_metrics;
mod profile;
mod schema;
mod worker;

pub(super) use capture::{capture, capture_openslide, capture_pair};
pub(super) use comparison::compare;
pub(super) use profile::profile;
pub(super) use worker::build_release_shim;

pub(super) const PERF_CAPTURE_SCHEMA_VERSION: u32 = 6;
/// Captures record exactly this many repeats because `perf-compare` rejects any other count.
const GATED_REPEAT_COUNT: u32 = 5;

fn env_setting(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(format!("failed to read {name}: {error}")),
    }
}
