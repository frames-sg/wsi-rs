use crate::core::registry::composition::integral::IntegralClip;
use crate::core::registry::composition::region::CompositionShape;
use crate::core::types::{ColorSpace, CpuTile, CpuTileData, CpuTileLayout, TileHit};
use crate::error::WsiError;

pub(super) fn blit_fractional_saturating_u8(
    out: &mut [u8],
    alpha: &mut [f32],
    tile_data: &[u8],
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
) {
    blit_fractional::<false>(out, alpha, tile_data, &[], tile, hit, shape);
}

/// Whether a tile carries straight alpha that Pixman-compatible composition
/// treats as coverage, like OpenSlide's premultiplied ARGB tile surfaces.
pub(super) fn is_alpha_source(tile: &CpuTile) -> bool {
    tile.channels == 4
        && tile.color_space == ColorSpace::Rgba
        && tile.layout == CpuTileLayout::Interleaved
        && matches!(tile.data, CpuTileData::U8(_))
}

/// Scratch reused across the tiles of one region.
#[derive(Default)]
pub(super) struct RgbaBandScratch {
    color: Vec<u8>,
    coverage: Vec<f32>,
    source_color: Vec<u8>,
    source_coverage: Vec<u8>,
}

/// Target pixels per band (112 KiB of band scratch). Clips wider than 1024
/// pixels can exceed it.
const RGBA_BAND_PIXELS: usize = 16 * 1024;
/// Bands of at least this many rows leave `blit_fractional` room for its
/// horizontal sampling table, which keeps interior runs vectorized.
const RGBA_MIN_BAND_ROWS: usize = 16;

/// Paints a tile into premultiplied RGBA. Pixman contracts coverage to unorm8
/// after every source, so an alpha byte retains the exact state. Bands avoid a
/// full coverage image and a second full-size image at completion.
pub(super) fn blit_premultiplied_rgba(
    out: &mut [u8],
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
    scratch: &mut RgbaBandScratch,
) -> Result<(), WsiError> {
    blit_premultiplied_rgba_in_bands(
        out,
        tile,
        hit,
        shape,
        scratch,
        (RGBA_BAND_PIXELS, RGBA_MIN_BAND_ROWS),
    )
}

/// `min_rows` applies before band heights are rebalanced, so bands can be
/// shorter. Bands shift placement by whole pixels, so every output pixel
/// keeps its source taps and weights.
pub(super) fn blit_premultiplied_rgba_in_bands(
    out: &mut [u8],
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
    scratch: &mut RgbaBandScratch,
    (band_pixels, min_rows): (usize, usize),
) -> Result<(), WsiError> {
    let RgbaBandScratch {
        color: band_color,
        coverage: band_alpha,
        source_color,
        source_coverage,
    } = scratch;
    let bytes = tile
        .as_u8()
        .ok_or_else(|| WsiError::DisplayConversion("RGBA composition requires u8 source".into()))?;
    let alpha_source = is_alpha_source(tile);
    let color = if alpha_source {
        premultiply_rgba_source(bytes, source_color, source_coverage);
        source_color.as_slice()
    } else if tile.channels == 3
        && tile.color_space == ColorSpace::Rgb
        && tile.layout == CpuTileLayout::Interleaved
    {
        bytes
    } else {
        return Err(WsiError::DisplayConversion(
            "RGBA composition requires RGB8 or RGBA8 source".into(),
        ));
    };
    let Some((x, y)) = hit.cairo_fixed_dest else {
        return Err(WsiError::DisplayConversion(
            "RGBA composition requires Pixman-placed output".into(),
        ));
    };
    let Some(((start_x, start_y), (end_x, end_y))) = fractional_clip((x, y), tile, shape) else {
        return Ok(());
    };
    let mut band_hit = hit.clone();
    // Preserve the complete paint's filter selection when clipping to bands.
    band_hit.cairo_rgb24 &= opaque_clip_covers_taps(
        (x, y),
        (start_x, start_y),
        (end_x, end_y),
        (tile.width, tile.height),
    );
    let band_width = end_x - start_x;
    let band_rows = (band_pixels / band_width).max(min_rows).max(1);
    // Rebalance heights to limit a thin final band.
    let bands = (end_y - start_y).div_ceil(band_rows);
    let band_rows = (end_y - start_y).div_ceil(bands);
    for band_start in (start_y..end_y).step_by(band_rows) {
        let band_end = (band_start + band_rows).min(end_y);
        let pixels = band_width * (band_end - band_start);
        band_color.resize(pixels * 3, 0);
        band_alpha.resize(pixels, 0.0);
        for (row, (rgb, alpha)) in (band_start..band_end).zip(
            band_color[..pixels * 3]
                .chunks_exact_mut(band_width * 3)
                .zip(band_alpha[..pixels].chunks_exact_mut(band_width)),
        ) {
            let destination =
                &out[(row * shape.width + start_x) * 4..(row * shape.width + end_x) * 4];
            // Rows no earlier tile reached are empty premultiplied pixels.
            if destination
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == [0; 4])
            {
                rgb.fill(0);
                alpha.fill(0.0);
                continue;
            }
            for ((pixel, rgb), alpha) in destination
                .as_chunks::<4>()
                .0
                .iter()
                .zip(rgb.as_chunks_mut::<3>().0)
                .zip(alpha)
            {
                rgb.copy_from_slice(&pixel[..3]);
                *alpha = unorm8_to_float(pixel[3]);
            }
        }
        let (band_color, band_alpha) = (&mut band_color[..pixels * 3], &mut band_alpha[..pixels]);
        let band_shape = CompositionShape {
            width: band_width,
            height: band_end - band_start,
            channels: 3,
        };
        band_hit.cairo_fixed_dest = Some((x - start_x as f64, y - band_start as f64));
        if alpha_source {
            blit_fractional::<true>(
                band_color,
                band_alpha,
                color,
                source_coverage,
                tile,
                &band_hit,
                band_shape,
            );
        } else {
            blit_fractional::<false>(
                band_color,
                band_alpha,
                color,
                &[],
                tile,
                &band_hit,
                band_shape,
            );
        }
        for (row, (rgb, alpha)) in (band_start..band_end).zip(
            band_color
                .chunks_exact(band_width * 3)
                .zip(band_alpha.chunks_exact(band_width)),
        ) {
            let destination =
                &mut out[(row * shape.width + start_x) * 4..(row * shape.width + end_x) * 4];
            for ((pixel, rgb), &alpha) in destination
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(rgb.as_chunks::<3>().0)
                .zip(alpha)
            {
                pixel[..3].copy_from_slice(rgb);
                pixel[3] = contract_pixman_unorm8(alpha);
            }
        }
    }
    Ok(())
}

/// Splits straight-alpha RGBA8 into premultiplied color and coverage with
/// exact unorm8 rounding, as Cairo samples it.
fn premultiply_rgba_source(rgba: &[u8], color: &mut Vec<u8>, coverage: &mut Vec<u8>) {
    color.clear();
    coverage.clear();
    color.reserve(rgba.len() / 4 * 3);
    coverage.reserve(rgba.len() / 4);
    for pixel in rgba.as_chunks::<4>().0 {
        let alpha = u16::from(pixel[3]);
        color.extend(
            pixel[..3]
                .iter()
                .map(|&c| ((u16::from(c) * alpha + 127) / 255) as u8),
        );
        coverage.push(pixel[3]);
    }
}

/// Output pixels `[start, end)` that bilinear sampling of `tile` placed at
/// fractional `dest` can reach, or `None` when the tile misses the output.
fn fractional_clip(
    dest: (f64, f64),
    tile: &CpuTile,
    shape: CompositionShape,
) -> Option<((usize, usize), (usize, usize))> {
    let start = (
        dest.0.floor().max(0.0) as usize,
        dest.1.floor().max(0.0) as usize,
    );
    let end = (
        (dest.0 + f64::from(tile.width))
            .ceil()
            .min(shape.width as f64) as usize,
        (dest.1 + f64::from(tile.height))
            .ceil()
            .min(shape.height as f64) as usize,
    );
    (start.0 < end.0 && start.1 < end.1).then_some((start, end))
}

/// Whether a source placed at `dest` keeps every bilinear tap of the clipped
/// paint area `[start, end)` inside the tile. Pixman then reduces SATURATE to
/// OVER_REVERSE for an opaque source and selects its narrow 7-bit filter,
/// whose integer truncation differs from float contraction.
fn opaque_clip_covers_taps(
    dest: (f64, f64),
    start: (usize, usize),
    end: (usize, usize),
    tile: (u32, u32),
) -> bool {
    (start.0 as f64 - dest.0).floor() >= 0.0
        && (start.1 as f64 - dest.1).floor() >= 0.0
        && ((end.0 - 1) as f64 - dest.0).floor() + 1.0 < f64::from(tile.0)
        && ((end.1 - 1) as f64 - dest.1).floor() + 1.0 < f64::from(tile.1)
}

pub(super) fn unpremultiply_rgba(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        unpremultiply_pixel(&mut pixel[..3], alpha);
    }
}

/// Converts premultiplied `channels` to straight alpha, rounding to nearest.
#[inline]
fn unpremultiply_pixel(channels: &mut [u8], alpha: u16) {
    if alpha == 0 {
        channels.fill(0);
    } else if alpha < 255 {
        for channel in channels {
            *channel = ((u16::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
        }
    }
}

/// SATURATE-composites a straight-alpha RGBA tile into RGB output with the
/// source alpha as coverage.
pub(super) fn blit_alpha_source_saturating_u8(
    out: &mut [u8],
    alpha: &mut [f32],
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
) -> Result<(), WsiError> {
    let Some(rgba) = tile.data.as_u8().filter(|_| is_alpha_source(tile)) else {
        return Err(WsiError::DisplayConversion(
            "alpha-source composition expects interleaved RGBA8 tiles".into(),
        ));
    };
    if shape.channels != 3 || hit.cairo_fixed_dest.is_none() {
        return Err(WsiError::DisplayConversion(
            "alpha-source composition requires Pixman-placed RGB output".into(),
        ));
    }
    let mut color = Vec::new();
    let mut coverage = Vec::new();
    premultiply_rgba_source(rgba, &mut color, &mut coverage);
    blit_fractional::<true>(out, alpha, &color, &coverage, tile, hit, shape);
    Ok(())
}

/// `ALPHA` is const to keep sampling branches out of the per-pixel loop.
fn blit_fractional<const ALPHA: bool>(
    out: &mut [u8],
    alpha: &mut [f32],
    tile_data: &[u8],
    tile_alpha: &[u8],
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
) {
    let tile_width = i64::from(tile.width);
    let tile_height = i64::from(tile.height);
    let raster_dest = hit
        .cairo_fixed_dest
        .unwrap_or((hit.dest_x_f64, hit.dest_y_f64));
    // The integral shortcut assumes an opaque source; alpha sources take the
    // general path, whose integral-position weights are exactly (1, 0).
    if !ALPHA && raster_dest.0.fract() == 0.0 && raster_dest.1.fract() == 0.0 {
        let dest = (raster_dest.0 as i64, raster_dest.1 as i64);
        blit_integral_saturating(out, alpha, tile_data, tile, dest, shape);
        return;
    }
    let Some(((start_x, start_y), (end_x, end_y))) = fractional_clip(raster_dest, tile, shape)
    else {
        return;
    };
    let channels = shape.channels;
    let out_row_stride = shape.width * channels;
    let tile_row_stride = tile_width as usize * channels;

    let source_x = start_x as f64 - raster_dest.0;
    let source_y = start_y as f64 - raster_dest.1;
    if !ALPHA
        && hit.cairo_rgb24
        && opaque_clip_covers_taps(
            raster_dest,
            (start_x, start_y),
            (end_x, end_y),
            (tile.width, tile.height),
        )
    {
        let weights = super::subtile::pixman_bilinear_weights(
            (source_x.fract() * 128.0) as u32,
            (source_y.fract() * 128.0) as u32,
        );
        let first_x = source_x.floor() as usize;
        let first_y = source_y.floor() as usize;
        for y in start_y..end_y {
            for x in start_x..end_x {
                let pixel = y * shape.width + x;
                let remaining = u32::from(255 - contract_pixman_unorm8(alpha[pixel]));
                if remaining == 0 {
                    continue;
                }
                let source =
                    (first_y + y - start_y) * tile_row_stride + (first_x + x - start_x) * channels;
                for channel in 0..channels {
                    let sample = [
                        tile_data[source + channel],
                        tile_data[source + channels + channel],
                        tile_data[source + tile_row_stride + channel],
                        tile_data[source + tile_row_stride + channels + channel],
                    ]
                    .into_iter()
                    .zip(weights)
                    .map(|(value, weight)| u32::from(value) * weight)
                    .sum::<u32>()
                        >> 16;
                    let target = pixel * channels + channel;
                    out[target] =
                        out[target].saturating_add(((sample * remaining + 127) / 255) as u8);
                }
                alpha[pixel] = 1.0;
            }
        }
        return;
    }

    // Admission reserves RGBA output. RGB/gray composition leaves enough space
    // for a bounded horizontal table; RGBA and very thin strips use scalar
    // sampling without an extra allocation.
    let table_bytes = (end_x - start_x).saturating_mul(std::mem::size_of::<(i64, f32, f32)>());
    let spare_output = shape
        .width
        .saturating_mul(shape.height)
        .saturating_mul(4_usize.saturating_sub(channels));
    let horizontal = (table_bytes <= spare_output).then(|| {
        (start_x..end_x)
            .map(|x| sampling_axis(x, raster_dest.0))
            .collect::<Vec<_>>()
    });
    for out_y in start_y..end_y {
        let (y0, wy0, wy1) = sampling_axis(out_y, raster_dest.1);
        let row0 = TileTap::axis(y0, tile_height, tile_row_stride, tile.width as usize);
        let row1 = TileTap::axis(y0 + 1, tile_height, tile_row_stride, tile.width as usize);
        let interior_row = !ALPHA && y0 >= 0 && y0 + 1 < tile_height;
        let mut resume_x = start_x;
        for out_x in start_x..end_x {
            if out_x < resume_x {
                continue;
            }
            if let (true, Some(horizontal)) = (interior_row, horizontal.as_deref()) {
                let alpha_row = out_y * shape.width;
                let run = find_interior_run(
                    horizontal,
                    &alpha[alpha_row + start_x..alpha_row + end_x],
                    out_x - start_x,
                    tile_width,
                );
                if let Some((x0, wx0, wx1, pixels)) = run {
                    let row = out_y * out_row_stride + out_x * channels;
                    let source = x0 as usize * channels;
                    let row0 = y0 as usize * tile_row_stride + source;
                    let row1 = row0 + tile_row_stride;
                    let bytes = pixels * channels;
                    blit_opaque_interior_run(
                        &mut out[row..row + bytes],
                        &mut alpha[out_y * shape.width + out_x..][..pixels],
                        [
                            &tile_data[row0..row0 + bytes + channels],
                            &tile_data[row1..row1 + bytes + channels],
                        ],
                        [wx0 * wy0, wx1 * wy0, wx0 * wy1, wx1 * wy1],
                        channels,
                    );
                    resume_x = out_x + pixels;
                    continue;
                }
            }
            let (x0, wx0, wx1) = horizontal.as_ref().map_or_else(
                || sampling_axis(out_x, raster_dest.0),
                |horizontal| horizontal[out_x - start_x],
            );
            let dest_offset = out_y * out_row_stride + out_x * channels;
            let alpha_offset = out_y * shape.width + out_x;
            let dest_alpha = alpha[alpha_offset];
            if dest_alpha >= 1.0 {
                continue;
            }
            let col0 = TileTap::axis(x0, tile_width, channels, 1);
            let col1 = TileTap::axis(x0 + 1, tile_width, channels, 1);
            let taps = [
                row0.join(col0),
                row0.join(col1),
                row1.join(col0),
                row1.join(col1),
            ];
            // Out-of-bounds taps contribute zero weight and a zero sample,
            // exactly as the reference's skipped taps do.
            let weights = [
                taps[0].weight(wx0 * wy0),
                taps[1].weight(wx1 * wy0),
                taps[2].weight(wx0 * wy1),
                taps[3].weight(wx1 * wy1),
            ];
            let source_alpha = pixman_bilinear_interpolate(
                [
                    taps[0].coverage::<ALPHA>(tile_alpha),
                    taps[1].coverage::<ALPHA>(tile_alpha),
                    taps[2].coverage::<ALPHA>(tile_alpha),
                    taps[3].coverage::<ALPHA>(tile_alpha),
                ],
                weights,
            );
            if source_alpha <= 0.0 {
                continue;
            }
            // OpenSlide paints irregular tilemaps with Cairo's SATURATE operator, which
            // fills only the destination's remaining alpha and never replaces pixels an
            // earlier tile painted.
            let source_factor = ((1.0 - dest_alpha) / source_alpha).min(1.0);
            let out_alpha = source_alpha.mul_add(source_factor, dest_alpha).min(1.0);

            for channel in 0..channels {
                let sample = |tap: TileTap| unorm8_to_float(tap.sample(tile_data, channel));
                let samples = [
                    sample(taps[0]),
                    sample(taps[1]),
                    sample(taps[2]),
                    sample(taps[3]),
                ];
                let destination = out[dest_offset + channel];
                let source_premult = pixman_bilinear_interpolate(samples, weights);
                let value = source_premult.mul_add(source_factor, unorm8_to_float(destination));
                out[dest_offset + channel] = contract_pixman_unorm8(value);
            }
            alpha[alpha_offset] = unorm8_to_float(contract_pixman_unorm8(out_alpha));
        }
    }
}

/// Finds the run from `index` with consecutive in-bounds source columns, equal
/// weights and zero coverage. `alpha_row` aligns with `horizontal`. Returns
/// the first source column, its weights and the run length.
#[inline(always)]
fn find_interior_run(
    horizontal: &[(i64, f32, f32)],
    alpha_row: &[f32],
    index: usize,
    tile_width: i64,
) -> Option<(i64, f32, f32, usize)> {
    let (x0, wx0, wx1) = horizontal[index];
    let pixels = horizontal[index..]
        .iter()
        .zip(&alpha_row[index..])
        .zip(x0..)
        .take_while(|((&(x, w0, w1), &coverage), expected)| {
            x == *expected
                && x >= 0
                && x + 1 < tile_width
                && (w0, w1) == (wx0, wx1)
                && coverage == 0.0
        })
        .count();
    (pixels > 0).then_some((x0, wx0, wx1, pixels))
}

/// SATURATE for a run of zero-coverage pixels whose four taps are in bounds
/// and share one set of weights. This is the generic Pixman arithmetic with
/// the coverage terms constant, so LLVM can vectorize it across the run.
#[inline(always)]
fn blit_opaque_interior_run(
    out: &mut [u8],
    alpha: &mut [f32],
    rows: [&[u8]; 2],
    weights: [f32; 4],
    channels: usize,
) {
    let source_alpha = pixman_bilinear_interpolate([1.0; 4], weights);
    let source_factor = (1.0 / source_alpha).min(1.0);
    let out_alpha = source_alpha.mul_add(source_factor, 0.0).min(1.0);
    for (index, destination) in out.iter_mut().enumerate() {
        let samples = [
            rows[0][index],
            rows[0][index + channels],
            rows[1][index],
            rows[1][index + channels],
        ]
        .map(unorm8_to_float);
        let source_premult = pixman_bilinear_interpolate(samples, weights);
        *destination = contract_pixman_unorm8(
            source_premult.mul_add(source_factor, unorm8_to_float(*destination)),
        );
    }
    alpha.fill(unorm8_to_float(contract_pixman_unorm8(out_alpha)));
}

/// Pixman-exact SATURATE for an integral placement. Each output pixel samples
/// one source pixel with unit weight, and `contract(s / 255) == s` lets
/// uncovered pixels copy the source exactly.
fn blit_integral_saturating(
    out: &mut [u8],
    alpha: &mut [f32],
    tile_data: &[u8],
    tile: &CpuTile,
    dest: (i64, i64),
    shape: CompositionShape,
) {
    let channels = shape.channels;
    let Some(clip) =
        IntegralClip::new(dest, (tile.width, tile.height), (shape.width, shape.height))
    else {
        return;
    };
    let tile_row_stride = tile.width as usize * channels;
    let opaque = unorm8_to_float(u8::MAX);
    for row in 0..clip.height() {
        let source_row = (clip.source_y + row) * tile_row_stride;
        let alpha_row = (clip.y0 + row) * shape.width;
        let row_alpha = &mut alpha[alpha_row + clip.x0..alpha_row + clip.x1];
        if row_alpha.iter().all(|&coverage| coverage == 0.0) {
            let source = source_row + clip.source_x * channels;
            let target = (alpha_row + clip.x0) * channels;
            let bytes = row_alpha.len() * channels;
            out[target..target + bytes].copy_from_slice(&tile_data[source..source + bytes]);
            row_alpha.fill(opaque);
            continue;
        }
        for column in 0..clip.width() {
            let pixel = alpha_row + clip.x0 + column;
            let dest_alpha = alpha[pixel];
            if dest_alpha >= 1.0 {
                continue;
            }
            let source = source_row + (clip.source_x + column) * channels;
            let target = pixel * channels;
            if dest_alpha == 0.0 {
                // A pixel with zero coverage still holds zero samples.
                out[target..target + channels]
                    .copy_from_slice(&tile_data[source..source + channels]);
                alpha[pixel] = opaque;
                continue;
            }
            let factor = (1.0 - dest_alpha).min(1.0);
            let out_alpha = 1.0_f32.mul_add(factor, dest_alpha).min(1.0);
            for channel in 0..channels {
                let value = unorm8_to_float(tile_data[source + channel])
                    .mul_add(factor, unorm8_to_float(out[target + channel]));
                out[target + channel] = contract_pixman_unorm8(value);
            }
            alpha[pixel] = unorm8_to_float(contract_pixman_unorm8(out_alpha));
        }
    }
}

/// One bilinear source tap. An out-of-bounds tap reads byte zero of the tile
/// and masks it, so the channel loop stays branch-free and in bounds.
#[derive(Clone, Copy)]
struct TileTap {
    offset: usize,
    pixel: usize,
    mask: u8,
}

impl TileTap {
    #[inline(always)]
    fn axis(position: i64, extent: i64, stride: usize, pixel_stride: usize) -> Self {
        if (0..extent).contains(&position) {
            Self {
                offset: position as usize * stride,
                pixel: position as usize * pixel_stride,
                mask: u8::MAX,
            }
        } else {
            Self {
                offset: 0,
                pixel: 0,
                mask: 0,
            }
        }
    }

    #[inline(always)]
    fn join(self, column: Self) -> Self {
        let mask = self.mask & column.mask;
        if mask == 0 {
            return Self {
                offset: 0,
                pixel: 0,
                mask,
            };
        }
        Self {
            offset: self.offset + column.offset,
            pixel: self.pixel + column.pixel,
            mask,
        }
    }

    #[inline(always)]
    fn weight(self, weight: f32) -> f32 {
        if self.mask == 0 {
            0.0
        } else {
            weight
        }
    }

    #[inline(always)]
    fn coverage<const ALPHA: bool>(self, tile_alpha: &[u8]) -> f32 {
        if ALPHA {
            if self.mask == 0 {
                0.0
            } else {
                unorm8_to_float(tile_alpha[self.pixel])
            }
        } else {
            f32::from(self.mask & 1)
        }
    }

    #[inline(always)]
    fn sample(self, tile_data: &[u8], channel: usize) -> u8 {
        tile_data[self.offset + channel] & self.mask
    }
}

fn sampling_axis(out: usize, dest: f64) -> (i64, f32, f32) {
    let source = out as f64 - dest;
    let low = source.floor() as i64;
    let high_weight = (source - low as f64) as f32;
    (low, 1.0_f32 - high_weight, high_weight)
}

#[cfg(test)]
#[path = "fractional_u8/tests/reference.rs"]
pub(super) mod reference;

#[inline]
pub(super) fn pixman_bilinear_interpolate(values: [f32; 4], weights: [f32; 4]) -> f32 {
    values[3].mul_add(
        weights[3],
        values[2].mul_add(
            weights[2],
            values[1].mul_add(weights[1], values[0] * weights[0]),
        ),
    )
}

pub(super) fn unpremultiply_u8(pixels: &mut [u8], alpha: &[f32], channels: usize) {
    for (pixel, &alpha) in pixels.chunks_exact_mut(channels).zip(alpha) {
        unpremultiply_pixel(pixel, (alpha * 255.0).round() as u16);
    }
}

/// Pixman multiplies by the rounded reciprocal, which can differ from dividing.
#[inline]
pub(super) fn unorm8_to_float(value: u8) -> f32 {
    value as f32 * (1.0_f32 / 255.0_f32)
}

pub(super) fn contract_pixman_unorm8(value: f32) -> u8 {
    let quantized = (value.clamp(0.0, 1.0) * 256.0) as u16;
    (quantized - (quantized >> 8)) as u8
}
