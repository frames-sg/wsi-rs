mod display;
mod fractional_u8;
mod integral;
mod output;
#[cfg(test)]
#[path = "tests/performance.rs"]
mod performance;
mod plan;
mod region;
mod resolution;
mod subtile;

pub(crate) use display::read_display_tile_from_source;
pub(crate) use output::{
    crop_interleaved_samples, crop_rgb_interleaved_buffer, crop_rgb_interleaved_u8_buffer,
};
pub(super) use plan::RegionReadPlan;
pub(super) use region::{
    compose_cached_region_argb32, composite_region_from_plan, region_plan_is_cached,
};
pub(crate) use region::{composite_region_from_source, composite_region_from_source_in_batches};
pub(super) use resolution::RegionTileResolver;
pub(crate) use subtile::cairo_subtile_surface_u8;
