use super::super::fractional_u8::{pixman_bilinear_interpolate, unorm8_to_float};
use super::super::integral::{compose_dense_integral_u8_rows, DenseIntegralU8Hit};
use super::super::output::{crop_interleaved_samples, crop_rgb_interleaved_u8_buffer};
use super::*;
use crate::core::registry::Slide;
use crate::core::types::{Dataset, DatasetId, TileEntry, TileLayout, TileRequest};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn composite_fractional_region_from_source<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &RegionRequest,
    origin_px: (f64, f64),
    max_region_pixels: u64,
) -> Result<CpuTile, WsiError> {
    let plan = RegionReadPlan::new(source.dataset(), req, Some(origin_px), max_region_pixels)?;
    composite_region_from_plan(source, cache, req, plan, &[], None)
}

pub(super) fn composite_region_from_source_streaming<T: SlideReader + ?Sized>(
    source: &T,
    cache: Option<&TileCache>,
    req: &RegionRequest,
    max_region_pixels: u64,
) -> Result<CpuTile, WsiError> {
    let plan = RegionReadPlan::new(source.dataset(), req, None, max_region_pixels)?;
    let batch_ends = first_then_chunked_batch_ends(plan.hits.len(), 1);
    composite_region_from_plan(source, cache, req, plan, &batch_ends, None)
}

struct StreamingSource {
    dataset: Dataset,
    single_reads: AtomicUsize,
    batch_reads: AtomicUsize,
}

impl SlideReader for StreamingSource {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        self.single_reads.fetch_add(1, Ordering::SeqCst);
        let value = u8::try_from(req.col + 1).unwrap_or(0);
        CpuTile::from_u8_interleaved(2, 1, 3, ColorSpace::Rgb, vec![value; 2 * 3])
    }

    fn read_tiles_cpu(&self, reqs: &[TileRequest]) -> Result<Vec<CpuTile>, WsiError> {
        self.batch_reads.fetch_add(1, Ordering::SeqCst);
        reqs.iter().map(|req| self.read_tile_cpu(req)).collect()
    }
}

fn hit(dest_x: i64, dest_x_f64: f64) -> TileHit {
    hit_at(dest_x, 0, dest_x_f64, 0.0)
}

fn hit_at(dest_x: i64, dest_y: i64, dest_x_f64: f64, dest_y_f64: f64) -> TileHit {
    TileHit {
        col: dest_x,
        row: dest_y,
        dest_x,
        dest_y,
        dest_x_f64,
        dest_y_f64,
        cairo_fixed_dest: None,
        cairo_rgb24: false,
    }
}

/// A hit with the Pixman destination that fractional and irregular layouts
/// give every tile.
fn pixman_hit(x: f64, y: f64) -> TileHit {
    TileHit {
        cairo_fixed_dest: Some((x, y)),
        ..hit_at(x.round() as i64, y.round() as i64, x, y)
    }
}

/// Straight RGBA from painting `tiles` in order over whole-image float
/// coverage, which direct RGBA composition must match.
fn float_composition<'a>(
    tiles: impl IntoIterator<Item = (&'a TileHit, &'a CpuTile)>,
    shape: CompositionShape,
) -> Vec<u8> {
    let pixels = shape.width * shape.height;
    let mut color = vec![0; pixels * 3];
    let mut coverage = vec![0.0; pixels];
    for (hit, tile) in tiles {
        if is_alpha_source(tile) {
            blit_alpha_source_saturating_u8(&mut color, &mut coverage, tile, hit, shape).unwrap();
        } else {
            let data = tile.as_u8().unwrap();
            blit_fractional_saturating_u8(&mut color, &mut coverage, data, tile, hit, shape);
        }
    }
    unpremultiply_u8(&mut color, &coverage, 3);
    color
        .as_chunks::<3>()
        .0
        .iter()
        .zip(coverage)
        .flat_map(|(&[r, g, b], alpha)| [r, g, b, contract_pixman_unorm8(alpha)])
        .collect()
}

fn tile(data: CpuTileData, width: u32) -> Arc<CpuTile> {
    Arc::new(CpuTile {
        width,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data,
    })
}

fn tile_2d(data: CpuTileData, width: u32, height: u32) -> Arc<CpuTile> {
    Arc::new(CpuTile {
        width,
        height,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data,
    })
}

#[test]
fn streaming_region_resolves_one_source_tile_at_a_time() {
    let source = StreamingSource {
        dataset: crate::test_support::regular_rgb_dataset_for_test(
            DatasetId::new(77),
            "s0",
            "ser0",
            crate::test_support::RegularLevelForTest {
                dimensions: (4, 1),
                tile_width: 2,
                tile_height: 1,
                tiles_across: 2,
                tiles_down: 1,
            },
        ),
        single_reads: AtomicUsize::new(0),
        batch_reads: AtomicUsize::new(0),
    };
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (4, 1));

    let region =
        composite_region_from_source_streaming(&source, None, &req, 16).expect("streamed region");

    assert_eq!(
        region.as_u8().unwrap(),
        &[1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2]
    );
    assert_eq!(source.single_reads.load(Ordering::SeqCst), 2);
    assert_eq!(source.batch_reads.load(Ordering::SeqCst), 0);
}

/// Serves two side-by-side tiles exactly as given.
struct TilePairSource {
    dataset: Dataset,
    tiles: [CpuTile; 2],
}

impl TilePairSource {
    fn new(tiles: [CpuTile; 2]) -> Self {
        let dataset = crate::test_support::regular_rgb_dataset_for_test(
            DatasetId::new(80),
            "s0",
            "ser0",
            crate::test_support::RegularLevelForTest {
                dimensions: (4, 1),
                tile_width: 2,
                tile_height: 1,
                tiles_across: 2,
                tiles_down: 1,
            },
        );
        Self { dataset, tiles }
    }
}

impl SlideReader for TilePairSource {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        Ok(self.tiles[req.col as usize].clone())
    }
}

#[test]
fn regular_regions_preserve_mixed_rgb_and_rgba_tiles_in_either_read_order() {
    for rgba_first in [false, true] {
        let mut tiles = [
            CpuTile::from_u8_interleaved(2, 1, 3, ColorSpace::Rgb, [10, 20, 30].repeat(2)),
            CpuTile::from_u8_interleaved(
                2,
                1,
                4,
                ColorSpace::Rgba,
                vec![0, 0, 0, 0, 70, 80, 90, 128],
            ),
        ]
        .map(Result::unwrap);
        if rgba_first {
            tiles.reverse();
        }
        let source = TilePairSource::new(tiles);
        let request = RegionRequest::new(0usize, 0usize, 0u32, (-1, 0), (6, 1));
        let rgb = [10, 20, 30, 255].repeat(2);
        let rgba = vec![0, 0, 0, 0, 70, 80, 90, 128];
        let mut expected = vec![0; 4];
        for part in if rgba_first {
            [&rgba, &rgb]
        } else {
            [&rgb, &rgba]
        } {
            expected.extend_from_slice(part);
        }
        expected.extend_from_slice(&[0; 4]);
        for region in [
            composite_region_from_source(&source, None, &request, 16),
            composite_region_from_source_in_batches(&source, None, &request, 16, 1),
        ] {
            let region = region.unwrap();
            assert_eq!((region.channels, region.color_space), (4, ColorSpace::Rgba));
            assert_eq!(region.data.as_u8().unwrap(), &expected);
        }
    }
}

#[test]
fn fractional_u8_composition_saturates_prior_integral_tile() {
    let hits = [pixman_hit(0.0, 0.0), pixman_hit(1.5, 0.0)];
    let tiles = [
        tile(CpuTileData::u8(vec![0, 0]), 2),
        tile(CpuTileData::u8(vec![255, 255]), 2),
    ];

    let composed = compose_region_tiles(&hits, &tiles, 4, 1, false).unwrap();

    assert_eq!(composed.data.as_u8().unwrap(), &[0, 0, 255, 255]);
}

#[test]
fn integral_rgba_composition_preserves_gaps_overlap_and_later_alpha_sources() {
    let hits = [-1.0, 1.0, 2.0].map(|x| pixman_hit(x, 0.0));
    let shape = CompositionShape {
        width: 5,
        height: 2,
        channels: 3,
    };
    let first =
        CpuTile::from_u8_interleaved(3, 2, 3, ColorSpace::Rgb, [10, 20, 30].repeat(6)).unwrap();
    let second =
        CpuTile::from_u8_interleaved(2, 2, 3, ColorSpace::Rgb, [40, 50, 60].repeat(4)).unwrap();
    for last in [
        CpuTile::from_u8_interleaved(2, 2, 3, ColorSpace::Rgb, [200, 100, 50].repeat(4)).unwrap(),
        CpuTile::from_u8_interleaved(2, 2, 4, ColorSpace::Rgba, [200, 100, 50, 128].repeat(4))
            .unwrap(),
    ] {
        let tiles = [&first, &second, &last];
        let mut composer = RegionComposer::new(5, 2, &first, true, &hits).unwrap();
        for (hit, tile) in hits.iter().zip(tiles) {
            composer.blit(hit, tile).unwrap();
        }
        let actual = composer.finish().unwrap().into_rgba().unwrap();
        let expected = float_composition(hits.iter().zip(tiles), shape);
        assert_eq!(actual.as_raw(), &expected);
        assert_eq!(actual.get_pixel(0, 0).0, [10, 20, 30, 255]);
        assert_eq!(actual.get_pixel(1, 0).0, [10, 20, 30, 255]);
        assert_eq!(actual.get_pixel(2, 0).0, [40, 50, 60, 255]);
        assert_eq!(actual.get_pixel(4, 0).0, [0, 0, 0, 0]);
    }
}

#[test]
fn direct_rgba_bands_match_complete_float_composition() {
    use crate::core::registry::composition::fractional_u8::{
        blit_premultiplied_rgba_in_bands, unpremultiply_rgba, RgbaBandScratch,
    };

    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    let (width, height) = (41usize, 57usize);
    let shape = CompositionShape {
        width,
        height,
        channels: 3,
    };
    for _ in 0..48 {
        let tiles: Vec<(TileHit, CpuTile)> = (0..6)
            .map(|_| {
                // Small tiles, and large ones whose opaque clips select
                // Pixman's narrow filter.
                let (tile_width, tile_height) = if next(2) == 0 {
                    (1 + next(33) as u32, 1 + next(47) as u32)
                } else {
                    (48 + next(24) as u32, 64 + next(24) as u32)
                };
                let pixels = (tile_width * tile_height) as usize;
                let tile = if next(3) == 0 {
                    let alpha = [0, 255, 1 + next(254) as u8][next(3) as usize];
                    let data = (0..pixels * 4)
                        .map(|i| if i % 4 == 3 { alpha } else { next(256) as u8 })
                        .collect();
                    CpuTile::from_u8_interleaved(tile_width, tile_height, 4, ColorSpace::Rgba, data)
                } else {
                    let data = (0..pixels * 3).map(|_| next(256) as u8).collect();
                    CpuTile::from_u8_interleaved(tile_width, tile_height, 3, ColorSpace::Rgb, data)
                }
                .unwrap();
                let position = |extent: usize, next: &mut dyn FnMut(u64) -> u64| {
                    let whole = next(extent as u64 + 24) as f64 - 20.0;
                    whole + [0.0, next(64) as f64 / 64.0][next(2) as usize]
                };
                let (x, y) = (position(width, &mut next), position(height, &mut next));
                let mut hit = pixman_hit(x, y);
                hit.cairo_rgb24 = next(2) == 0;
                (hit, tile)
            })
            .collect();

        let expected = float_composition(tiles.iter().map(|(hit, tile)| (hit, tile)), shape);

        for bands in [(0, 1), (100, 1), (0, 16), (usize::MAX, 1)] {
            let mut actual = vec![0; width * height * 4];
            let mut scratch = RgbaBandScratch::default();
            for (hit, tile) in &tiles {
                blit_premultiplied_rgba_in_bands(
                    &mut actual,
                    tile,
                    hit,
                    shape,
                    &mut scratch,
                    bands,
                )
                .unwrap();
            }
            unpremultiply_rgba(&mut actual);
            assert_eq!(actual, expected, "bands {bands:?}");
        }
    }
}

#[test]
fn direct_rgba_preserves_fractional_filtering_and_partial_coverage() {
    let rgb = CpuTile::from_u8_interleaved(
        5,
        4,
        3,
        ColorSpace::Rgb,
        (0..60).map(|value| (value * 37) as u8).collect(),
    )
    .unwrap();
    let rgba =
        CpuTile::from_u8_interleaved(5, 4, 4, ColorSpace::Rgba, [200, 100, 50, 128].repeat(20))
            .unwrap();
    let shape = CompositionShape {
        width: 3,
        height: 2,
        channels: 3,
    };
    for positions in [
        [(0.25, 0.375), (1.0, 1.0), (0.0, 0.0)],
        [(-1.25, -1.375), (0.0, 0.0), (1.0, 1.0)],
    ] {
        for rgb24 in [false, true] {
            let hits = positions.map(|(x, y)| {
                let mut hit = pixman_hit(x, y);
                hit.cairo_rgb24 = rgb24;
                hit
            });
            for tiles in [[&rgb, &rgba, &rgb], [&rgba, &rgb, &rgb]] {
                let mut composer = RegionComposer::new(3, 2, tiles[0], true, &hits).unwrap();
                for (hit, tile) in hits.iter().zip(tiles) {
                    composer.blit(hit, tile).unwrap();
                }
                let actual = composer.finish().unwrap().into_rgba().unwrap();
                let expected = float_composition(hits.iter().zip(tiles), shape);
                assert_eq!(actual.as_raw(), &expected);
            }
        }
    }
}

#[test]
fn fractional_u8_composition_matches_cairo_saturate_rounding() {
    let hits = [pixman_hit(0.0, -0.871_526_272_621_85)];
    let tiles = [tile_2d(CpuTileData::u8(vec![236, 0, 241, 64]), 2, 2)];

    let composed = compose_region_tiles(&hits, &tiles, 2, 1, false).unwrap();

    assert_eq!(composed.data.as_u8().unwrap(), &[241, 55]);
}

#[test]
fn fractional_u8_composition_samples_all_four_bilinear_neighbors() {
    let hits = [pixman_hit(0.5, 0.5)];
    let tiles = [tile_2d(CpuTileData::u8(vec![0, 64, 128, 255]), 2, 2)];

    let composed = compose_region_tiles(&hits, &tiles, 3, 3, false).unwrap();
    let pixels = composed.data.as_u8().unwrap();

    assert_eq!(pixels[4], 112, "the center averages all four samples");
}

#[test]
fn pixman_bilinear_interpolation_preserves_fused_operation_order() {
    let distance_x = f32::from_bits(0x3f7a_e000);
    let distance_y = f32::from_bits(0x3f7c_7a00);
    let weights = [
        (1.0 - distance_x) * (1.0 - distance_y),
        distance_x * (1.0 - distance_y),
        (1.0 - distance_x) * distance_y,
        distance_x * distance_y,
    ];
    let values = [247, 242, 246, 243].map(unorm8_to_float);

    assert_eq!(
        pixman_bilinear_interpolate(values, weights).to_bits(),
        0x3f73_ffff
    );
}

#[test]
fn unpremultiply_rounds_every_channel_and_alpha_alike_in_each_output_shape() {
    use crate::core::registry::composition::fractional_u8::unpremultiply_rgba;

    let straight = |channel: u8, alpha: u8| match u16::from(alpha) {
        0 => 0,
        255 => channel,
        alpha => ((u16::from(channel) * 255 + alpha / 2) / alpha).min(255) as u8,
    };
    for alpha in 0..=u8::MAX {
        let coverage = vec![f32::from(alpha) / 255.0; 256];
        assert_eq!(contract_pixman_unorm8(coverage[0]), alpha);
        let expected: Vec<u8> = (0..=u8::MAX)
            .flat_map(|channel| [straight(channel, alpha); 3])
            .collect();
        let expected_rgba: Vec<u8> = expected
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, alpha])
            .collect();

        let mut rgb: Vec<u8> = (0..=u8::MAX).flat_map(|channel| [channel; 3]).collect();
        unpremultiply_u8(&mut rgb, &coverage, 3);
        assert_eq!(rgb, expected, "alpha {alpha}");

        let mut rgba: Vec<u8> = (0..=u8::MAX)
            .flat_map(|channel| [channel, channel, channel, alpha])
            .collect();
        unpremultiply_rgba(&mut rgba);
        assert_eq!(rgba, expected_rgba, "alpha {alpha}");
    }
}

#[test]
fn integral_composition_preserves_u16_and_f32_samples() {
    let hits = [hit(0, 0.0), hit(1, 1.0)];
    let u16_tiles = [
        tile(CpuTileData::u16(vec![11]), 1),
        tile(CpuTileData::u16(vec![22]), 1),
    ];
    let f32_tiles = [
        tile(CpuTileData::f32(vec![1.25]), 1),
        tile(CpuTileData::f32(vec![2.5]), 1),
    ];

    let u16_composed = compose_region_tiles(&hits, &u16_tiles, 2, 1, false).unwrap();
    let f32_composed = compose_region_tiles(&hits, &f32_tiles, 2, 1, false).unwrap();

    assert_eq!(u16_composed.data.as_u16().unwrap(), &[11, 22]);
    assert_eq!(f32_composed.data.as_f32().unwrap(), &[1.25, 2.5]);
}

#[test]
fn dense_integral_u8_composition_copies_complete_rows_in_tile_order() {
    let hits = [hit(0, 0.0), hit(2, 2.0)];
    let tiles = [
        tile(CpuTileData::u8(vec![10, 11]), 2),
        tile(CpuTileData::u8(vec![20, 21]), 2),
    ];

    let composed = compose_region_tiles(&hits, &tiles, 4, 1, false).unwrap();

    assert_eq!(composed.data.as_u8().unwrap(), &[10, 11, 20, 21]);
}

#[test]
fn dense_integral_u8_composition_copies_vertical_tiles_in_row_order() {
    let hits = [hit_at(0, 0, 0.0, 0.0), hit_at(0, 2, 0.0, 2.0)];
    let tiles = [
        tile_2d(CpuTileData::u8(vec![10, 11]), 1, 2),
        tile_2d(CpuTileData::u8(vec![20, 21]), 1, 2),
    ];

    let composed = compose_region_tiles(&hits, &tiles, 1, 4, false).unwrap();

    assert_eq!(composed.data.as_u8().unwrap(), &[10, 11, 20, 21]);
}

#[test]
fn composition_rejects_planar_and_mixed_sample_tiles() {
    let planar = Arc::new(CpuTile {
        width: 1,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Planar,
        data: CpuTileData::u8(vec![1]),
    });
    let error = compose_region_tiles(&[hit(0, 0.0)], &[planar], 1, 1, false)
        .expect_err("planar composition must be rejected");
    assert!(error.to_string().contains("planar compositing"));

    let mixed = [
        tile(CpuTileData::u8(vec![1]), 1),
        tile(CpuTileData::u16(vec![2]), 1),
    ];
    let error = compose_region_tiles(&[hit(0, 0.0), hit(1, 1.0)], &mixed, 2, 1, false)
        .expect_err("mixed sample types must be rejected");
    assert!(error.to_string().contains("sample type mismatch"));

    let channel_mismatch = [
        tile(CpuTileData::u8(vec![1]), 1),
        Arc::new(CpuTile {
            width: 1,
            height: 1,
            channels: 2,
            color_space: ColorSpace::Grayscale,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(vec![2, 3]),
        }),
    ];
    let error = compose_region_tiles(&[hit(0, 0.0), hit(1, 1.0)], &channel_mismatch, 2, 1, false)
        .expect_err("mixed channel counts must be rejected");
    assert!(error.to_string().contains("channel count mismatch"));

    let source = TilePairSource::new(channel_mismatch.map(Arc::unwrap_or_clone));
    let request = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (4, 1));
    let batched = composite_region_from_source_in_batches(&source, None, &request, 16, 1)
        .expect_err("batched reads must reject mixed channel counts");
    assert_eq!(batched.to_string(), error.to_string());
}

#[test]
fn composition_rejects_truncated_tile_storage_before_blit() {
    let truncated = tile_2d(CpuTileData::u8(vec![1]), 2, 1);

    let error = compose_region_tiles(&[hit(0, 0.0)], &[truncated], 2, 1, false)
        .expect_err("truncated decoded tiles must not reach slice indexing");

    assert!(error.to_string().contains("CpuTile invariant violated"));
}

#[test]
fn dense_row_planner_rejects_gaps_and_truncated_tiles_and_clips_overflow() {
    let data = [7u8];
    let shape = CompositionShape {
        width: 1,
        height: 1,
        channels: 1,
    };
    let valid_hit = hit(0, 0.0);
    let overflow_hits = [
        hit_at(0, i64::MAX, 0.0, i64::MAX as f64),
        hit_at(i64::MAX, 0, i64::MAX as f64, 0.0),
    ];
    let unit_entry = |hit| DenseIntegralU8Hit {
        hit,
        data: &data,
        width: 1,
        height: 1,
        row_stride: 1,
    };
    for overflow_hit in &overflow_hits {
        assert_eq!(
            compose_dense_integral_u8_rows(&[unit_entry(overflow_hit)], shape, 1).unwrap(),
            None
        );
        assert_eq!(
            compose_dense_integral_u8_rows(
                &[unit_entry(&valid_hit), unit_entry(overflow_hit)],
                shape,
                1
            )
            .unwrap(),
            Some(vec![7])
        );
    }

    let truncated = DenseIntegralU8Hit {
        hit: &valid_hit,
        data: &[],
        width: 1,
        height: 1,
        row_stride: 1,
    };
    let error = compose_dense_integral_u8_rows(&[truncated], shape, 1)
        .expect_err("truncated decoded row must fail");
    assert!(error.to_string().contains("source row exceeds"));

    let complete = DenseIntegralU8Hit {
        hit: &valid_hit,
        data: &data,
        width: 1,
        height: 1,
        row_stride: 1,
    };
    let error = compose_dense_integral_u8_rows(&[complete], shape, 2)
        .expect_err("incorrect output accounting must fail");
    assert!(error.to_string().contains("produced 1 samples, expected 2"));

    let gap_hit = hit(1, 1.0);
    let gap = DenseIntegralU8Hit {
        hit: &gap_hit,
        data: &data,
        width: 1,
        height: 1,
        row_stride: 1,
    };
    let gap_shape = CompositionShape {
        width: 2,
        height: 1,
        channels: 1,
    };
    assert!(compose_dense_integral_u8_rows(&[gap], gap_shape, 2)
        .unwrap()
        .is_none());
}

#[test]
fn integral_clips_offset_the_source_and_skip_placements_past_the_i64_range() {
    assert_eq!(
        IntegralClip::new((-1, 2), (4, 3), (2, 8)),
        Some(IntegralClip {
            x0: 0,
            y0: 2,
            x1: 2,
            y1: 5,
            source_x: 1,
            source_y: 0,
        })
    );
    assert_eq!(IntegralClip::new((i64::MIN, 0), (4, 3), (2, 8)), None);

    let tile = tile_2d(CpuTileData::u8(vec![9; 3]), 1, 1);
    let mut rgba = vec![0u8; 4];
    for dest in [(i64::MAX, 0), (0, i64::MAX)] {
        blit_integral_rgb_saturating_rgba(&mut rgba, (1, 1), &[9; 3], &tile, dest);
    }
    assert_eq!(rgba, [0; 4]);
}

#[test]
fn dense_row_planner_checks_source_offset_and_copy_length_arithmetic() {
    let data = [0u8; 1];
    let offset_hit = hit_at(0, -2, 0.0, -2.0);
    let offset_entry = DenseIntegralU8Hit {
        hit: &offset_hit,
        data: &data,
        width: 1,
        height: 3,
        row_stride: usize::MAX,
    };
    let unit_shape = CompositionShape {
        width: 1,
        height: 1,
        channels: 1,
    };
    let error = compose_dense_integral_u8_rows(&[offset_entry], unit_shape, 1)
        .expect_err("source offset overflow must fail");
    assert!(error.to_string().contains("source offset overflow"));

    let copy_hit = hit(0, 0.0);
    let copy_entry = DenseIntegralU8Hit {
        hit: &copy_hit,
        data: &data,
        width: 2,
        height: 1,
        row_stride: usize::MAX,
    };
    let huge_channel_shape = CompositionShape {
        width: 2,
        height: 1,
        channels: usize::MAX,
    };
    let error = compose_dense_integral_u8_rows(&[copy_entry], huge_channel_shape, 0)
        .expect_err("copy length overflow must fail");
    assert!(error.to_string().contains("copy length overflow"));

    let clipped_hit = hit_at(-2, 0, -2.0, 0.0);
    let clipped_entry = DenseIntegralU8Hit {
        hit: &clipped_hit,
        data: &data,
        width: 3,
        height: 1,
        row_stride: 1,
    };
    let error = compose_dense_integral_u8_rows(&[clipped_entry], huge_channel_shape, 0)
        .expect_err("source x sample offset overflow must fail");
    assert!(error.to_string().contains("source x byte offset overflow"));

    let end_hit = hit_at(0, -1, 0.0, -1.0);
    let end_entry = DenseIntegralU8Hit {
        hit: &end_hit,
        data: &data,
        width: 2,
        height: 2,
        row_stride: usize::MAX - 1,
    };
    let two_pixel_shape = CompositionShape {
        width: 2,
        height: 1,
        channels: 1,
    };
    let error = compose_dense_integral_u8_rows(&[end_entry], two_pixel_shape, 2)
        .expect_err("source row end overflow must fail");
    assert!(error.to_string().contains("source end overflow"));
}

#[test]
fn rgb_crop_rejects_wrong_sample_type_and_output_size_overflow() {
    let wrong_type = CpuTile {
        width: 1,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u16(vec![0; 3]),
    };
    let error = crop_rgb_interleaved_u8_buffer(&wrong_type, 0, 0, 1, 1)
        .expect_err("U16 RGB crop must fail");
    assert!(error.to_string().contains("expects U8 source data"));

    let oversized = CpuTile {
        width: u32::MAX,
        height: u32::MAX,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(Vec::new()),
    };
    let error = crop_rgb_interleaved_u8_buffer(&oversized, 0, 0, u32::MAX, u32::MAX)
        .expect_err("oversized crop allocation must fail");
    assert!(error
        .to_string()
        .contains("destination byte count overflow"));

    // This byte count fits `usize` but exceeds `isize::MAX`, so reserving it would panic.
    #[cfg(target_pointer_width = "64")]
    {
        let error = crop_rgb_interleaved_u8_buffer(&oversized, 0, 0, u32::MAX, 1 << 30)
            .expect_err("crop larger than its source must fail");
        assert!(error.to_string().contains("source row is out of bounds"));
    }

    // The source has enough samples, but the crop spills into the second row.
    assert_eq!(
        crop_interleaved_samples(&[0u8, 1, 2, 3], 1, 2, 1, 0, 2, 1),
        Err("source row is out of bounds")
    );
}

#[test]
fn compositor_boundaries_report_missing_alpha_and_output_size_overflow() {
    let fractional_hit = pixman_hit(0.5, 0.0);
    let source = tile(CpuTileData::u8(vec![1]), 1);
    let mut output = CpuTileData::u8(vec![0]);
    let shape = CompositionShape {
        width: 1,
        height: 1,
        channels: 1,
    };
    let error = blit_region_tile(&mut output, None, &source, &fractional_hit, shape)
        .expect_err("fractional blit without alpha state must fail");
    assert!(error.to_string().contains("alpha buffer missing"));

    let hits = [hit(0, 0.0)];
    let tiles = [source];
    let error = try_compose_dense_integral_u8_region(
        &hits,
        &tiles,
        u32::MAX,
        u32::MAX,
        3,
        &ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
    )
    .expect_err("oversized dense output must fail before allocation");
    assert!(error.to_string().contains("region output size overflow"));

    assert!(checked_total_samples(u32::MAX, u32::MAX, u16::MAX)
        .expect_err("oversized sample count must fail")
        .to_string()
        .contains("region sample count overflow"));
}

#[test]
fn metadata_probe_uses_row_major_order_for_irregular_tiles() {
    let mut tiles = std::collections::HashMap::new();
    tiles.insert((5, 2), TileEntry::new((5.0, 2.0), (1, 1)));
    tiles.insert((9, 1), TileEntry::new((9.0, 1.0), (1, 1)));
    tiles.insert((3, 1), TileEntry::new((3.0, 1.0), (1, 1)));
    let layout = TileLayout::Irregular {
        tile_advance: (1.0, 1.0),
        extra_tiles: (0, 0, 0, 0),
        tiles,
    };

    assert_eq!(metadata_probe_coordinate(&layout), Some((3, 1)));
}

#[test]
fn streamed_batches_resolve_the_first_unit_alone_then_fixed_chunks() {
    assert_eq!(first_then_chunked_batch_ends(0, 3), Vec::<usize>::new());
    assert_eq!(first_then_chunked_batch_ends(1, 3), [1]);
    assert_eq!(first_then_chunked_batch_ends(7, 3), [1, 4, 7]);
    assert_eq!(first_then_chunked_batch_ends(8, 3), [1, 4, 7, 8]);
    assert_eq!(first_then_chunked_batch_ends(3, 0), [1, 2, 3]);
}

#[test]
fn bounded_region_batches_preserve_pixels_and_do_not_load_the_whole_region() {
    let source = StreamingSource {
        dataset: crate::test_support::regular_rgb_dataset_for_test(
            DatasetId::new(78),
            "s0",
            "ser0",
            crate::test_support::RegularLevelForTest {
                dimensions: (16, 1),
                tile_width: 2,
                tile_height: 1,
                tiles_across: 8,
                tiles_down: 1,
            },
        ),
        single_reads: AtomicUsize::new(0),
        batch_reads: AtomicUsize::new(0),
    };
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (16, 1));
    let region = composite_region_from_source_in_batches(&source, None, &req, 16, 3).unwrap();
    let expected: Vec<_> = (1..=8).flat_map(|v| vec![v; 6]).collect();
    assert_eq!(region.as_u8().unwrap(), expected);
    assert_eq!(
        source.batch_reads.load(Ordering::SeqCst),
        2,
        "after the first tile, use two three-tile batches and a final single tile"
    );
    assert_eq!(source.single_reads.load(Ordering::SeqCst), 8);
}

/// Two vertically stacked 4x4 tiles that overlap by 1.5 rows, like stitched
/// Ventana and MIRAX tiles.
struct OverlappingRowsSource {
    dataset: Dataset,
    color_space: ColorSpace,
}

impl OverlappingRowsSource {
    fn new(color_space: ColorSpace, offset_x: f64) -> Self {
        let mut dataset = crate::test_support::regular_rgb_dataset_for_test(
            DatasetId::new(79),
            "s0",
            "ser0",
            crate::test_support::RegularLevelForTest {
                dimensions: (8, 8),
                tile_width: 4,
                tile_height: 4,
                tiles_across: 1,
                tiles_down: 2,
            },
        );
        let tiles = [(0, 0), (0, 1)]
            .into_iter()
            .map(|key| (key, TileEntry::new((offset_x, 0.0), (4, 4))))
            .collect();
        dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Irregular {
            tile_advance: (4.0, 2.5),
            extra_tiles: (1, 0, 0, 0),
            tiles,
        };
        Self {
            dataset,
            color_space,
        }
    }
}

impl SlideReader for OverlappingRowsSource {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        let value = if req.row == 0 { 10 } else { 200 };
        let samples = [value, 90, 160].repeat(4 * 4);
        CpuTile::from_u8_interleaved(4, 4, 3, self.color_space.clone(), samples)
    }
}

#[test]
fn overlapping_irregular_tiles_keep_the_lower_tile_like_openslide() {
    // OpenSlide paints tilemaps from the bottom-right tile back to the top-left
    // under SATURATE, so the first-painted lower tile owns the overlap rows
    // 2.5..4.
    for offset_x in [0.0, 0.25] {
        let source = OverlappingRowsSource::new(ColorSpace::Rgb, offset_x);
        let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (4, 6));
        let region =
            composite_fractional_region_from_source(&source, None, &req, (0.0, 0.0), 64).unwrap();
        let rgba = region.into_rgba().unwrap().into_raw();
        let red_at = |x: usize, y: usize| rgba[(y * 4 + x) * 4];
        assert_eq!(red_at(2, 1), 10, "upper tile alone, offset_x={offset_x}");
        assert_eq!(red_at(2, 3), 200, "overlap belongs to the lower tile");
        assert_eq!(red_at(2, 5), 200, "lower tile alone, offset_x={offset_x}");
    }
}

#[test]
fn fractional_ycbcr_regions_convert_color_and_keep_gaps_transparent() {
    let source = OverlappingRowsSource::new(ColorSpace::YCbCr, 0.25);
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (6, 6));

    let direct = composite_fractional_region_from_source(&source, None, &req, (0.0, 0.0), 64);
    let plan = RegionReadPlan::new(source.dataset(), &req, Some((0.0, 0.0)), 64).unwrap();
    let batched = composite_region_from_plan(&source, None, &req, plan, &[1, 2], None);
    let slide = Slide::from_source_with_cache_bytes(Box::new(source), 1 << 20);
    let public = slide.read_region_subpixel(&req, (0.0, 0.0));

    for region in [direct, batched, public] {
        let region = region.unwrap();
        assert_eq!(region.color_space, ColorSpace::Rgba);
        let rgba = region.into_rgba().unwrap();
        // Upper tile, lower tile, the lower tile's 75% covered edge, then a gap.
        assert_eq!(
            [(2, 1), (2, 5), (0, 5), (5, 1)].map(|(x, y)| rgba.get_pixel(x, y).0),
            [
                [55, 0, 0, 255],
                [245, 190, 133, 255],
                [242, 190, 130, 192],
                [0; 4]
            ]
        );
    }
}

#[test]
fn empty_subpixel_regions_are_transparent_only_for_u8_tiles() {
    for color_space in [ColorSpace::Rgb, ColorSpace::YCbCr] {
        let source = OverlappingRowsSource::new(color_space.clone(), 0.25);
        let req = RegionRequest::new(0usize, 0usize, 0u32, (5, 0), (2, 3));

        let whole_pixel = composite_region_from_source(&source, None, &req, 6).unwrap();
        assert_eq!(whole_pixel.color_space, color_space);
        assert_eq!(whole_pixel.data.as_u8(), Some(&[0; 2 * 3 * 3][..]));

        let direct = composite_fractional_region_from_source(&source, None, &req, (5.0, 0.0), 6);
        let slide = Slide::from_source_with_cache_bytes(Box::new(source), 1 << 20);
        let public = slide.read_region_subpixel(&req, (0.0, 0.0));
        for region in [direct, public] {
            let region = region.unwrap();
            assert_eq!(region.color_space, ColorSpace::Rgba);
            assert_eq!(region.data.as_u8(), Some(&[0; 2 * 3 * 4][..]));
        }
    }

    // ZVI JPEG planes decode to 8 bits even when their series declares 16.
    let rgb8 = CpuTile::from_u8_interleaved(2, 1, 3, ColorSpace::Rgb, vec![9; 6]).unwrap();
    let gray16 = Arc::unwrap_or_clone(tile(CpuTileData::u16(vec![9; 2]), 2));
    let req = RegionRequest::new(0usize, 0usize, 0u32, (6, 0), (2, 1));
    let [from_u8, from_u16] = [rgb8, gray16].map(|decoded| {
        let mut source = TilePairSource::new([decoded.clone(), decoded]);
        source.dataset.scenes[0].series[0].sample_type = SampleType::Uint16;
        composite_fractional_region_from_source(&source, None, &req, (6.5, 0.0), 2).unwrap()
    });
    assert_eq!(from_u8.color_space, ColorSpace::Rgba);
    assert_eq!(from_u8.data.as_u8(), Some(&[0; 2 * 4][..]));
    assert_eq!(from_u16.color_space, ColorSpace::Grayscale);
    assert_eq!(from_u16.data.as_u16(), Some(&[0; 2][..]));
}

#[test]
fn pixman_positioned_u16_tiles_keep_their_samples() {
    let hits = [pixman_hit(0.0, 0.0), pixman_hit(3.0, 0.0)];
    let tiles = [
        tile(CpuTileData::u16(vec![1000, 2000]), 2),
        tile(CpuTileData::u16(vec![3000, 4000]), 2),
    ];
    let composed = compose_region_tiles(&hits, &tiles, 5, 1, false).unwrap();
    assert_eq!(composed.channels, 1);
    assert_eq!(
        composed.data.as_u16(),
        Some(&[1000, 2000, 0, 3000, 4000][..])
    );
    assert!(matches!(
        compose_region_tiles(&hits, &tiles, 5, 1, true),
        Err(WsiError::DisplayConversion(_))
    ));
}

#[test]
fn pixman_positioned_integral_u8_tiles_leave_gaps_empty() {
    let hits = [pixman_hit(0.0, 0.0), pixman_hit(3.0, 0.0)];
    let tiles = [
        tile(CpuTileData::u8(vec![10, 20]), 2),
        tile(CpuTileData::u8(vec![30, 40]), 2),
    ];
    let composed = compose_region_tiles(&hits, &tiles, 5, 1, false).unwrap();
    assert_eq!(composed.data.as_u8(), Some(&[10, 20, 0, 30, 40][..]));
}
