use super::region::composite_region_from_source;
use super::resolution::resolve_tile_miss;

use crate::core::cache::{CacheKey, TileCache};
use crate::core::registry::{SlideReader, DEFAULT_MAX_REGION_PIXELS};
use crate::core::types::{clipped_display_region, CpuTile, TileRequest, TileViewRequest};
use crate::error::WsiError;

pub(crate) fn read_display_tile_from_source<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &TileViewRequest,
) -> Result<CpuTile, WsiError> {
    let (_, level) = source
        .dataset()
        .level_at_plane(req.scene, req.series, req.level, req.plane)?;
    if let Ok(tile) = level.native_display_tile(req) {
        return read_exact_native_display_tile(source, cache, req, &tile);
    }

    compose_display_tile_fallback(source, cache, req, level.dimensions)
}

fn read_exact_native_display_tile<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &TileViewRequest,
    native: &TileRequest,
) -> Result<CpuTile, WsiError> {
    let started = tracing::enabled!(tracing::Level::DEBUG).then(std::time::Instant::now);
    let (tile, cache_hit) = if let Some(cache) = cache {
        let key = CacheKey::from_tile_request(source.dataset().id, native);
        if let Some(cached) = cache.get(&key) {
            (cached.as_ref().clone(), Some(true))
        } else {
            let tile = resolve_tile_miss(source, Some(cache), key, native, None)?;
            (tile.as_ref().clone(), Some(false))
        }
    } else {
        (source.read_tile_cpu(native)?, None)
    };
    trace_exact_native_display_tile(req, cache.zip(cache_hit), started.as_ref());
    Ok(tile)
}

fn trace_exact_native_display_tile(
    req: &TileViewRequest,
    lookup: Option<(&TileCache, bool)>,
    started: Option<&std::time::Instant>,
) {
    let Some(started) = started else {
        return;
    };

    match lookup {
        None => tracing::debug!(
            scene = req.scene.get(),
            series = req.series.get(),
            level = req.level.get(),
            col = req.col,
            row = req.row,
            tile_width = req.tile_width,
            tile_height = req.tile_height,
            cache_enabled = false,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "wsi display tile read exact native tile"
        ),
        Some((cache, cache_hit)) => {
            let stats = cache.stats();
            tracing::debug!(
                scene = req.scene.get(),
                series = req.series.get(),
                level = req.level.get(),
                col = req.col,
                row = req.row,
                tile_width = req.tile_width,
                tile_height = req.tile_height,
                cache_hit,
                cache_entries = stats.entries,
                cache_current_bytes = stats.current_bytes,
                cache_capacity_bytes = stats.capacity_bytes,
                cache_evictions = stats.evictions,
                cache_rejected_oversize = stats.rejected_oversize,
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                "wsi display tile read exact native tile"
            );
        }
    }
}

fn compose_display_tile_fallback<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &TileViewRequest,
    level_dimensions: (u64, u64),
) -> Result<CpuTile, WsiError> {
    let clipped = clipped_display_region(req, level_dimensions)
        .ok_or_else(|| WsiError::display_tile_read(req, "display tile origin out of bounds"))?;
    let started = tracing::enabled!(tracing::Level::DEBUG).then(std::time::Instant::now);
    let result = composite_region_from_source(source, cache, &clipped, DEFAULT_MAX_REGION_PIXELS);
    trace_display_tile_composition(req, &result, started.as_ref());
    result
}

fn trace_display_tile_composition(
    req: &TileViewRequest,
    result: &Result<CpuTile, WsiError>,
    started: Option<&std::time::Instant>,
) {
    let Some(started) = started else {
        return;
    };
    match result {
        Ok(tile) => tracing::debug!(
            scene = req.scene.get(),
            series = req.series.get(),
            level = req.level.get(),
            col = req.col,
            row = req.row,
            tile_width = req.tile_width,
            tile_height = req.tile_height,
            output_width = tile.width,
            output_height = tile.height,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "wsi display tile composed from source tiles"
        ),
        Err(err) => tracing::debug!(
            scene = req.scene.get(),
            series = req.series.get(),
            level = req.level.get(),
            col = req.col,
            row = req.row,
            tile_width = req.tile_width,
            tile_height = req.tile_height,
            error = %err,
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "wsi display tile composition failed"
        ),
    }
}
