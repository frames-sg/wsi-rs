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

/// Confidence-weighted sum of negated joint overlaps on one axis.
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

    fn tile_advance(&self, tile_size: i64) -> f64 {
        if self.weight > 0 {
            tile_size as f64 + self.offset / self.weight as f64
        } else {
            tile_size as f64
        }
    }
}

pub(super) struct BifArea {
    pub(super) x: i64,
    pub(super) y: i64,
    pub(super) start_col: i64,
    pub(super) start_row: i64,
    pub(super) tiles_across: i64,
    pub(super) tiles_down: i64,
}

pub(super) struct BifInfo {
    pub(super) areas: Vec<BifArea>,
    /// Total over `areas`, at most `MAX_IRREGULAR_TILES_PER_LEVEL`.
    pub(super) tile_count: usize,
    pub(super) tile_advance_x: f64,
    pub(super) tile_advance_y: f64,
}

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

        for joint_info in info.find_all("TileJointInfo") {
            let joint_overlap_x = finite_xml_f64(joint_info, "OverlapX", 0.0)?;
            let joint_overlap_y = finite_xml_f64(joint_info, "OverlapY", 0.0)?;
            let confidence = int_attr(joint_info, "Confidence");
            if confidence < 0 {
                return Err(TiffParseError::Structure(
                    "Ventana BIF: Confidence must be non-negative".into(),
                ));
            }
            // Every direction except UP counts toward the column advance.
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
    }
    let tile_count = usize::try_from(total_tile_count).map_err(|_| {
        TiffParseError::Structure("Ventana BIF: tile count exceeds address space".into())
    })?;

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
        tile_count,
        tile_advance_x,
        tile_advance_y,
    })
}

fn checked_ventana_tile_grid(num_cols: i64, num_rows: i64) -> Result<u64, TiffParseError> {
    if num_cols <= 0 || num_rows <= 0 {
        return Err(TiffParseError::Structure(format!(
            "Ventana BIF: tile grid dimensions must be positive (got {num_cols}x{num_rows})"
        )));
    }
    (num_cols as u64)
        .checked_mul(num_rows as u64)
        .ok_or_else(|| TiffParseError::Structure("Ventana BIF: tile grid size overflow".into()))
}
