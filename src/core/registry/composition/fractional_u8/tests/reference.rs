use super::*;
pub(in crate::core::registry::composition) fn blit_fractional_saturating_u8(
    out: &mut [u8],
    alpha: &mut [f32],
    tile_data: &[u8],
    tile: &CpuTile,
    hit: &TileHit,
    shape: CompositionShape,
) {
    let tile_width = i64::from(tile.width);
    let tile_height = i64::from(tile.height);
    let raster_dest = hit
        .cairo_fixed_dest
        .unwrap_or((hit.dest_x_f64, hit.dest_y_f64));
    let start_x = raster_dest.0.floor().max(0.0) as usize;
    let start_y = raster_dest.1.floor().max(0.0) as usize;
    let end_x = (raster_dest.0 + tile_width as f64)
        .ceil()
        .min(shape.width as f64) as usize;
    let end_y = (raster_dest.1 + tile_height as f64)
        .ceil()
        .min(shape.height as f64) as usize;
    let out_row_stride = shape.width * shape.channels;
    let tile_row_stride = tile_width as usize * shape.channels;

    for out_y in start_y..end_y {
        for out_x in start_x..end_x {
            let sample = bilinear_sample(out_x, out_y, raster_dest);
            let BilinearSample {
                x0,
                x1,
                y0,
                y1,
                a00,
                a10,
                a01,
                a11,
            } = sample;
            let dest_offset = out_y * out_row_stride + out_x * shape.channels;
            let alpha_offset = out_y * shape.width + out_x;

            let in_bounds = |x: i64, y: i64| x >= 0 && x < tile_width && y >= 0 && y < tile_height;
            let a00 = if in_bounds(x0, y0) { a00 } else { 0.0 };
            let a10 = if in_bounds(x1, y0) { a10 } else { 0.0 };
            let a01 = if in_bounds(x0, y1) { a01 } else { 0.0 };
            let a11 = if in_bounds(x1, y1) { a11 } else { 0.0 };
            let source_alpha = pixman_bilinear_interpolate(
                [
                    in_bounds(x0, y0) as u8 as f32,
                    in_bounds(x1, y0) as u8 as f32,
                    in_bounds(x0, y1) as u8 as f32,
                    in_bounds(x1, y1) as u8 as f32,
                ],
                [a00, a10, a01, a11],
            );
            if source_alpha <= 0.0 {
                continue;
            }

            let p00 = in_bounds(x0, y0)
                .then(|| (y0 as usize * tile_row_stride) + x0 as usize * shape.channels);
            let p10 = in_bounds(x1, y0)
                .then(|| (y0 as usize * tile_row_stride) + x1 as usize * shape.channels);
            let p01 = in_bounds(x0, y1)
                .then(|| (y1 as usize * tile_row_stride) + x0 as usize * shape.channels);
            let p11 = in_bounds(x1, y1)
                .then(|| (y1 as usize * tile_row_stride) + x1 as usize * shape.channels);
            let dest_alpha = alpha[alpha_offset];
            if dest_alpha >= 1.0 {
                continue;
            }
            let source_factor = ((1.0 - dest_alpha) / source_alpha).min(1.0);
            let out_alpha = source_alpha.mul_add(source_factor, dest_alpha).min(1.0);

            for channel in 0..shape.channels {
                let samples = [p00, p10, p01, p11];
                let source_premult = pixman_bilinear_interpolate(
                    samples.map(|index| {
                        index
                            .map(|index| unorm8_to_float(tile_data[index + channel]))
                            .unwrap_or(0.0)
                    }),
                    [a00, a10, a01, a11],
                );
                let dest_premult = unorm8_to_float(out[dest_offset + channel]);
                let out_premult = source_premult.mul_add(source_factor, dest_premult);
                out[dest_offset + channel] = contract_pixman_unorm8(out_premult);
            }
            alpha[alpha_offset] = unorm8_to_float(contract_pixman_unorm8(out_alpha));
        }
    }
}

#[derive(Clone, Copy)]
struct BilinearSample {
    x0: i64,
    x1: i64,
    y0: i64,
    y1: i64,
    a00: f32,
    a10: f32,
    a01: f32,
    a11: f32,
}

fn bilinear_sample(out_x: usize, out_y: usize, dest: (f64, f64)) -> BilinearSample {
    let src_x = out_x as f64 - dest.0;
    let src_y = out_y as f64 - dest.1;
    let x0 = src_x.floor() as i64;
    let y0 = src_y.floor() as i64;
    let wx1 = (src_x - x0 as f64) as f32;
    let wy1 = (src_y - y0 as f64) as f32;
    let wx0 = 1.0_f32 - wx1;
    let wy0 = 1.0_f32 - wy1;
    BilinearSample {
        x0,
        x1: x0 + 1,
        y0,
        y1: y0 + 1,
        a00: wx0 * wy0,
        a10: wx1 * wy0,
        a01: wx0 * wy1,
        a11: wx1 * wy1,
    }
}
