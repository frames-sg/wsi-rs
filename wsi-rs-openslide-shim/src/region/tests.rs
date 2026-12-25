use super::*;
use wsi_rs::{
    AxesShape, ColorSpace, CpuTile, Dataset, DatasetId, SampleType, Scene, Series, SlideReader,
    TileEntry, TileLayout, TileRequest,
};

struct Pattern {
    dataset: Dataset,
    blue: fn(i64, i64) -> i64,
}

impl SlideReader for Pattern {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, request: &TileRequest) -> Result<CpuTile, WsiError> {
        let mut data = Vec::with_capacity(128 * 128 * 3);
        for y in 0..128 {
            for x in 0..128 {
                data.extend_from_slice(&[
                    (request.col * 37 + x) as u8,
                    (request.row * 29 + y) as u8,
                    (self.blue)(x, y) as u8,
                ]);
            }
        }
        CpuTile::from_u8_interleaved(128, 128, 3, ColorSpace::Rgb, data)
    }
}

fn regular_grid() -> TileLayout {
    TileLayout::Regular {
        tile_width: 128,
        tile_height: 128,
        tiles_across: 4,
        tiles_down: 8,
    }
}

/// Tile (1, 3) is missing.
fn irregular_grid(
    tile_advance: (f64, f64),
    extra_tiles: (u32, u32, u32, u32),
    placement: impl Fn(i64, i64) -> (f64, f64),
) -> TileLayout {
    TileLayout::Irregular {
        tile_advance,
        extra_tiles,
        tiles: (0..8)
            .flat_map(|row| (0..4).map(move |col| (col, row)))
            .filter(|position| *position != (1, 3))
            .map(|(col, row)| ((col, row), TileEntry::new(placement(col, row), (128, 128))))
            .collect(),
    }
}

fn pattern_slide(
    dimensions: (u64, u64),
    layout: TileLayout,
    blue: fn(i64, i64) -> i64,
    cache_bytes: u64,
) -> Slide {
    let dataset = Dataset::new(
        DatasetId::new(1),
        vec![Scene::new(
            "pattern",
            vec![Series::new(
                "rgb",
                AxesShape::default(),
                vec![Level::new(dimensions, 1.0, layout)],
                SampleType::Uint8,
                vec![],
            )],
        )],
    );
    Slide::from_source_with_cache_bytes(Box::new(Pattern { dataset, blue }), cache_bytes)
}

/// The region from one core read, which banded and cached reads must reproduce.
fn composed_argb(
    slide: &Slide,
    level: &Level,
    request: &RegionRequest,
    offset: (f64, f64),
) -> Vec<u32> {
    let tile = slide.read_region_subpixel(request, offset).unwrap();
    let mut pixels = crate::pixels::tile_to_premultiplied_argb(tile).unwrap();
    if !matches!(level.tile_layout, TileLayout::Irregular { .. }) {
        clear_outside_level(
            level.dimensions,
            request.origin_px,
            request.size_px,
            &mut pixels,
        );
    }
    pixels
}

#[test]
fn banded_reads_preserve_fractional_pixels_gaps_and_edges() {
    let layouts = [
        regular_grid(),
        irregular_grid((128.0, 128.0), (0, 0, 0, 0), |_, _| (0.0, 0.0)),
        irregular_grid((130.25, 126.5), (1, 1, 1, 1), |col, row| {
            ((col % 2) as f64 * 0.25, (row % 2) as f64 * 0.5)
        }),
    ];
    for layout in layouts {
        let slide = pattern_slide((530, 1030), layout, |x, y| x + y, 0);
        let level = &slide.dataset().scenes[0].series[0].levels[0];
        // The last irregular band lies wholly past the tiles.
        let request = RegionRequest::new(0, 0, 0, (-13, -7), (541, 1107));
        for offset in [(0.0, 0.0), (0.25, 0.5)] {
            let expected = composed_argb(&slide, level, &request, offset);
            let past_level = &expected[(1030 + 7) * 541..];
            assert!(past_level.iter().all(|&pixel| pixel == 0));
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        let mut actual = vec![u32::MAX; expected.len()];
                        read_region_into(&slide, level, &request, offset, &mut actual).unwrap();
                        let mismatch = actual.iter().zip(&expected).position(|(a, b)| a != b);
                        assert_eq!(
                            mismatch,
                            None,
                            "band seams at offset {offset:?}: {:?}",
                            mismatch.map(|i| (i % 541, i / 541, actual[i], expected[i]))
                        );
                    });
                }
            });
        }
    }
}

#[test]
fn cached_dense_reads_match_the_composed_path() {
    for irregular in [false, true] {
        let open = |cache_bytes| {
            let layout = if irregular {
                irregular_grid((128.0, 128.0), (0, 0, 0, 0), |_, _| (0.0, 0.0))
            } else {
                regular_grid()
            };
            pattern_slide((500, 1024), layout, |x, y| x ^ y, cache_bytes)
        };
        let reference = open(0);
        let cached = open(64 << 20);
        let level = &cached.dataset().scenes[0].series[0].levels[0];
        let dense = RegionRequest::new(0, 0, 0, (5, 9), (250, 300));
        let small_dense = RegionRequest::new(0, 0, 0, (5, 9), (250, 250));
        let gap_origin = if irregular { (100, 350) } else { (500, 350) };
        let gap = RegionRequest::new(0, 0, 0, gap_origin, (200, 100));
        let edge = RegionRequest::new(0, 0, 0, (480, 100), (32, 100));
        for (request, offset, dense_hits) in [
            (&dense, (0.0, 0.0), true),
            (&small_dense, (0.0, 0.0), true),
            (&edge, (0.0, 0.0), true),
            (&gap, (0.0, 0.0), false),
            (&dense, (0.25, 0.5), false),
        ] {
            let expected = composed_argb(&reference, level, request, offset);
            // The second read reuses cached tiles.
            for _ in 0..2 {
                let mut actual = vec![u32::MAX; expected.len()];
                read_region_into(&cached, level, request, offset, &mut actual).unwrap();
                assert!(actual == expected, "{request:?} at {offset:?}");
            }
            let mut probe = vec![u32::MAX; expected.len()];
            assert_eq!(
                cached
                    .read_cached_region_argb32_into(request, offset, &mut probe)
                    .unwrap(),
                dense_hits,
                "{request:?} at {offset:?}"
            );
        }
    }
}

#[test]
fn banding_does_not_bypass_complete_region_limits() {
    use wsi_rs::{SlideLimits, SlideOpenOptions};
    let path = crate::rgb_nomct_fixture();
    let path = path.to_str().expect("UTF-8 fixture path");
    for (limits, resource) in [
        (
            SlideLimits::default()
                .with_region_pixels(256 * 1024)
                .unwrap(),
            "region pixels",
        ),
        (
            SlideLimits::default()
                .with_region_rgba_bytes(1024 * 1024)
                .unwrap(),
            "region RGBA output",
        ),
    ] {
        let slide = Slide::open_with_options(path, SlideOpenOptions::default().with_limits(limits))
            .unwrap();
        let level = &slide.dataset().scenes[0].series[0].levels[0];
        let request = RegionRequest::new(0, 0, 0, (0, 0), (512, 513));
        let mut pixels = vec![u32::MAX; 512 * 513];
        let error = read_region_into(&slide, level, &request, (0.0, 0.0), &mut pixels).unwrap_err();
        assert!(
            matches!(error, WsiError::ResourceLimit { resource: actual, .. } if actual == resource)
        );
    }
}

#[test]
fn regular_regions_clear_pixels_outside_level_extent() {
    let mut pixels = [0xff01_0203; 3];

    clear_outside_level((1, 1), (-1, 0), (3, 1), &mut pixels);

    assert_eq!(pixels, [0, 0xff01_0203, 0]);
}
