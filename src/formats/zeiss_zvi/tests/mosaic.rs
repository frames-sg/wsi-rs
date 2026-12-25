use super::super::model::ZviCompression;
use super::*;

#[test]
fn extreme_positions_do_not_overflow_distance_calculations() {
    let positions = dedup_positions(vec![i64::MAX, i64::MIN]);
    assert_eq!(positions, vec![i64::MIN, i64::MAX]);
    assert_eq!(nearest_position_index(&positions, i64::MAX - 1), 1);
    assert!(median_step(&positions).is_some());
}

#[test]
fn horizontal_advance_comes_from_the_topmost_row_with_a_column_step() {
    let template = ZviPlane {
        stream_path: String::new(),
        width: 256,
        height: 256,
        bytes_per_sample: 1,
        payload_offset: 0,
        payload_length: 0,
        compression: ZviCompression::Raw,
        z: 0,
        c: 0,
        t: 0,
        tile_index: 0,
        stage_position: None,
        pixel_offset: (0, 0),
        grid_key: (0, 0),
        channel_name: None,
        channel_color: None,
    };
    // Row 0 has one tile and so no step. Every later row has a different one.
    let mut offsets = vec![(0, 0)];
    for row in 1..256 {
        offsets.extend([(0, row * 256), (256 + row, row * 256)]);
    }
    let mut planes = offsets
        .into_iter()
        .zip(1..)
        .map(|(pixel_offset, tile_index)| ZviPlane {
            tile_index,
            pixel_offset,
            ..template.clone()
        })
        .collect::<Vec<_>>();

    let grid = build_mosaic_grid(&mut planes, 256, 256);
    assert_eq!((grid.advance_x, grid.advance_y), (257.0, 256.0));
}
