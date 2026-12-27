use std::sync::Arc;

use crate::core::cache::{CacheKey, TileCache};
use crate::core::read_control::check_cancelled_opt;
use crate::core::registry::SlideReader;
use crate::core::types::{
    ColorSpace, CpuTile, CpuTileData, CpuTileLayout, RegionRequest, SampleType, TileHit,
};
use crate::error::WsiError;

use super::fractional_u8::{
    blit_alpha_source_saturating_u8, blit_fractional_saturating_u8, blit_premultiplied_rgba,
    contract_pixman_unorm8, is_alpha_source, unpremultiply_u8, RgbaBandScratch,
};
use super::integral::{
    blit_integral_rgb_into_rgba, blit_integral_rgb_saturating_rgba, blit_integral_samples,
    compose_dense_integral_rgb_argb32, has_integral_position, hit_covers_output, is_integral_hit,
    try_compose_dense_integral_u8_region, IntegralClip,
};
use super::output::{
    checked_region_pixels_usize, checked_total_samples, metadata_probe_coordinate,
    zero_sample_buffer_from_series, zero_sample_buffer_from_template, zero_sample_data,
};
use super::plan::RegionReadPlan;
use super::resolution::RegionTileResolver;

pub(crate) fn composite_region_from_source<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &RegionRequest,
    max_region_pixels: u64,
) -> Result<CpuTile, WsiError> {
    let plan = RegionReadPlan::new(source.dataset(), req, None, max_region_pixels)?;
    composite_region_from_plan(source, cache, req, plan, &[], None)
}

fn plan_cache_keys<'a>(
    dataset_id: crate::core::types::DatasetId,
    req: &'a RegionRequest,
    hits: &'a [TileHit],
) -> impl Iterator<Item = CacheKey> + 'a {
    hits.iter()
        .map(move |hit| CacheKey::from_region_tile(dataset_id, req, hit.col, hit.row))
}

/// A scheduling hint only. Entries can evict before composition resolves them.
pub(in crate::core::registry) fn region_plan_is_cached(
    cache: &TileCache,
    dataset_id: crate::core::types::DatasetId,
    req: &RegionRequest,
    plan: &RegionReadPlan<'_>,
) -> bool {
    cache.contains_keys(plan_cache_keys(dataset_id, req, &plan.hits))
}

/// Compose small source units in bounded batches. The caller must fit every
/// batch's source buffers within its admitted region staging reservation.
///
/// An incomplete region composes on one pool worker, and its source decodes
/// units in order there, so concurrent regions each occupy one worker rather
/// than queueing behind each other's units.
pub(crate) fn composite_region_from_source_in_batches<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &RegionRequest,
    max_region_pixels: u64,
    batch_size: usize,
) -> Result<CpuTile, WsiError> {
    let plan = RegionReadPlan::new(source.dataset(), req, None, max_region_pixels)?;
    let dataset_id = source.dataset().id;
    let cached = cache.is_some_and(|cache| region_plan_is_cached(cache, dataset_id, req, &plan));
    let compose = || {
        let batch_ends = first_then_chunked_batch_ends(plan.hits.len(), batch_size);
        composite_region_from_plan(source, cache, req, plan, &batch_ends, None)
    };
    if cached {
        // A tile evicted since the check decodes on this thread.
        compose()
    } else {
        crate::core::batch::install_codec_cpu(compose)
    }
}

impl RegionReadPlan<'_> {
    pub(in crate::core::registry) fn compose(
        &self,
        tiles: &[Arc<CpuTile>],
    ) -> Result<CpuTile, WsiError> {
        compose_region_tiles(
            &self.hits,
            tiles,
            self.output_width,
            self.output_height,
            self.preserve_alpha,
        )
    }
}

/// Returns `false` without writing when any tile is uncached or
/// [`compose_dense_integral_rgb_argb32`] declines the region.
pub(in crate::core::registry) fn compose_cached_region_argb32<T: SlideReader + ?Sized>(
    source: &T,
    cache: &TileCache,
    req: &RegionRequest,
    plan: &RegionReadPlan<'_>,
    destination: &mut [u32],
) -> Result<bool, WsiError> {
    // Placement is known before any cache lookup.
    if plan.hits.is_empty() || !plan.hits.iter().all(has_integral_position) {
        return Ok(false);
    }
    let Some(tiles) = cache.get_complete(plan_cache_keys(source.dataset().id, req, &plan.hits))
    else {
        return Ok(false);
    };
    for tile in &tiles {
        tile.validate_invariants()?;
    }
    compose_dense_integral_rgb_argb32(
        &plan.hits,
        &tiles,
        plan.output_width,
        plan.output_height,
        destination,
    )
}

pub(in crate::core::registry) fn composite_region_from_plan<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &RegionRequest,
    plan: RegionReadPlan<'_>,
    batch_ends: &[usize],
    control: Option<&crate::ReadControl>,
) -> Result<CpuTile, WsiError> {
    let resolver = RegionTileResolver::new(source, cache, req, control);
    if plan.hits.is_empty() {
        return compose_empty_region(&resolver, req, &plan);
    }
    if batch_ends.len() <= 1 {
        return plan.compose(&resolver.resolve(&plan.hits)?);
    }
    if let Some(tiles) = cache
        .and_then(|cache| cache.get_complete(plan_cache_keys(source.dataset().id, req, &plan.hits)))
    {
        // Resident tiles need no decoder staging, so use the dense compositor.
        return plan.compose(&tiles);
    }
    let mut composer = None;
    let mut start = 0;
    for &end in batch_ends {
        check_cancelled_opt(control)?;
        let hits = &plan.hits[start..end];
        let tiles = resolver.resolve(hits)?;
        if composer.is_none() {
            composer = Some(RegionComposer::new(
                plan.output_width,
                plan.output_height,
                tiles[0].as_ref(),
                plan.preserve_alpha,
                &plan.hits,
            )?);
        }
        let composer = composer.as_mut().expect("first batch initialized composer");
        for (hit, tile) in hits.iter().zip(&tiles) {
            composer.blit(hit, tile.as_ref())?;
        }
        start = end;
    }
    composer
        .expect("nonempty batch plan initialized composer")
        .finish()
}

/// Batch ends that resolve the first unit alone, since it sizes the output,
/// and the rest `batch_size` at a time.
fn first_then_chunked_batch_ends(hit_count: usize, batch_size: usize) -> Vec<usize> {
    if hit_count == 0 {
        return Vec::new();
    }
    let batch_size = batch_size.max(1);
    std::iter::once(1)
        .chain(
            (1..hit_count)
                .step_by(batch_size)
                .map(|start| start.saturating_add(batch_size).min(hit_count)),
        )
        .collect()
}

fn compose_empty_region<T: SlideReader + ?Sized>(
    resolver: &RegionTileResolver<'_, T>,
    req: &RegionRequest,
    plan: &RegionReadPlan<'_>,
) -> Result<CpuTile, WsiError> {
    let (width, height) = (plan.output_width, plan.output_height);
    let level = &plan.series.levels[req.level.get() as usize];
    let template = match metadata_probe_coordinate(&level.tile_layout) {
        Some((col, row)) => match resolver.resolve_one(col, row) {
            Err(WsiError::Cancelled) => return Err(WsiError::Cancelled),
            result => result.ok(),
        },
        None => None,
    };
    let sample_type = template
        .as_ref()
        .map_or(plan.series.sample_type, |tile| tile.data.sample_type());
    if plan.preserve_alpha && sample_type == SampleType::Uint8 {
        // Zeros in the tiles' own color space would read as opaque black, or green in YCbCr.
        let total_samples = checked_total_samples(width, height, 4)?;
        return Ok(CpuTile {
            width,
            height,
            channels: 4,
            color_space: ColorSpace::Rgba,
            layout: CpuTileLayout::Interleaved,
            data: zero_sample_data(total_samples, SampleType::Uint8),
        });
    }
    match template {
        Some(template) => zero_sample_buffer_from_template(width, height, template.as_ref()),
        None => zero_sample_buffer_from_series(width, height, plan.series),
    }
}

fn compose_region_tiles(
    hits: &[TileHit],
    hit_tiles: &[Arc<CpuTile>],
    width: u32,
    height: u32,
    preserve_alpha: bool,
) -> Result<CpuTile, WsiError> {
    if hits.len() != hit_tiles.len() || hit_tiles.is_empty() {
        return Err(WsiError::BackendContract {
            context: "region compositor tile resolution",
            expected: hits.len(),
            actual: hit_tiles.len(),
        });
    }
    for tile in hit_tiles {
        tile.validate_invariants()?;
    }
    let first_tile = &hit_tiles[0];

    if first_tile.layout == CpuTileLayout::Planar {
        return Err(WsiError::DisplayConversion(
            "planar compositing not supported".into(),
        ));
    }
    if hits.iter().all(is_integral_hit)
        && hit_tiles
            .iter()
            .any(|tile| tile.channels == 3 && tile.color_space == ColorSpace::Rgb)
    {
        if let Some(alpha_tile) = hit_tiles.iter().find(|tile| is_alpha_source(tile)) {
            return compose_general_region(
                hits,
                hit_tiles,
                width,
                height,
                alpha_tile,
                preserve_alpha,
            );
        }
    }
    if composes_alpha_sources(hits, hit_tiles.iter().map(Arc::as_ref)) {
        return compose_general_region(
            hits,
            hit_tiles,
            width,
            height,
            first_tile.as_ref(),
            preserve_alpha,
        );
    }

    let out_channels = first_tile.channels;
    let out_color_space = first_tile.color_space.clone();
    let out_layout = first_tile.layout;
    if hits.len() == 1 && hit_covers_output(&hits[0], first_tile.as_ref(), width, height) {
        return Ok(first_tile.as_ref().clone());
    }
    if let Some(tile) = try_compose_dense_integral_u8_region(
        hits,
        hit_tiles,
        width,
        height,
        out_channels,
        &out_color_space,
        out_layout,
    )? {
        return Ok(tile);
    }

    compose_general_region(
        hits,
        hit_tiles,
        width,
        height,
        first_tile.as_ref(),
        preserve_alpha,
    )
}

fn compose_general_region(
    hits: &[TileHit],
    hit_tiles: &[Arc<CpuTile>],
    width: u32,
    height: u32,
    template: &CpuTile,
    preserve_alpha: bool,
) -> Result<CpuTile, WsiError> {
    let mut composer = RegionComposer::new(width, height, template, preserve_alpha, hits)?;
    for (hit, tile) in hits.iter().zip(hit_tiles) {
        composer.blit(hit, tile.as_ref())?;
    }
    composer.finish()
}

struct RegionComposer {
    width: u32,
    height: u32,
    channels: u16,
    color_space: ColorSpace,
    layout: CpuTileLayout,
    shape: CompositionShape,
    out_data: CpuTileData,
    alpha_buffer: Option<Vec<f32>>,
    preserve_alpha: bool,
    pixman_compatible: bool,
    direct_rgba: bool,
    rgba_needs_unpremultiply: bool,
    rgba_scratch: RgbaBandScratch,
    // Streaming reads can encounter their first RGBA tile after opaque RGB.
    // Retain only painted rectangles so promotion preserves transparent gaps.
    integral_rgb_regions: Option<Vec<IntegralClip>>,
}

impl RegionComposer {
    fn new(
        width: u32,
        height: u32,
        template: &CpuTile,
        preserve_alpha: bool,
        hits: &[TileHit],
    ) -> Result<Self, WsiError> {
        template.validate_invariants()?;
        if template.layout == CpuTileLayout::Planar {
            return Err(WsiError::DisplayConversion(
                "planar compositing not supported".into(),
            ));
        }
        let u8_samples = matches!(template.data, CpuTileData::U8(_));
        if preserve_alpha && !u8_samples {
            return Err(WsiError::DisplayConversion(
                "compositing with subpixel coverage requires 8-bit samples".into(),
            ));
        }
        // Ordinary region reads copy wider samples at rounded tile positions.
        let pixman_compatible = u8_samples && hits.iter().any(|hit| hit.cairo_fixed_dest.is_some());
        let direct_rgba = pixman_compatible
            && preserve_alpha
            && hits.iter().all(|hit| hit.cairo_fixed_dest.is_some())
            && ((template.channels == 3 && template.color_space == ColorSpace::Rgb)
                || is_alpha_source(template));
        // An alpha-source template still composes RGB color plus coverage.
        let (channels, color_space) = if direct_rgba {
            (4, ColorSpace::Rgba)
        } else if pixman_compatible && is_alpha_source(template) {
            (3, ColorSpace::Rgb)
        } else {
            (template.channels, template.color_space.clone())
        };
        let shape = CompositionShape {
            width: width as usize,
            height: height as usize,
            channels: usize::from(channels),
        };
        let total_samples = checked_total_samples(width, height, channels)?;
        let out_data = zero_sample_data(total_samples, template.data.sample_type());
        let alpha_buffer = if pixman_compatible && !direct_rgba {
            Some(vec![0.0f32; checked_region_pixels_usize(width, height)?])
        } else {
            None
        };
        let integral_rgb_regions = (template.channels == 3
            && template.color_space == ColorSpace::Rgb
            && matches!(template.data, CpuTileData::U8(_))
            && hits.iter().all(is_integral_hit))
        .then(Vec::new);
        Ok(Self {
            width,
            height,
            channels,
            color_space,
            layout: template.layout,
            shape,
            out_data,
            alpha_buffer,
            preserve_alpha,
            pixman_compatible,
            direct_rgba,
            rgba_needs_unpremultiply: false,
            rgba_scratch: RgbaBandScratch::default(),
            integral_rgb_regions,
        })
    }

    fn promote_integral_rgb_to_rgba(&mut self) -> Result<(), WsiError> {
        let total_samples = checked_total_samples(self.width, self.height, 4)?;
        let CpuTileData::U8(bytes) = &mut self.out_data else {
            unreachable!("integral RGB promotion requires u8 storage");
        };
        let bytes = Arc::make_mut(bytes);
        bytes.resize(total_samples, 0);
        for pixel in (0..total_samples / 4).rev() {
            let rgb = [bytes[pixel * 3], bytes[pixel * 3 + 1], bytes[pixel * 3 + 2]];
            bytes[pixel * 4..pixel * 4 + 3].copy_from_slice(&rgb);
            bytes[pixel * 4 + 3] = 0;
        }
        for clip in self
            .integral_rgb_regions
            .take()
            .expect("integral RGB promotion retains painted rectangles")
        {
            for y in clip.y0..clip.y1 {
                let start = (y * self.shape.width + clip.x0) * 4;
                let end = (y * self.shape.width + clip.x1) * 4;
                for pixel in bytes[start..end].as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
        }
        self.channels = 4;
        self.color_space = ColorSpace::Rgba;
        self.shape.channels = 4;
        Ok(())
    }

    fn blit(&mut self, hit: &TileHit, tile: &CpuTile) -> Result<(), WsiError> {
        tile.validate_invariants()?;
        if self.integral_rgb_regions.is_some() && is_alpha_source(tile) {
            self.promote_integral_rgb_to_rgba()?;
        }
        if !self.pixman_compatible
            && self.channels == 4
            && self.color_space == ColorSpace::Rgba
            && is_integral_hit(hit)
            && tile.channels == 3
            && tile.color_space == ColorSpace::Rgb
            && tile.layout == CpuTileLayout::Interleaved
        {
            if let (CpuTileData::U8(out), CpuTileData::U8(source)) =
                (&mut self.out_data, &tile.data)
            {
                blit_integral_rgb_into_rgba(
                    Arc::make_mut(out).as_mut_slice(),
                    source,
                    tile,
                    hit,
                    self.shape,
                );
                return Ok(());
            }
        }
        if self.direct_rgba {
            let CpuTileData::U8(out) = &mut self.out_data else {
                unreachable!()
            };
            let out = Arc::make_mut(out);
            if !self.rgba_needs_unpremultiply
                && tile.channels == 3
                && tile.color_space == ColorSpace::Rgb
                && tile.layout == CpuTileLayout::Interleaved
            {
                let integral = hit
                    .cairo_fixed_dest
                    .filter(|(x, y)| x.fract() == 0.0 && y.fract() == 0.0);
                if let (Some(source), Some((x, y))) = (tile.as_u8(), integral) {
                    blit_integral_rgb_saturating_rgba(
                        out,
                        (self.width, self.height),
                        source,
                        tile,
                        (x as i64, y as i64),
                    );
                    return Ok(());
                }
            }
            self.rgba_needs_unpremultiply = true;
            return blit_premultiplied_rgba(out, tile, hit, self.shape, &mut self.rgba_scratch);
        }
        if self.pixman_compatible
            && self.channels == 3
            && self.color_space == ColorSpace::Rgb
            && is_alpha_source(tile)
        {
            let (CpuTileData::U8(out), Some(alpha)) =
                (&mut self.out_data, self.alpha_buffer.as_mut())
            else {
                return Err(WsiError::DisplayConversion(
                    "alpha-source composition requires u8 pixels and alpha state".into(),
                ));
            };
            let out = Arc::make_mut(out).as_mut_slice();
            return blit_alpha_source_saturating_u8(out, alpha, tile, hit, self.shape);
        }
        if tile.data.sample_type() != self.out_data.sample_type() {
            return Err(WsiError::DisplayConversion(
                "tile sample type mismatch during compositing".into(),
            ));
        }
        if tile.channels != self.channels {
            return Err(WsiError::DisplayConversion(
                "tile channel count mismatch during compositing".into(),
            ));
        }
        if tile.color_space != self.color_space {
            return Err(WsiError::DisplayConversion(
                "tile color space mismatch during compositing".into(),
            ));
        }
        if tile.layout != self.layout {
            return Err(WsiError::DisplayConversion(
                "tile layout mismatch during compositing".into(),
            ));
        }
        blit_region_tile(
            &mut self.out_data,
            self.alpha_buffer.as_mut(),
            tile,
            hit,
            self.shape,
        )?;
        if let Some(regions) = &mut self.integral_rgb_regions {
            if let Some(clip) = IntegralClip::of_hit(tile, hit, self.shape) {
                regions.push(clip);
            }
        }
        Ok(())
    }

    fn finish(mut self) -> Result<CpuTile, WsiError> {
        if self.rgba_needs_unpremultiply {
            let CpuTileData::U8(out) = &mut self.out_data else {
                unreachable!()
            };
            super::fractional_u8::unpremultiply_rgba(Arc::make_mut(out).as_mut_slice());
        }
        if self.pixman_compatible && !self.direct_rgba {
            let (CpuTileData::U8(out), Some(alpha)) =
                (&mut self.out_data, self.alpha_buffer.as_deref())
            else {
                return Err(WsiError::DisplayConversion(
                    "Pixman-compatible composition requires u8 pixels and alpha state".into(),
                ));
            };
            unpremultiply_u8(
                Arc::make_mut(out).as_mut_slice(),
                alpha,
                self.shape.channels,
            );
        }

        let tile = CpuTile {
            width: self.width,
            height: self.height,
            channels: self.channels,
            color_space: self.color_space,
            layout: self.layout,
            data: self.out_data,
        };
        if !self.preserve_alpha || !self.pixman_compatible || self.direct_rgba {
            return Ok(tile);
        }

        let alpha = self
            .alpha_buffer
            .expect("Pixman-compatible composition has alpha state");
        let mut rgba = tile.into_rgba()?.into_raw();
        for (pixel, alpha) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(alpha) {
            match contract_pixman_unorm8(alpha) {
                // Uncovered zero samples convert to green in YCbCr.
                0 => *pixel = [0; 4],
                alpha => pixel[3] = alpha,
            }
        }
        Ok(CpuTile {
            width: self.width,
            height: self.height,
            channels: 4,
            color_space: ColorSpace::Rgba,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(rgba),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct CompositionShape {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) channels: usize,
}

fn blit_region_tile(
    out_data: &mut CpuTileData,
    alpha_buffer: Option<&mut Vec<f32>>,
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
) -> Result<(), WsiError> {
    match (out_data, &tile.data) {
        (CpuTileData::U8(out), CpuTileData::U8(tile_data)) => {
            let out = Arc::make_mut(out);
            if is_integral_hit(hit) {
                blit_integral_samples(out, tile_data.as_slice(), tile, hit, shape);
            } else {
                let alpha = alpha_buffer.ok_or_else(|| {
                    WsiError::DisplayConversion(
                        "fractional compositing alpha buffer missing".into(),
                    )
                })?;
                blit_fractional_saturating_u8(out, alpha, tile_data.as_slice(), tile, hit, shape);
            }
        }
        (CpuTileData::U16(out), CpuTileData::U16(tile_data)) => blit_integral_samples(
            Arc::make_mut(out).as_mut_slice(),
            tile_data.as_slice(),
            tile,
            hit,
            shape,
        ),
        (CpuTileData::F32(out), CpuTileData::F32(tile_data)) => blit_integral_samples(
            Arc::make_mut(out).as_mut_slice(),
            tile_data.as_slice(),
            tile,
            hit,
            shape,
        ),
        _ => {
            return Err(WsiError::DisplayConversion(
                "tile sample type mismatch during compositing".into(),
            ));
        }
    }
    Ok(())
}

/// Whether Pixman-compatible composition will treat any tile's straight alpha
/// as coverage, which rules out copying tiles into the output.
fn composes_alpha_sources<'a>(
    hits: &[TileHit],
    tiles: impl IntoIterator<Item = &'a CpuTile>,
) -> bool {
    hits.iter().any(|hit| hit.cairo_fixed_dest.is_some()) && tiles.into_iter().any(is_alpha_source)
}

#[cfg(test)]
#[path = "region/tests.rs"]
mod composition_tests;

#[cfg(test)]
#[path = "region/tests/coalescing.rs"]
mod coalescing_tests;
