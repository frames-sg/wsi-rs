use super::*;

pub(super) fn ventana_level0_dimensions(
    bif: &BifInfo,
    tile_width: i64,
    tile_height: i64,
) -> Result<(u64, u64), TiffParseError> {
    // Compatibility dimensions use scanned AOI bounds and the average tile
    // advance, not the position of each tile joint.
    let min_x = bif.areas.iter().map(|area| area.x).min().unwrap_or(0) as f64;
    let min_y = bif.areas.iter().map(|area| area.y).min().unwrap_or(0) as f64;
    let mut max_right = 0.0f64;
    let mut max_bottom = 0.0f64;

    for area in &bif.areas {
        let right = (area.x as f64 - min_x)
            + (area.tiles_across - 1) as f64 * bif.tile_advance_x
            + tile_width as f64;
        let bottom = (area.y as f64 - min_y)
            + (area.tiles_down - 1) as f64 * bif.tile_advance_y
            + tile_height as f64;
        max_right = max_right.max(right);
        max_bottom = max_bottom.max(bottom);
    }

    let width = checked_ventana_dimension(max_right)?;
    let height = checked_ventana_dimension(max_bottom)?;
    Ok((width, height))
}

fn checked_ventana_dimension(value: f64) -> Result<u64, TiffParseError> {
    let value = value.ceil();
    if !value.is_finite() || value < 1.0 || value >= u64::MAX as f64 {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: stitched level-0 dimension is out of range ({value})"
        )));
    }
    Ok(value as u64)
}

pub(super) struct VentanaStoredLevel {
    pub(super) width: u64,
    pub(super) height: u64,
    pub(super) tile_width: u32,
    pub(super) tile_height: u32,
}

/// Scales OpenSlide's level-0 BIF tilemap by `downsample`, using the subtile
/// model described at `TileSource::TiledIfdSubtiles`. Fractional subtiles keep
/// their exact placement extent. Cells starting beyond the stored image are
/// omitted because OpenSlide renders them transparent.
pub(super) fn ventana_tilemap_layout(
    bif: &BifInfo,
    downsample: u32,
    stored: &VentanaStoredLevel,
) -> Result<TileLayout, TiffParseError> {
    let scale = f64::from(downsample);
    let tile_advance = (bif.tile_advance_x / scale, bif.tile_advance_y / scale);
    let extent = (
        f64::from(stored.tile_width) / scale,
        f64::from(stored.tile_height) / scale,
    );
    let dimensions = (extent.0.ceil() as u32, extent.1.ceil() as u32);
    let fractional = extent.0.fract() != 0.0 || extent.1.fract() != 0.0;
    let stored_tiles = (
        stored.width.div_ceil(u64::from(stored.tile_width)),
        stored.height.div_ceil(u64::from(stored.tile_height)),
    );

    let mut tiles = HashMap::with_capacity(bif.tile_count);
    let mut extras = (0u32, 0u32, 0u32, 0u32);
    for area in &bif.areas {
        let offset = (
            (area.x as f64 - area.start_col as f64 * bif.tile_advance_x) / scale,
            (area.y as f64 - area.start_row as f64 * bif.tile_advance_y) / scale,
        );
        let (top, bottom, left, right) = irregular_extra_tiles(
            offset.0,
            offset.1,
            tile_advance.0,
            tile_advance.1,
            extent.0,
            extent.1,
        );
        extras = (
            extras.0.max(top),
            extras.1.max(bottom),
            extras.2.max(left),
            extras.3.max(right),
        );
        let end_row = area.start_row.checked_add(area.tiles_down).ok_or_else(|| {
            TiffParseError::Structure("Ventana BIF: tile row range overflows".into())
        })?;
        let end_col = area
            .start_col
            .checked_add(area.tiles_across)
            .ok_or_else(|| {
                TiffParseError::Structure("Ventana BIF: tile column range overflows".into())
            })?;
        for row in area.start_row..end_row {
            for col in area.start_col..end_col {
                if subtile_outside_stored_image(
                    (col, row),
                    downsample,
                    extent,
                    stored,
                    stored_tiles,
                ) {
                    continue;
                }
                let entry = TileEntry::new(offset, dimensions);
                tiles.insert(
                    (col, row),
                    if fractional {
                        entry.with_extent(extent)
                    } else {
                        entry
                    },
                );
            }
        }
    }
    Ok(TileLayout::Irregular {
        tile_advance,
        extra_tiles: extras,
        tiles,
    })
}

/// Returns false for cells outside the stored grid so the read reports the
/// missing tile, as OpenSlide does.
fn subtile_outside_stored_image(
    (col, row): (i64, i64),
    downsample: u32,
    extent: (f64, f64),
    stored: &VentanaStoredLevel,
    stored_tiles: (u64, u64),
) -> bool {
    let (Ok(col), Ok(row)) = (u64::try_from(col), u64::try_from(row)) else {
        return false;
    };
    let per_tile = u64::from(downsample);
    let (tile_col, tile_row) = (col / per_tile, row / per_tile);
    if tile_col >= stored_tiles.0 || tile_row >= stored_tiles.1 {
        return false;
    }
    let clipped_width =
        (stored.width - tile_col * u64::from(stored.tile_width)).min(u64::from(stored.tile_width));
    let clipped_height = (stored.height - tile_row * u64::from(stored.tile_height))
        .min(u64::from(stored.tile_height));
    let subtile_x = (col % per_tile) as f64 * extent.0;
    let subtile_y = (row % per_tile) as f64 * extent.1;
    subtile_x >= clipped_width as f64 || subtile_y >= clipped_height as f64
}
