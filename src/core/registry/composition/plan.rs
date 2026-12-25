use crate::core::types::{Dataset, RegionRequest, Series, TileHit};
use crate::error::WsiError;

pub(in crate::core::registry) struct RegionReadPlan<'a> {
    pub(in crate::core::registry) series: &'a Series,
    pub(in crate::core::registry) hits: Vec<TileHit>,
    pub(in crate::core::registry) output_width: u32,
    pub(in crate::core::registry) output_height: u32,
    pub(in crate::core::registry) preserve_alpha: bool,
}

impl<'a> RegionReadPlan<'a> {
    /// `origin_px` overrides the request's whole-pixel origin with a fractional
    /// one and keeps tile coverage as alpha.
    pub(in crate::core::registry) fn new(
        dataset: &'a Dataset,
        request: &RegionRequest,
        origin_px: Option<(f64, f64)>,
        max_region_pixels: u64,
    ) -> Result<Self, WsiError> {
        let (series, level) =
            dataset.level_at_plane(request.scene, request.series, request.level, request.plane)?;
        let (output_width, output_height) = request.size_px;
        check_region_pixel_limit(output_width, output_height, max_region_pixels)?;
        let layout = &level.tile_layout;
        let hits = match origin_px {
            Some((x, y)) => layout.tiles_for_fractional_region(x, y, output_width, output_height),
            None => {
                let (x, y) = request.origin_px;
                layout.tiles_for_region(x, y, output_width, output_height)
            }
        };
        Ok(Self {
            series,
            hits,
            output_width,
            output_height,
            preserve_alpha: origin_px.is_some(),
        })
    }
}

fn check_region_pixel_limit(
    width: u32,
    height: u32,
    max_region_pixels: u64,
) -> Result<(), WsiError> {
    let region_pixels = u64::from(width) * u64::from(height);
    if region_pixels > max_region_pixels {
        return Err(WsiError::DisplayConversion(format!(
            "region {}x{} ({} pixels) exceeds maximum of {} pixels",
            width, height, region_pixels, max_region_pixels
        )));
    }
    Ok(())
}
