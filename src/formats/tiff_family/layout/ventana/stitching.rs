use super::super::common::MAX_IRREGULAR_TILES_PER_LEVEL;
use super::super::metadata::parsed_attr;
use super::*;

fn finite_xml_f64(
    node: &xml::XmlNode,
    attribute: &str,
    default: f64,
) -> Result<f64, TiffParseError> {
    let Some(raw) = node.attr(attribute) else {
        return Ok(default);
    };
    raw.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            TiffParseError::Structure(format!("Ventana BIF: {attribute} must be a finite number"))
        })
}

fn finite_f64_to_i64(value: f64, attribute: &str) -> Result<i64, TiffParseError> {
    if value < i64::MIN as f64 || value >= i64::MAX as f64 {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: {attribute} is outside the supported integer coordinate range"
        )));
    }
    Ok(value as i64)
}

/// Confidence-weighted sum of the tile-joint overlaps along one axis.
#[derive(Default)]
struct WeightedOverlap {
    offset: f64,
    weight: i64,
}

impl WeightedOverlap {
    fn add(&mut self, axis: &str, confidence: i64, overlap: f64) -> Result<(), TiffParseError> {
        let weighted = confidence as f64 * (-overlap);
        self.offset += weighted;
        if !weighted.is_finite() || !self.offset.is_finite() {
            return Err(TiffParseError::Structure(format!(
                "Ventana BIF: Confidence-weighted {axis} overlap is out of range"
            )));
        }
        self.weight = self.weight.checked_add(confidence).ok_or_else(|| {
            TiffParseError::Structure(format!(
                "Ventana BIF: aggregate {axis} Confidence overflows"
            ))
        })?;
        Ok(())
    }

    /// Distance between neighboring tiles: the tile size less the mean
    /// overlap, or the tile size when no joint carries weight.
    fn tile_advance(&self, tile_size: i64) -> f64 {
        if self.weight > 0 {
            tile_size as f64 + self.offset / self.weight as f64
        } else {
            tile_size as f64
        }
    }
}

// ── Level 0 XML parsing ────────────────────────────────────────────

/// Parsed BIF area of interest.
pub(super) struct BifArea {
    pub(super) x: i64,
    pub(super) y: i64,
    pub(super) start_col: i64,
    pub(super) start_row: i64,
    pub(super) tiles_across: i64,
    pub(super) tiles_down: i64,
}

pub(super) struct BifTile {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Parsed BIF layout metadata.
pub(super) struct BifInfo {
    pub(super) areas: Vec<BifArea>,
    pub(super) tiles: Vec<BifTile>,
    pub(super) tile_advance_x: f64,
    pub(super) tile_advance_y: f64,
}

/// Parse the EncodeInfo XML for BIF tile layout.
pub(super) fn parse_level0_xml(
    xml_str: &str,
    tile_width: i64,
    tile_height: i64,
) -> Result<BifInfo, TiffParseError> {
    if tile_width <= 0 || tile_height <= 0 {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: tile dimensions must be greater than zero (got {tile_width}x{tile_height})"
        )));
    }
    let root = xml::parse_xml(xml_str)
        .map_err(|e| TiffParseError::Structure(format!("Ventana BIF: XML parse error: {}", e)))?;

    let slide_info = root.find("SlideStitchInfo").ok_or_else(|| {
        TiffParseError::Structure("Ventana BIF: no SlideStitchInfo in EncodeInfo XML".into())
    })?;
    let image_infos = slide_info.find_all("ImageInfo");
    let origin_infos = root
        .find("AoiOrigin")
        .map(|node| node.children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    if !origin_infos.is_empty() && origin_infos.len() != image_infos.len() {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: mismatched AOI/ImageInfo counts ({} vs {})",
            origin_infos.len(),
            image_infos.len()
        )));
    }

    let mut areas = Vec::new();
    let mut tiles = Vec::new();
    let mut overlap_x = WeightedOverlap::default();
    let mut overlap_y = WeightedOverlap::default();
    let mut total_tile_count = 0u64;
    // Integer attributes that are absent or do not parse read as zero.
    let int_attr = |node: &xml::XmlNode, name| parsed_attr::<i64>(node, name).unwrap_or(0);
    for (idx, info) in image_infos.into_iter().enumerate() {
        if int_attr(info, "AOIScanned") == 0 {
            continue;
        }
        let aoi = origin_infos.get(idx).copied();

        let num_cols = int_attr(info, "NumCols");
        let num_rows = int_attr(info, "NumRows");
        let area_tile_count = checked_ventana_tile_grid(num_cols, num_rows)?;
        total_tile_count = total_tile_count
            .checked_add(area_tile_count)
            .ok_or_else(|| {
                TiffParseError::Structure("Ventana BIF: aggregate tile grid overflow".into())
            })?;
        if total_tile_count > MAX_IRREGULAR_TILES_PER_LEVEL {
            return Err(TiffParseError::Structure(format!(
                "Ventana BIF: tile grid declares {total_tile_count} tiles, exceeding the {MAX_IRREGULAR_TILES_PER_LEVEL}-tile safety limit"
            )));
        }
        let pos_x = finite_xml_f64(info, "Pos-X", 0.0)?;
        let pos_y = finite_xml_f64(info, "Pos-Y", 0.0)?;
        let area_x = finite_f64_to_i64(pos_x, "Pos-X")?;
        let area_y = finite_f64_to_i64(pos_y, "Pos-Y")?;
        let image_width = int_attr(info, "Width");
        let image_height = int_attr(info, "Height");
        let start_col_x = aoi.map_or(0, |node| int_attr(node, "OriginX"));
        let start_row_y = aoi.map_or(0, |node| int_attr(node, "OriginY"));
        if start_col_x % tile_width != 0 || start_row_y % tile_height != 0 {
            return Err(TiffParseError::Structure(format!(
                "Ventana BIF: area origin not divisible by tile size: {} % {}, {} % {}",
                start_col_x, tile_width, start_row_y, tile_height
            )));
        }
        let start_col = start_col_x / tile_width;
        let start_row = start_row_y / tile_height;
        start_col.checked_add(num_cols).ok_or_else(|| {
            TiffParseError::Structure("Ventana BIF: tile grid column range overflow".into())
        })?;
        start_row.checked_add(num_rows).ok_or_else(|| {
            TiffParseError::Structure("Ventana BIF: tile grid row range overflow".into())
        })?;

        // Accumulate joint offsets for tile advance computation.
        for joint_info in info.find_all("TileJointInfo") {
            let joint_overlap_x = finite_xml_f64(joint_info, "OverlapX", 0.0)?;
            let joint_overlap_y = finite_xml_f64(joint_info, "OverlapY", 0.0)?;
            let confidence = int_attr(joint_info, "Confidence");
            if confidence < 0 {
                return Err(TiffParseError::Structure(
                    "Ventana BIF: Confidence must be non-negative".into(),
                ));
            }
            // Only an UP joint moves rows; every other direction counts
            // toward the column advance.
            if joint_info.attr("Direction") == Some("UP") {
                overlap_y.add("Y", confidence, joint_overlap_y)?;
            } else {
                overlap_x.add("X", confidence, joint_overlap_x)?;
            }
        }

        areas.push(BifArea {
            x: area_x,
            y: area_y,
            start_col,
            start_row,
            tiles_across: num_cols,
            tiles_down: num_rows,
        });

        let exact_positions = parse_area_tile_positions(
            info,
            num_cols,
            num_rows,
            tile_width as f64,
            tile_height as f64,
        );
        let exact_position_map = exact_positions
            .iter()
            .map(|(tile_id, (tile_x, tile_y))| {
                let (local_col, local_row) = ventana_snake_coords(*tile_id, num_cols);
                ((local_col, local_row), (*tile_x, *tile_y))
            })
            .collect::<HashMap<_, _>>();
        for (tile_id, tile_pos) in exact_positions {
            let (tile_x, tile_y) = tile_pos;
            let (local_col, local_row) = ventana_snake_coords(tile_id, num_cols);
            let (width, height) = ventana_exact_tile_dimensions(
                local_col,
                local_row,
                num_cols,
                num_rows,
                &exact_position_map,
                image_width as f64,
                image_height as f64,
                tile_width as f64,
                tile_height as f64,
            );
            tiles.push(BifTile {
                x: pos_x + tile_x,
                y: pos_y + tile_y,
                width,
                height,
            });
        }
    }

    let tile_advance_x = overlap_x.tile_advance(tile_width);
    let tile_advance_y = overlap_y.tile_advance(tile_height);
    if !tile_advance_x.is_finite()
        || !tile_advance_y.is_finite()
        || tile_advance_x <= 0.0
        || tile_advance_y <= 0.0
    {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: tile advances must be finite and greater than zero (got {tile_advance_x}x{tile_advance_y})"
        )));
    }

    let mut top = 0i64;
    let heights = areas
        .iter()
        .map(|area| -> Result<i64, TiffParseError> {
            let height = (area.tiles_down - 1) as f64 * tile_advance_y + tile_height as f64;
            let height = finite_f64_to_i64(height.round(), "stitched area height")?;
            let bottom = area.y.checked_add(height).ok_or_else(|| {
                TiffParseError::Structure("Ventana BIF: stitched area bottom overflows".into())
            })?;
            top = top.max(bottom);
            Ok(height)
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (area, height) in areas.iter_mut().zip(heights) {
        area.y = top
            .checked_sub(area.y)
            .and_then(|value| value.checked_sub(height))
            .ok_or_else(|| {
                TiffParseError::Structure("Ventana BIF: normalized area Y overflows".into())
            })?;
    }

    Ok(BifInfo {
        areas,
        tiles,
        tile_advance_x,
        tile_advance_y,
    })
}

fn checked_ventana_tile_grid(num_cols: i64, num_rows: i64) -> Result<u64, TiffParseError> {
    let (Ok(num_cols), Ok(num_rows)) = (u64::try_from(num_cols), u64::try_from(num_rows)) else {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: tile grid dimensions must be positive (got {num_cols}x{num_rows})"
        )));
    };
    if num_cols == 0 || num_rows == 0 {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: tile grid dimensions must be positive (got {num_cols}x{num_rows})"
        )));
    }
    let tile_count = num_cols
        .checked_mul(num_rows)
        .ok_or_else(|| TiffParseError::Structure("Ventana BIF: tile grid size overflow".into()))?;
    if tile_count > MAX_IRREGULAR_TILES_PER_LEVEL {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: tile grid declares {tile_count} tiles, exceeding the {MAX_IRREGULAR_TILES_PER_LEVEL}-tile safety limit"
        )));
    }
    Ok(tile_count)
}

fn parse_area_tile_positions(
    info: &xml::XmlNode,
    num_cols: i64,
    num_rows: i64,
    tile_width: f64,
    tile_height: f64,
) -> Vec<(i64, (f64, f64))> {
    let tile_count = num_cols.max(0) * num_rows.max(0);
    if tile_count == 0 {
        return Vec::new();
    }

    let mut edges: HashMap<i64, Vec<(i64, f64, f64)>> = HashMap::new();
    let mut seed_tile = None;

    for joint_info in info.find_all("TileJointInfo") {
        let Some(tile1) = parsed_attr::<i64>(joint_info, "Tile1") else {
            continue;
        };
        let Some(tile2) = parsed_attr::<i64>(joint_info, "Tile2") else {
            continue;
        };
        if tile1 <= 0 || tile2 <= 0 || tile1 > tile_count || tile2 > tile_count {
            continue;
        }
        seed_tile.get_or_insert(tile1);

        let finite_or_zero = |name| {
            parsed_attr::<f64>(joint_info, name)
                .filter(|value| value.is_finite())
                .unwrap_or(0.0)
        };
        let overlap_x = finite_or_zero("OverlapX");
        let overlap_y = finite_or_zero("OverlapY");
        let Some((dx, dy)) = joint_delta(
            joint_info.attr("Direction").unwrap_or(""),
            tile_width,
            tile_height,
            overlap_x,
            overlap_y,
        ) else {
            continue;
        };

        edges.entry(tile1).or_default().push((tile2, dx, dy));
        edges.entry(tile2).or_default().push((tile1, -dx, -dy));
    }

    let mut positions: HashMap<i64, (f64, f64)> = HashMap::new();
    let mut queue = std::collections::VecDeque::new();
    let root = seed_tile.unwrap_or(1);
    positions.insert(root, (0.0, 0.0));
    queue.push_back(root);

    while let Some(tile_id) = queue.pop_front() {
        let Some((tile_x, tile_y)) = positions.get(&tile_id).copied() else {
            continue;
        };
        for &(neighbor, dx, dy) in edges.get(&tile_id).into_iter().flatten() {
            if positions.contains_key(&neighbor) {
                continue;
            }
            positions.insert(neighbor, (tile_x + dx, tile_y + dy));
            queue.push_back(neighbor);
        }
    }

    for tile_id in 1..=tile_count {
        positions.entry(tile_id).or_insert_with(|| {
            let (col, row) = ventana_snake_coords(tile_id, num_cols);
            (col as f64 * tile_width, row as f64 * tile_height)
        });
    }

    let min_x = positions
        .values()
        .map(|(x, _)| *x)
        .fold(f64::INFINITY, f64::min);
    let min_y = positions
        .values()
        .map(|(_, y)| *y)
        .fold(f64::INFINITY, f64::min);

    let mut result = positions.into_iter().collect::<Vec<_>>();
    result.sort_by_key(|(tile_id, _)| *tile_id);
    for (_, (x, y)) in &mut result {
        *x -= min_x;
        *y -= min_y;
    }
    result
}

pub(super) fn joint_delta(
    direction: &str,
    tile_width: f64,
    tile_height: f64,
    overlap_x: f64,
    overlap_y: f64,
) -> Option<(f64, f64)> {
    if ![tile_width, tile_height, overlap_x, overlap_y]
        .into_iter()
        .all(f64::is_finite)
    {
        return None;
    }
    match direction {
        "RIGHT" => Some((tile_width - overlap_x, overlap_y)),
        "LEFT" => Some((-(tile_width - overlap_x), overlap_y)),
        "UP" => Some((overlap_x, tile_height - overlap_y)),
        "DOWN" => Some((overlap_x, -(tile_height - overlap_y))),
        _ => None,
    }
}

pub(super) fn ventana_snake_coords(tile_id: i64, num_cols: i64) -> (i64, i64) {
    let zero_based = tile_id - 1;
    let row = zero_based.div_euclid(num_cols);
    let col_in_row = zero_based.rem_euclid(num_cols);
    let col = if row % 2 == 0 {
        col_in_row
    } else {
        num_cols - 1 - col_in_row
    };
    (col, row)
}
