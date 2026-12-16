mod ini;
mod jpeg;
mod levels;
mod locations;
mod model;
mod slide;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::core::cache::{CacheConfig, PrivateCache, PrivateCacheBudget};
use crate::core::file_identity::FileIdentity;
use crate::core::hash::{dataset_id_from_quickhash, Quickhash1};
use crate::core::limits::read_to_end_bounded;
use crate::core::registry::{
    BackendOpenConfig, ConfiguredDatasetReader, ConfiguredFormatProbe, ConfiguredProbeCache,
    ConservativeManagedReader, DatasetReader, FormatProbe, ManagedSlideReader, OpenBudget,
    ProbeConfidence, ProbeResult, SlideReader,
};
use crate::core::types::*;
use crate::decode::jpeg::{jpeg_dimensions, JpegTileGeometry};
use crate::error::WsiError;
use crate::formats::caches::AssociatedImageCache;
use crate::formats::companion_path::resolve_companion_file;
use crate::properties::Properties;
use j2k_jpeg::{
    DecodeRequest as J2kJpegDecodeRequest, Decoder as J2kJpegDecoder, Downscale as J2kDownscale,
    PixelFormat as J2kPixelFormat, Rect as J2kRect,
};

pub(in crate::formats) use ini::key_file_properties;
use ini::{parse_vms_ini_with_budget, GROUP_VMS, KEY_NUM_JPEG_COLS, KEY_NUM_JPEG_ROWS};
use model::VmsSlide;
use slide::VmsReader;

pub(crate) struct HamamatsuVmsBackend {
    probe_cache: ConfiguredProbeCache<VmsSlide>,
}

impl HamamatsuVmsBackend {
    pub(crate) fn new() -> Self {
        Self {
            probe_cache: ConfiguredProbeCache::new(),
        }
    }
}

impl Default for HamamatsuVmsBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FormatProbe for HamamatsuVmsBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        self.probe_with_config(path, BackendOpenConfig::deterministic())
    }
}

impl ConfiguredFormatProbe for HamamatsuVmsBackend {
    fn probe_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<ProbeResult, WsiError> {
        let probe_budget = OpenBudget::new(config.limits);
        let ini = match parse_vms_ini_with_budget(path, probe_budget.as_ref()) {
            Ok(ini) => ini,
            Err(_) => {
                return Ok(ProbeResult::not_detected(""));
            }
        };
        let Some(group) = ini.groups.get(GROUP_VMS) else {
            return Ok(ProbeResult::not_detected(""));
        };
        let cols = group
            .get(KEY_NUM_JPEG_COLS)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        let rows = group
            .get(KEY_NUM_JPEG_ROWS)
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0);
        if cols == 0 || rows == 0 {
            return Ok(ProbeResult::not_detected(""));
        }

        let key = FileIdentity::from_path(path)?;
        if self.probe_cache.get(&key, config).is_none() {
            let slide = Arc::new(VmsSlide::parse_with_config(path, config)?);
            self.probe_cache.insert(key, config, slide);
        }
        Ok(ProbeResult::detected(
            "hamamatsu",
            ProbeConfidence::Definite,
        ))
    }
}

impl DatasetReader for HamamatsuVmsBackend {
    fn open(&self, path: &Path) -> Result<Box<dyn SlideReader>, WsiError> {
        let reader = self.open_with_config(path, BackendOpenConfig::deterministic())?;
        Ok(reader)
    }
}

impl ConfiguredDatasetReader for HamamatsuVmsBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        let slide = self
            .probe_cache
            .take_or_parse(path, config, || VmsSlide::parse_with_config(path, config))?;
        Ok(Box::new(ConservativeManagedReader::builtin(
            Box::new(VmsReader { slide }),
            config.limits.encoded_unit_bytes(),
        )))
    }
}
