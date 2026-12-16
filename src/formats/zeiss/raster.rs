use super::*;

pub(super) fn rgb_u8_tile(width: u32, height: u32, data: Vec<u8>) -> Result<CpuTile, WsiError> {
    CpuTile::new(
        width,
        height,
        3,
        ColorSpace::Rgb,
        CpuTileLayout::Interleaved,
        CpuTileData::u8(data),
    )
}

/// Where a source raster placed at an offset overlaps a destination raster.
struct Overlap {
    /// First overlapping pixel of the source.
    source: (usize, usize),
    /// First overlapping pixel of the destination.
    destination: (usize, usize),
    columns: usize,
    rows: usize,
}

impl Overlap {
    fn new(
        source: (u32, u32),
        destination: (u32, u32),
        (offset_x, offset_y): (i32, i32),
    ) -> Option<Self> {
        let placed = IntRect::new(offset_x, offset_y, source.0 as i32, source.1 as i32);
        let bounds = IntRect::new(0, 0, destination.0 as i32, destination.1 as i32);
        let overlap = placed.intersect(bounds)?;
        Some(Self {
            source: (
                (overlap.x - offset_x) as usize,
                (overlap.y - offset_y) as usize,
            ),
            destination: (overlap.x as usize, overlap.y as usize),
            columns: overlap.w as usize,
            rows: overlap.h as usize,
        })
    }
}

/// Byte offset of the pixel `row` rows below `origin` in a raster with
/// `stride`-byte rows and `pixel_bytes`-byte pixels.
fn row_offset(
    origin: (usize, usize),
    row: usize,
    stride: usize,
    pixel_bytes: usize,
) -> Option<usize> {
    (origin.1 + row)
        .checked_mul(stride)?
        .checked_add(origin.0 * pixel_bytes)
}

fn offset_overflow(raster: &str) -> WsiError {
    WsiError::DisplayConversion(format!("Zeiss {raster} offset overflow"))
}

pub(super) fn blit_tile(
    destination: &mut Bitmap,
    source: &Bitmap,
    offset_x: i32,
    offset_y: i32,
) -> Result<(), WsiError> {
    if destination.pixel_type != source.pixel_type {
        return Err(WsiError::DisplayConversion(
            "cannot compose Zeiss tiles with mismatched pixel types".into(),
        ));
    }
    let Some(overlap) = Overlap::new(
        (source.width, source.height),
        (destination.width, destination.height),
        (offset_x, offset_y),
    ) else {
        return Ok(());
    };

    let pixel_bytes = destination.pixel_type.bytes_per_pixel();
    let row_bytes = overlap.columns * pixel_bytes;
    for row in 0..overlap.rows {
        let src = row_offset(overlap.source, row, source.stride, pixel_bytes)
            .ok_or_else(|| offset_overflow("source tile"))?;
        let dst = row_offset(overlap.destination, row, destination.stride, pixel_bytes)
            .ok_or_else(|| offset_overflow("destination tile"))?;
        destination.data[dst..dst + row_bytes].copy_from_slice(&source.data[src..src + row_bytes]);
    }
    Ok(())
}

pub(super) struct RgbSample<'a> {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) data: &'a [u8],
}

pub(super) fn blit_rgb_sample(
    destination: &mut [u8],
    dest_size: (u32, u32),
    source: RgbSample<'_>,
    offset: (i32, i32),
) -> Result<(), WsiError> {
    let Some(overlap) = Overlap::new((source.width, source.height), dest_size, offset) else {
        return Ok(());
    };

    let row_bytes = overlap.columns * 3;
    for row in 0..overlap.rows {
        let src = row_offset(overlap.source, row, source.width as usize * 3, 3)
            .ok_or_else(|| offset_overflow("source RGB tile"))?;
        let dst = row_offset(overlap.destination, row, dest_size.0 as usize * 3, 3)
            .ok_or_else(|| offset_overflow("destination RGB tile"))?;
        destination[dst..dst + row_bytes].copy_from_slice(&source.data[src..src + row_bytes]);
    }
    Ok(())
}

pub(super) fn blit_raw_uncompressed_rgb_subblock(
    destination: &mut [u8],
    dest_width: u32,
    dest_height: u32,
    raw: &RawSubBlock,
    offset_x: i32,
    offset_y: i32,
) -> Result<(), WsiError> {
    let Some(overlap) = Overlap::new(
        (raw.info.stored_size.w, raw.info.stored_size.h),
        (dest_width, dest_height),
        (offset_x, offset_y),
    ) else {
        return Ok(());
    };
    match raw.info.pixel_type {
        CziPixelType::Bgr24 => blit_raw_rows::<3>(destination, dest_width, raw, &overlap),
        CziPixelType::Bgra32 => blit_raw_rows::<4>(destination, dest_width, raw, &overlap),
        other => Err(WsiError::DisplayConversion(format!(
            "unsupported Zeiss direct blit pixel type {other:?}"
        ))),
    }
}

/// Copies the overlapping rows of a raw subblock of `N`-byte B, G, R pixels
/// into an RGB raster, dropping any alpha.
fn blit_raw_rows<const N: usize>(
    destination: &mut [u8],
    dest_width: u32,
    raw: &RawSubBlock,
    overlap: &Overlap,
) -> Result<(), WsiError> {
    let source_stride = raw.info.stored_size.w as usize * N;
    if raw.data.len() < source_stride * raw.info.stored_size.h as usize {
        return Err(WsiError::DisplayConversion(
            "Zeiss raw subblock shorter than expected".into(),
        ));
    }
    for row in 0..overlap.rows {
        let src = row_offset(overlap.source, row, source_stride, N)
            .ok_or_else(|| offset_overflow("raw source"))?;
        let dst = row_offset(overlap.destination, row, dest_width as usize * 3, 3)
            .ok_or_else(|| offset_overflow("raw destination"))?;
        let source = raw.data[src..src + overlap.columns * N].as_chunks::<N>().0;
        let destination = destination[dst..dst + overlap.columns * 3]
            .as_chunks_mut::<3>()
            .0;
        for (source, destination) in source.iter().zip(destination) {
            *destination = [source[2], source[1], source[0]];
        }
    }
    Ok(())
}

/// The first three samples of each `N`-sample pixel with the first and third
/// exchanged, which turns B, G, R into R, G, B and back, dropping any alpha.
pub(super) fn swapping_red_and_blue<T: Copy, const N: usize>(pixels: &[T]) -> Vec<T> {
    let pixels = pixels.as_chunks::<N>().0;
    let mut swapped = Vec::with_capacity(pixels.len() * 3);
    for pixel in pixels {
        swapped.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
    }
    swapped
}

pub(super) fn bitmap_to_sample_buffer(bitmap: Bitmap) -> Result<CpuTile, WsiError> {
    match bitmap.pixel_type {
        CziPixelType::Bgr24 => rgb_u8_tile(
            bitmap.width,
            bitmap.height,
            swapping_red_and_blue::<_, 3>(&bitmap.data),
        ),
        CziPixelType::Bgra32 => rgb_u8_tile(
            bitmap.width,
            bitmap.height,
            swapping_red_and_blue::<_, 4>(&bitmap.data),
        ),
        CziPixelType::Bgr48 => {
            let values = bitmap
                .to_u16_vec()
                .expect("Bgr48 samples always have an even byte width");
            CpuTile::new(
                bitmap.width,
                bitmap.height,
                3,
                ColorSpace::Rgb,
                CpuTileLayout::Interleaved,
                CpuTileData::u16(swapping_red_and_blue::<_, 3>(&values)),
            )
        }
        other => Err(WsiError::DisplayConversion(format!(
            "unsupported Zeiss pixel type {other:?}"
        ))),
    }
}
