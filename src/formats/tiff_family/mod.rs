pub(crate) mod container;
pub(crate) mod error;
pub(crate) mod icc;
pub(crate) mod layout;
pub(crate) mod pixel_access;
#[cfg(test)]
pub(crate) mod test_support;

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use crate::core::file_identity::FileIdentity;
#[cfg(test)]
use crate::core::registry::SlideReader;
use crate::core::registry::{
    BackendOpenConfig, ConfiguredDatasetReader, ConfiguredFormatProbe, ConfiguredProbeCache,
    FormatProbe, ManagedSlideReader, OpenBudget, ProbeConfidence, ProbeResult,
};
use crate::core::types::{ColorSpace, SampleType};
use crate::error::WsiError;
use tracing::debug;

use self::container::TiffContainer;
use self::layout::aperio::AperioInterpreter;
use self::layout::argos::ArgosInterpreter;
use self::layout::generic::GenericTiffInterpreter;
use self::layout::huron::HuronInterpreter;
use self::layout::leica::LeicaInterpreter;
use self::layout::ndpi::NdpiInterpreter;
use self::layout::ome::OmeTiffInterpreter;
use self::layout::philips::PhilipsInterpreter;
use self::layout::trestle::TrestleInterpreter;
use self::layout::ventana::VentanaInterpreter;
use self::layout::TiffLayoutInterpreter;
use self::pixel_access::TiffPixelReader;

/// Probing parses the entire IFD chain, so the container is cached for the open that follows.
pub(crate) struct TiffFamilyBackend {
    probe_cache: ConfiguredProbeCache<TiffContainer>,
    interpreters: Vec<Box<dyn TiffLayoutInterpreter>>,
}

impl TiffFamilyBackend {
    pub(crate) fn new() -> Self {
        Self {
            // Retain only the most recent detect-only parse so repeated vendor probes cannot pin
            // many hostile 128 MiB metadata/index budgets.
            probe_cache: ConfiguredProbeCache::new(),
            interpreters: vec![
                Box::new(NdpiInterpreter),
                Box::new(ArgosInterpreter),
                Box::new(HuronInterpreter),
                Box::new(AperioInterpreter),
                Box::new(LeicaInterpreter),
                Box::new(PhilipsInterpreter),
                Box::new(TrestleInterpreter),
                Box::new(VentanaInterpreter),
                Box::new(OmeTiffInterpreter),
                Box::new(GenericTiffInterpreter), // must be last because it matches without vendor markers
            ],
        }
    }

    fn find_interpreter(&self, container: &TiffContainer) -> Option<&dyn TiffLayoutInterpreter> {
        self.interpreters
            .iter()
            .find(|i| i.detect(container))
            .map(|i| i.as_ref())
    }
}

impl FormatProbe for TiffFamilyBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        self.probe_with_config(path, BackendOpenConfig::deterministic())
    }
}

impl ConfiguredFormatProbe for TiffFamilyBackend {
    fn probe_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<ProbeResult, WsiError> {
        // Files that are not valid TIFF report no detection so other backends can probe them.
        let budget = OpenBudget::new(config.limits);
        let container = match TiffContainer::open_with_budget(path, budget) {
            Ok(c) => c,
            Err(err) => {
                if matches!(err, error::TiffParseError::ResourceLimit { .. })
                    || container::is_ndpi_extension(path)
                {
                    return Err(err.into_wsi_error(path));
                }
                return Ok(ProbeResult::not_detected(""));
            }
        };

        if let Some(interp) = self.find_interpreter(&container) {
            let vendor = interp.vendor_name().to_string();
            let key = FileIdentity::from_path(path)?;
            self.probe_cache.insert(key, config, Arc::new(container));

            Ok(ProbeResult::detected(vendor, ProbeConfidence::Definite))
        } else {
            Ok(ProbeResult::not_detected(""))
        }
    }
}

impl ConfiguredDatasetReader for TiffFamilyBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        let started = Instant::now();
        let mut cache_hit = true;
        let container = self.probe_cache.take_or_parse(path, config, || {
            cache_hit = false;
            let budget = OpenBudget::new(config.limits);
            TiffContainer::open_with_budget(path, budget).map_err(|e| e.into_wsi_error(path))
        })?;

        let interpreter = self.find_interpreter(&container).ok_or_else(|| {
            WsiError::UnsupportedFormat(format!(
                "no TIFF layout interpreter detected for: {}",
                path.display(),
            ))
        })?;

        let interpret_started = Instant::now();
        let layout = interpreter
            .interpret(&container)
            .map_err(|e| e.into_wsi_error(path))?;

        debug!(
            path = %path.display(),
            vendor = interpreter.vendor_name(),
            cache_hit,
            interpret_elapsed_ms = interpret_started.elapsed().as_secs_f64() * 1000.0,
            open_elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "interpreted TIFF dataset layout"
        );

        let reader = TiffPixelReader::new_with_cache_config(container, layout, config.cache_config);
        Ok(Box::new(reader))
    }
}

/// What a chunky tile of raw samples decodes to, or `None` if the reader does not
/// support the combination of tags. The reader inverts MinIsWhite (photometric 0)
/// integers, so they count as grayscale.
fn raw_sample_layout(
    bits: u64,
    format: u64,
    samples: u32,
    photometric: u32,
) -> Option<(SampleType, ColorSpace)> {
    match (bits, format, samples, photometric) {
        // Some NDPI associated images tag one-channel samples as RGB (photometric 2).
        (8, 1, 1, 0..=2) => Some((SampleType::Uint8, ColorSpace::Grayscale)),
        (8, 1, 3, 2) => Some((SampleType::Uint8, ColorSpace::Rgb)),
        (8, 1, 3, 6) => Some((SampleType::Uint8, ColorSpace::YCbCr)),
        (16, 1, 1, 0..=2) => Some((SampleType::Uint16, ColorSpace::Grayscale)),
        (16, 1, 3, 2) => Some((SampleType::Uint16, ColorSpace::Rgb)),
        (32, 3, 1, _) => Some((SampleType::Float32, ColorSpace::Grayscale)),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
