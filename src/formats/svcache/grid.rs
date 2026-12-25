// The `svcache` binary compiles this file too, so window selections and stored
// tile indexes use the same grid. Import only types the public API exports.
use super::{Level, TileLayout};

const DEFAULT_TILE_SIZE: u32 = 256;

/// Tile width, tile height, tiles across and tiles down of a cached level, or
/// `None` for a layout this crate does not know.
pub(super) fn cache_grid(level: &Level) -> Option<(u32, u32, u64, u64)> {
    // Levels without a stored regular grid are cached as display tiles.
    let (width, height) = match level.tile_layout {
        TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } => return Some((tile_width, tile_height, tiles_across, tiles_down)),
        TileLayout::WholeLevel { width, height, .. } => (width, height),
        TileLayout::Irregular { .. } => level.dimensions,
        // The binary needs this arm because `TileLayout` is non-exhaustive there.
        #[allow(unreachable_patterns)]
        _ => return None,
    };
    let tile_size = u64::from(DEFAULT_TILE_SIZE);
    Some((
        DEFAULT_TILE_SIZE,
        DEFAULT_TILE_SIZE,
        width.div_ceil(tile_size),
        height.div_ceil(tile_size),
    ))
}
