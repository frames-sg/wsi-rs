use super::*;
use crate::core::registry::OpenBudget;

pub(crate) struct DicomBackend {
    pub(super) probe_cache: ConfiguredProbeCache<DicomSlide>,
}

impl DicomBackend {
    pub(crate) fn new() -> Self {
        Self {
            probe_cache: ConfiguredProbeCache::new(),
        }
    }

    fn parse_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Arc<DicomSlide>, WsiError> {
        Ok(Arc::new(DicomSlide::parse_with_config(path, config)?))
    }
}

impl Default for DicomBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FormatProbe for DicomBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        self.probe_with_config(path, BackendOpenConfig::deterministic())
    }
}

impl ConfiguredFormatProbe for DicomBackend {
    fn probe_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<ProbeResult, WsiError> {
        let key = FileIdentity::from_path(path)?;
        if self.probe_cache.get(&key, config).is_some() {
            return Ok(ProbeResult::detected("dicom", ProbeConfidence::Definite));
        }
        if path.is_dir() {
            return match self.parse_with_config(path, config) {
                Ok(slide) => {
                    self.probe_cache.insert(key, config, slide);
                    Ok(ProbeResult::detected("dicom", ProbeConfidence::Definite))
                }
                Err(WsiError::UnsupportedFormat(_)) => Ok(ProbeResult::not_detected("")),
                Err(err) => Err(err),
            };
        }
        let budget = OpenBudget::new(config.limits);
        match parse_metadata_object_with_budget(path, budget.as_ref()) {
            Ok(meta) => {
                let slide = Arc::new(DicomSlide::parse_selected_metadata_with_config(
                    path,
                    config,
                    budget.as_ref(),
                    meta,
                )?);
                self.probe_cache.insert(key, config, slide);
                Ok(ProbeResult::detected("dicom", ProbeConfidence::Definite))
            }
            Err(_) => Ok(ProbeResult::not_detected("")),
        }
    }
}

impl ConfiguredDatasetReader for DicomBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        let slide = self
            .probe_cache
            .take_or_parse(path, config, || DicomSlide::parse_with_config(path, config))?;
        Ok(Box::new(DicomReader { slide }))
    }
}
