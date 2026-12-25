use super::super::*;
use super::support::MockSource;
use crate::test_support::{regular_rgb_dataset_for_test, RegularLevelForTest};
use std::sync::Arc;

#[test]
fn read_display_tile_regular_native_passthrough() {
    let source: Box<dyn SlideReader> = Box::new(MockSource::new());
    let cache = Arc::new(TileCache::new(64 * 1024 * 1024));
    let handle = Slide::from_source(source, cache);

    let buf = handle
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 1,
            row: 0,
            tile_width: 256,
            tile_height: 256,
        })
        .unwrap();
    assert_eq!(buf.width, 256);
    assert_eq!(buf.height, 256);
    let data = buf.data.as_u8().unwrap();
    assert_eq!(&data[..3], &[0, 255, 0]);
}

#[test]
fn read_display_tile_composes_subtile_from_regular_grid() {
    let source: Box<dyn SlideReader> = Box::new(MockSource::new());
    let cache = Arc::new(TileCache::new(64 * 1024 * 1024));
    let handle = Slide::from_source(source, cache);

    let buf = handle
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
            tile_width: 128,
            tile_height: 128,
        })
        .unwrap();
    assert_eq!(buf.width, 128);
    assert_eq!(buf.height, 128);
    let data = buf.data.as_u8().unwrap();
    assert_eq!(&data[..3], &[255, 0, 0]);
}

/// Red encodes the level-space x coordinate modulo 256 to check the edge tile
/// origin.
struct EdgeMockSource {
    ds: Dataset,
}

impl EdgeMockSource {
    fn new() -> Self {
        Self {
            ds: regular_rgb_dataset_for_test(
                DatasetId::new(2),
                "s0",
                "ser0",
                RegularLevelForTest {
                    dimensions: (300, 260),
                    tile_width: 256,
                    tile_height: 256,
                    tiles_across: 2,
                    tiles_down: 2,
                },
            ),
        }
    }
}

impl SlideReader for EdgeMockSource {
    fn dataset(&self) -> &Dataset {
        &self.ds
    }
    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        let tile_origin_x = req.col as u32 * 256;
        let level_w = 300u32;
        let tile_w = 256.min(level_w.saturating_sub(tile_origin_x));
        let tile_h = 256.min(260u32.saturating_sub(req.row as u32 * 256));
        let mut data = vec![0u8; (tile_w * tile_h * 3) as usize];
        for y in 0..tile_h {
            for x in 0..tile_w {
                let idx = ((y * tile_w + x) * 3) as usize;
                let abs_x = tile_origin_x + x;
                data[idx] = (abs_x & 0xFF) as u8;
                data[idx + 1] = (y & 0xFF) as u8;
                data[idx + 2] = 42;
            }
        }
        Ok(CpuTile {
            width: tile_w,
            height: tile_h,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(data),
        })
    }
}

#[test]
fn display_tile_edge_origin_correct_with_full_tile_width() {
    let source: Box<dyn SlideReader> = Box::new(EdgeMockSource::new());
    let cache = Arc::new(TileCache::new(64 * 1024 * 1024));
    let handle = Slide::from_source(source, cache);

    let buf = handle
        .read_display_tile(&TileViewRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 1,
            row: 0,
            tile_width: 256,
            tile_height: 256,
        })
        .unwrap();

    assert_eq!(buf.width, 44);
    assert_eq!(buf.height, 256);

    let data = buf.data.as_u8().unwrap();
    let first_r = data[0];
    assert_eq!(
        first_r,
        (256u32 & 0xFF) as u8,
        "edge tile first pixel R should encode level-space x=256, got x={}",
        first_r,
    );
}

#[test]
fn composed_display_tile_is_clipped_at_the_level_corner() {
    let handle = Slide::from_source(
        Box::new(EdgeMockSource::new()),
        Arc::new(TileCache::new(1024 * 1024)),
    );

    let tile = handle
        .read_display_tile(&TileViewRequest::new(0, 0, 0, 2, 2, 128, 128))
        .unwrap();
    assert_eq!((tile.width, tile.height), (44, 4));

    for (col, row) in [(3, 0), (0, 3), (i64::MAX, 0), (0, i64::MAX)] {
        let error = handle
            .read_display_tile(&TileViewRequest::new(0, 0, 0, col, row, 128, 128))
            .unwrap_err();
        assert!(
            error.to_string().contains("origin out of bounds"),
            "({col}, {row}): {error}"
        );
    }
}

#[test]
fn composed_display_tile_left_of_the_level_is_zero_filled_at_any_distance() {
    let handle = Slide::from_source(
        Box::new(EdgeMockSource::new()),
        Arc::new(TileCache::new(1024 * 1024)),
    );
    // The middle column puts the origin exactly 2^32 pixels from the level's right edge.
    for col in [-1, 75 - (1i64 << 30), i64::MIN] {
        let tile = handle
            .read_display_tile(&TileViewRequest::new(0, 0, 0, col, 0, 4, 4))
            .unwrap();
        assert_eq!((tile.width, tile.height), (4, 4), "column {col}");
        assert!(
            tile.data.as_u8().unwrap().iter().all(|&sample| sample == 0),
            "column {col}"
        );
    }
}

#[test]
fn composed_display_tile_keeps_its_width_in_a_level_wider_than_u32() {
    let mut source = EdgeMockSource::new();
    source.ds.scenes[0].series[0].levels[0].dimensions.0 = (1 << 32) + 1;
    let handle = Slide::from_source(Box::new(source), Arc::new(TileCache::new(1024 * 1024)));

    let tile = handle
        .read_display_tile(&TileViewRequest::new(0, 0, 0, 1, 0, 128, 128))
        .unwrap();
    assert_eq!((tile.width, tile.height), (128, 128));
    assert_eq!(&tile.data.as_u8().unwrap()[..3], &[128, 0, 42]);
}
