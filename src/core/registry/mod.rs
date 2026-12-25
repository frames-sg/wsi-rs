use std::path::Path;
use std::sync::{Arc, RwLock};

use crate::core::cache::{CacheConfig, CacheKey, TileCache};
use crate::core::decode_runtime::{DecodeExecutionOptions, DecodeRuntimeReader};
use crate::core::limits::{ReadWork, SlideAdmission};
use crate::core::types::*;
use crate::error::WsiError;

/// Region pixel limit for reads without configured [`SlideLimits`].
pub(crate) const DEFAULT_MAX_REGION_PIXELS: u64 = SlideLimits::default_const().region_pixels();

mod composition;
mod managed;
mod open_config;
mod open_options;
mod probe_cache;
mod registry_impl;
mod slide;
mod traits;

pub use crate::core::limits::{SlideLimitError, SlideLimits};
pub(crate) use composition::{
    cairo_subtile_surface_u8, composite_region_from_source,
    composite_region_from_source_in_batches, crop_interleaved_samples, crop_rgb_interleaved_buffer,
    crop_rgb_interleaved_u8_buffer, read_display_tile_from_source,
};
pub(crate) use managed::ConservativeManagedReader;
pub(crate) use open_config::{BackendOpenConfig, OpenBudget};
pub use open_options::SlideOpenOptions;
pub(crate) use probe_cache::ConfiguredProbeCache;
pub use registry_impl::FormatRegistry;
pub use slide::Slide;
pub(crate) use traits::{
    forward_slide_reader_methods, ConfiguredDatasetReader, ConfiguredFormatProbe,
    ManagedSlideReader,
};
pub use traits::{
    DatasetReader, FormatProbe, ProbeConfidence, ProbeResult, SlideReadContext, SlideReader,
};

#[cfg(test)]
mod tests;
