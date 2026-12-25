use super::*;

/// How tiles are organized at a given level.
#[derive(Debug)]
#[non_exhaustive]
pub enum TileLayout {
    /// Regular grid with a fixed tile size, row-major.
    Regular {
        tile_width: u32,
        tile_height: u32,
        tiles_across: u64,
        tiles_down: u64,
    },
    /// Per-tile offsets (Ventana BIF, some DICOM).
    /// Geometry follows compatibility tilemap semantics and uses floating-point
    /// tile advances/offsets plus conservative extra-tile expansion.
    Irregular {
        tile_advance: (f64, f64),
        /// Extra tiles to consider around the nominal tilemap region, in the
        /// order `(top, bottom, left, right)`.
        extra_tiles: (u32, u32, u32, u32),
        tiles: HashMap<(i64, i64), TileEntry>,
    },
    /// Entire level is one contiguous image (NDPI giant JPEG).
    /// Backend exposes it as a virtual tile grid.
    WholeLevel {
        width: u64,
        height: u64,
        virtual_tile_width: u32,
        virtual_tile_height: u32,
    },
}

fn i64_exclusive_tile_bound(count: u64) -> i128 {
    i128::from(count).min(i128::from(i64::MAX) + 1)
}

/// The level region a display tile covers, clipped to the right and bottom edges.
///
/// A tile starting left of or above the level keeps its negative origin. `None`
/// means the origin lies at or past an edge, or is too large for an `i64`.
pub(crate) fn clipped_display_region(
    req: &TileViewRequest,
    level_dimensions: (u64, u64),
) -> Option<RegionRequest> {
    let (x, width) = clip_display_axis(req.col, req.tile_width, level_dimensions.0)?;
    let (y, height) = clip_display_axis(req.row, req.tile_height, level_dimensions.1)?;
    Some(RegionRequest {
        scene: req.scene,
        series: req.series,
        level: req.level,
        plane: req.plane,
        origin_px: (x, y),
        size_px: (width, height),
    })
}

fn clip_display_axis(index: i64, tile_extent: u32, level_extent: u64) -> Option<(i64, u32)> {
    let origin = i128::from(index) * i128::from(tile_extent);
    let to_edge = i128::from(level_extent) - origin;
    if to_edge <= 0 {
        return None;
    }
    // No tile starting below `i64::MIN` reaches the level, so saturating there
    // changes no pixels.
    let origin = i64::try_from(origin.max(i128::from(i64::MIN))).ok()?;
    let extent = u32::try_from(to_edge).map_or(tile_extent, |edge| edge.min(tile_extent));
    Some((origin, extent))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TileGrid {
    pub(crate) tile_width: u32,
    pub(crate) tile_height: u32,
    pub(crate) tiles_across: u64,
    pub(crate) tiles_down: u64,
}

fn grid_tiles_for_region(grid: TileGrid, x: i64, y: i64, width: u32, height: u32) -> Vec<TileHit> {
    if grid.tile_width == 0 || grid.tile_height == 0 {
        return Vec::new();
    }
    let tile_width = i128::from(grid.tile_width);
    let tile_height = i128::from(grid.tile_height);
    let max_col = i64_exclusive_tile_bound(grid.tiles_across);
    let max_row = i64_exclusive_tile_bound(grid.tiles_down);
    let region_x = i128::from(x);
    let region_y = i128::from(y);
    let region_x2 = region_x + i128::from(width);
    let region_y2 = region_y + i128::from(height);
    let start_col = region_x.div_euclid(tile_width).clamp(0, max_col);
    let start_row = region_y.div_euclid(tile_height).clamp(0, max_row);
    let end_col = ((region_x2 - 1).div_euclid(tile_width) + 1).clamp(0, max_col);
    let end_row = ((region_y2 - 1).div_euclid(tile_height) + 1).clamp(0, max_row);

    let mut hits = Vec::new();
    for row in start_row..end_row {
        for col in start_col..end_col {
            let dest_x = col * tile_width - region_x;
            let dest_y = row * tile_height - region_y;
            if let (Ok(col), Ok(row), Ok(dest_x), Ok(dest_y)) = (
                i64::try_from(col),
                i64::try_from(row),
                i64::try_from(dest_x),
                i64::try_from(dest_y),
            ) {
                hits.push(TileHit {
                    col,
                    row,
                    dest_x,
                    dest_y,
                    dest_x_f64: dest_x as f64,
                    dest_y_f64: dest_y as f64,
                    cairo_fixed_dest: None,
                    cairo_rgb24: false,
                });
            }
        }
    }
    hits
}

fn fractional_grid_tiles_for_region(
    grid: TileGrid,
    (x, y): (f64, f64),
    (width, height): (u32, u32),
) -> Vec<TileHit> {
    let TileGrid {
        tile_width,
        tile_height,
        tiles_across,
        tiles_down,
    } = grid;
    if !x.is_finite()
        || !y.is_finite()
        || tile_width == 0
        || tile_height == 0
        || tiles_across == 0
        || tiles_down == 0
    {
        return Vec::new();
    }

    let tile_width = f64::from(tile_width);
    let tile_height = f64::from(tile_height);
    let start_col = (x / tile_width).floor().max(0.0) as u64;
    let start_row = (y / tile_height).floor().max(0.0) as u64;
    let end_col = ((x + f64::from(width)) / tile_width).ceil().max(0.0) as u64;
    let end_row = ((y + f64::from(height)) / tile_height).ceil().max(0.0) as u64;
    let offset_x = x - start_col as f64 * tile_width;
    let offset_y = y - start_row as f64 * tile_height;
    let mut hits = Vec::new();
    for row in (start_row.min(tiles_down)..end_row.min(tiles_down)).rev() {
        for col in (start_col.min(tiles_across)..end_col.min(tiles_across)).rev() {
            // Keep OpenSlide's operation order, which advances from the offset within
            // the starting tile. The equivalent `col * width - x` can cross a 16.16
            // rounding boundary after floating cancellation.
            let dest_x_f64 = (col - start_col) as f64 * tile_width - offset_x;
            let dest_y_f64 = (row - start_row) as f64 * tile_height - offset_y;
            let (Ok(col), Ok(row)) = (i64::try_from(col), i64::try_from(row)) else {
                continue;
            };
            hits.push(TileHit {
                col,
                row,
                dest_x: dest_x_f64.round() as i64,
                dest_y: dest_y_f64.round() as i64,
                dest_x_f64,
                dest_y_f64,
                cairo_fixed_dest: Some((
                    cairo_bilinear_destination(dest_x_f64),
                    cairo_bilinear_destination(dest_y_f64),
                )),
                cairo_rgb24: false,
            });
        }
    }
    hits
}

pub(crate) fn cairo_bilinear_destination(destination: f64) -> f64 {
    // Cairo splits a non-integral translation between Pixman's integer source
    // offset and a 16.16 transform. Reproducing that split per tile preserves
    // translation invariance that would be lost by rounding the full origin.
    let integer_offset = (destination / 2.0).floor();
    let transform = ((-destination + integer_offset) * 65_536.0).round_ties_even() / 65_536.0;
    integer_offset - transform
}

fn irregular_tiles_for_fractional_region(
    tile_advance: (f64, f64),
    extra_tiles: (u32, u32, u32, u32),
    tiles: &HashMap<(i64, i64), TileEntry>,
    x: f64,
    y: f64,
    width: u32,
    height: u32,
) -> Vec<TileHit> {
    let (adv_x, adv_y) = tile_advance;
    if !(x.is_finite() && y.is_finite() && adv_x.is_finite() && adv_y.is_finite())
        || adv_x <= 0.0
        || adv_y <= 0.0
    {
        return Vec::new();
    }

    // Mirror OpenSlide's tilemap order and translation arithmetic exactly. Under
    // SATURATE the first painter owns an overlap, so both decide which tile
    // supplies each pixel. The start tile truncates toward zero and painting runs
    // from bottom-right to top-left.
    let (extra_top, extra_bottom, extra_left, extra_right) = extra_tiles;
    let region_x2 = x + f64::from(width);
    let region_y2 = y + f64::from(height);
    let first_col = (x / adv_x) as i64;
    let first_row = (y / adv_y) as i64;
    let offset_x = x - first_col as f64 * adv_x;
    let offset_y = y - first_row as f64 * adv_y;
    let start_col = first_col - i64::from(extra_left);
    let end_col = (region_x2 / adv_x).ceil() as i64 + i64::from(extra_right);
    let start_row = first_row - i64::from(extra_top);
    let end_row = (region_y2 / adv_y).ceil() as i64 + i64::from(extra_bottom);
    let origin_x = -f64::from(extra_left) * adv_x;
    let origin_y = -f64::from(extra_top) * adv_y;
    let mut hits = Vec::new();
    for row in (start_row..end_row).rev() {
        let translate_y = origin_y + ((row - start_row) as f64 * adv_y - offset_y);
        for col in (start_col..end_col).rev() {
            let Some(entry) = tiles.get(&(col, row)) else {
                continue;
            };
            let tile_x = col as f64 * adv_x + entry.offset.0;
            let tile_y = row as f64 * adv_y + entry.offset.1;
            let (extent_w, extent_h) = entry.extent();
            let tile_x2 = tile_x + extent_w;
            let tile_y2 = tile_y + extent_h;
            if !(tile_x2 > x && tile_x < region_x2 && tile_y2 > y && tile_y < region_y2) {
                continue;
            }
            let translate_x = origin_x + ((col - start_col) as f64 * adv_x - offset_x);
            let dest_x_f64 = translate_x + entry.offset.0;
            let dest_y_f64 = translate_y + entry.offset.1;
            hits.push(TileHit {
                col,
                row,
                dest_x: dest_x_f64.round() as i64,
                dest_y: dest_y_f64.round() as i64,
                dest_x_f64,
                dest_y_f64,
                cairo_fixed_dest: Some((
                    cairo_bilinear_destination(dest_x_f64),
                    cairo_bilinear_destination(dest_y_f64),
                )),
                cairo_rgb24: entry.cairo_rgb24(),
            });
        }
    }
    hits
}

/// Result of tile intersection computation.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TileHit {
    pub col: i64,
    pub row: i64,
    /// Pixel offset where this tile's top-left lands in the output buffer.
    pub dest_x: i64,
    pub dest_y: i64,
    /// Floating-point placement used by irregular tilemaps.
    pub dest_x_f64: f64,
    pub dest_y_f64: f64,
    /// Cairo's fixed-point raster position. `None` for whole-pixel grid requests.
    pub(crate) cairo_fixed_dest: Option<(f64, f64)>,
    /// The reference paints an RGB24 source, permitting opaque-clip reduction.
    pub(crate) cairo_rgb24: bool,
}

impl TileLayout {
    /// Regular or virtual tile grid. `None` for irregular layouts and for
    /// whole-level layouts with a zero virtual tile size.
    pub(crate) fn grid(&self) -> Option<TileGrid> {
        match *self {
            TileLayout::Regular {
                tile_width,
                tile_height,
                tiles_across,
                tiles_down,
            } => Some(TileGrid {
                tile_width,
                tile_height,
                tiles_across,
                tiles_down,
            }),
            TileLayout::WholeLevel {
                width,
                height,
                virtual_tile_width,
                virtual_tile_height,
            } => (virtual_tile_width > 0 && virtual_tile_height > 0).then(|| TileGrid {
                tile_width: virtual_tile_width,
                tile_height: virtual_tile_height,
                tiles_across: width.div_ceil(u64::from(virtual_tile_width)),
                tiles_down: height.div_ceil(u64::from(virtual_tile_height)),
            }),
            TileLayout::Irregular { .. } => None,
        }
    }

    /// Compute which tiles intersect the given pixel region.
    pub fn tiles_for_region(&self, x: i64, y: i64, w: u32, h: u32) -> Vec<TileHit> {
        match self {
            TileLayout::Irregular {
                tile_advance,
                extra_tiles,
                tiles,
            } => irregular_tiles_for_fractional_region(
                *tile_advance,
                *extra_tiles,
                tiles,
                x as f64,
                y as f64,
                w,
                h,
            ),
            _ => self
                .grid()
                .map_or_else(Vec::new, |grid| grid_tiles_for_region(grid, x, y, w, h)),
        }
    }

    pub(crate) fn tiles_for_fractional_region(
        &self,
        x: f64,
        y: f64,
        w: u32,
        h: u32,
    ) -> Vec<TileHit> {
        match self {
            TileLayout::Irregular {
                tile_advance,
                extra_tiles,
                tiles,
            } => irregular_tiles_for_fractional_region(
                *tile_advance,
                *extra_tiles,
                tiles,
                x,
                y,
                w,
                h,
            ),
            _ => self.grid().map_or_else(Vec::new, |grid| {
                fractional_grid_tiles_for_region(grid, (x, y), (w, h))
            }),
        }
    }
}

/// Per-tile position and size in an Irregular layout.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TileEntry {
    pub offset: (f64, f64),
    pub dimensions: (u32, u32),
    /// For irregular TIFF tile grids (e.g. Ventana BIF), the exact TIFF tile
    /// index to use when reading from tile_offsets/tile_byte_counts arrays.
    /// `None` for regular row-major addressing.
    pub tiff_tile_index: Option<usize>,
    /// Fractional placement extent when it differs from the whole-pixel
    /// source `dimensions`, as for Ventana reduced-level subtiles
    /// (`1360 / 32 = 42.5` rows painted from a 43-row source).
    pub(crate) extent: TileExtent,
}

// Store the surface flag in the extent variant's padding rather than adding
// another aligned field to every retained tile-map entry.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TileExtent {
    Default { rgb24: bool },
    Explicit { value: (f64, f64), rgb24: bool },
}

impl Default for TileExtent {
    fn default() -> Self {
        Self::Default { rgb24: false }
    }
}

impl TileEntry {
    pub fn new(offset: (f64, f64), dimensions: (u32, u32)) -> Self {
        Self {
            offset,
            dimensions,
            tiff_tile_index: None,
            extent: TileExtent::default(),
        }
    }

    pub fn with_tiff_tile_index(mut self, tiff_tile_index: usize) -> Self {
        self.tiff_tile_index = Some(tiff_tile_index);
        self
    }

    pub(crate) fn with_extent(mut self, extent: (f64, f64)) -> Self {
        self.extent = TileExtent::Explicit {
            value: extent,
            rgb24: self.cairo_rgb24(),
        };
        self
    }

    pub(crate) fn has_explicit_extent(&self) -> bool {
        matches!(self.extent, TileExtent::Explicit { .. })
    }

    pub(crate) fn cairo_rgb24(&self) -> bool {
        match self.extent {
            TileExtent::Default { rgb24 } | TileExtent::Explicit { rgb24, .. } => rgb24,
        }
    }

    pub(crate) fn set_cairo_rgb24(&mut self, value: bool) {
        match &mut self.extent {
            TileExtent::Default { rgb24 } | TileExtent::Explicit { rgb24, .. } => *rgb24 = value,
        }
    }

    /// The tile's placement extent in level pixels. Tilemap hit testing uses
    /// this rather than the source dimensions, as OpenSlide does.
    pub fn extent(&self) -> (f64, f64) {
        match self.extent {
            TileExtent::Default { .. } => {
                (f64::from(self.dimensions.0), f64::from(self.dimensions.1))
            }
            TileExtent::Explicit { value, .. } => value,
        }
    }
}
