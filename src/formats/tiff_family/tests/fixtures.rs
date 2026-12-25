use std::io::Write;
use tempfile::NamedTempFile;

use crate::formats::tiff_family::container::tags;
use crate::formats::tiff_family::test_support::{
    build_tiff_tree, encode_test_jpeg, SyntheticIfd, SyntheticTag,
};

pub(super) fn build_aperio_tiff(width: u32, height: u32) -> NamedTempFile {
    let tw = 256u32.min(width);
    let th = 256u32.min(height);
    let jpeg = encode_test_jpeg(&image::RgbImage::new(tw, th));
    build_tiff_tree(&[SyntheticIfd {
        tags: vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, width),
            SyntheticTag::long(tags::IMAGE_LENGTH, height),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::ascii(
                tags::IMAGE_DESCRIPTION,
                "Aperio Image Library|AppMag = 40|MPP = 0.25",
            ),
            SyntheticTag::long(tags::TILE_WIDTH, tw),
            SyntheticTag::long(tags::TILE_LENGTH, th),
            SyntheticTag::long(tags::TILE_BYTE_COUNTS, jpeg.len() as u32),
            SyntheticTag::blob_offsets(tags::TILE_OFFSETS, vec![jpeg]),
        ],
        sub_ifds: Vec::new(),
    }])
}

pub(super) fn build_generic_tiled_tiff(width: u32, height: u32) -> NamedTempFile {
    let tw = 256u32.min(width);
    let th = 256u32.min(height);
    let jpeg = encode_test_jpeg(&image::RgbImage::new(tw, th));
    build_single_tile_tiff(
        (width, height),
        (tw, th),
        &jpeg,
        &[(tags::COMPRESSION, 7)],
        false,
    )
}

/// `short_tags` are `(tag, value)` SHORT tags beyond geometry and the tile.
fn build_single_tile_tiff(
    (width, height): (u32, u32),
    (tile_width, tile_height): (u32, u32),
    tile: &[u8],
    short_tags: &[(u16, u16)],
    big_endian: bool,
) -> NamedTempFile {
    let u16_bytes = |value: u16| {
        if big_endian {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    };
    let u32_bytes = |value: u32| {
        if big_endian {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    };

    // The tile follows the 8-byte header, and the IFD follows the tile.
    let tile_offset = 8u32;
    let tile_byte_count = tile.len() as u32;
    let mut buf = Vec::new();
    buf.extend_from_slice(if big_endian { b"MM" } else { b"II" });
    buf.extend_from_slice(&u16_bytes(42));
    buf.extend_from_slice(&u32_bytes(tile_offset + tile_byte_count));
    buf.extend_from_slice(tile);

    let mut ifd_tags: Vec<(u16, u16, u32, [u8; 4])> = vec![
        (tags::IMAGE_WIDTH, 4, 1, u32_bytes(width)),
        (tags::IMAGE_LENGTH, 4, 1, u32_bytes(height)),
        (tags::TILE_WIDTH, 4, 1, u32_bytes(tile_width)),
        (tags::TILE_LENGTH, 4, 1, u32_bytes(tile_height)),
        (tags::TILE_OFFSETS, 4, 1, u32_bytes(tile_offset)),
        (tags::TILE_BYTE_COUNTS, 4, 1, u32_bytes(tile_byte_count)),
    ];
    ifd_tags.extend(short_tags.iter().map(|&(tag, value)| {
        let mut slot = [0u8; 4];
        slot[..2].copy_from_slice(&u16_bytes(value));
        (tag, 3, 1, slot)
    }));
    ifd_tags.sort_by_key(|tag| tag.0);

    buf.extend_from_slice(&u16_bytes(ifd_tags.len() as u16));
    for (tag, tiff_type, count, value) in ifd_tags {
        buf.extend_from_slice(&u16_bytes(tag));
        buf.extend_from_slice(&u16_bytes(tiff_type));
        buf.extend_from_slice(&u32_bytes(count));
        buf.extend_from_slice(&value);
    }
    buf.extend_from_slice(&u32_bytes(0)); // next IFD = 0

    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&buf).unwrap();
    file.flush().unwrap();
    file
}

pub(super) fn build_planar_stripped_rgb_tiff(
    width: u32,
    height: u32,
    rows_per_strip: u32,
) -> NamedTempFile {
    let mut strips = Vec::new();
    let mut strip_byte_counts = Vec::new();
    for channel in 0..3 {
        for strip_y in (0..height).step_by(rows_per_strip as usize) {
            let strip_height = rows_per_strip.min(height - strip_y);
            let mut strip = Vec::new();
            for y in strip_y..strip_y + strip_height {
                for x in 0..width {
                    let sample = match channel {
                        0 => x as u8,
                        1 => y as u8,
                        _ => x.wrapping_add(y) as u8,
                    };
                    strip.push(sample);
                }
            }
            strips.push(strip);
            strip_byte_counts.push(width * strip_height);
        }
    }

    build_tiff_tree(&[SyntheticIfd {
        tags: vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, width),
            SyntheticTag::long(tags::IMAGE_LENGTH, height),
            SyntheticTag::short_array(tags::BITS_PER_SAMPLE, &[8; 3]),
            SyntheticTag::short(tags::COMPRESSION, 1),
            SyntheticTag::short(tags::PHOTOMETRIC, 2),
            SyntheticTag::blob_offsets(tags::STRIP_OFFSETS, strips),
            SyntheticTag::short(tags::ORIENTATION, 1),
            SyntheticTag::short(tags::SAMPLES_PER_PIXEL, 3),
            SyntheticTag::long(tags::ROWS_PER_STRIP, rows_per_strip),
            SyntheticTag::long_array(tags::STRIP_BYTE_COUNTS, &strip_byte_counts),
            SyntheticTag::short(tags::PLANAR_CONFIGURATION, 2),
        ],
        sub_ifds: Vec::new(),
    }])
}

pub(super) fn build_uncompressed_tiled_tiff(
    width: u32,
    height: u32,
    big_endian: bool,
) -> NamedTempFile {
    let mut raw = vec![0u8; width as usize * height as usize * 3];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let idx = (y * width as usize + x) * 3;
            raw[idx] = (x % 256) as u8;
            raw[idx + 1] = (y % 256) as u8;
            raw[idx + 2] = 128;
        }
    }
    build_single_tile_tiff(
        (width, height),
        (width, height),
        &raw,
        &[
            (tags::BITS_PER_SAMPLE, 8),
            (tags::COMPRESSION, 1),
            (tags::PHOTOMETRIC, 2), // RGB
            (tags::SAMPLES_PER_PIXEL, 3),
        ],
        big_endian,
    )
}

pub(super) fn build_u16_grayscale_tiff(width: u32, height: u32, big_endian: bool) -> NamedTempFile {
    let mut raw = Vec::with_capacity((width * height) as usize * 2);
    for y in 0..height {
        for x in 0..width {
            let val = (x + y * width) as u16;
            if big_endian {
                raw.extend_from_slice(&val.to_be_bytes());
            } else {
                raw.extend_from_slice(&val.to_le_bytes());
            }
        }
    }
    build_single_tile_tiff(
        (width, height),
        (width, height),
        &raw,
        &[
            (tags::BITS_PER_SAMPLE, 16),
            (tags::COMPRESSION, 1),
            (tags::PHOTOMETRIC, 1), // MinIsBlack
            (tags::SAMPLES_PER_PIXEL, 1),
        ],
        big_endian,
    )
}

pub(super) fn build_min_is_white_tiff(width: u32, height: u32) -> NamedTempFile {
    let mut raw = vec![0u8; (width * height) as usize];
    for y in 0..height as usize {
        for x in 0..width as usize {
            raw[y * width as usize + x] = (x % 256) as u8;
        }
    }
    build_single_tile_tiff(
        (width, height),
        (width, height),
        &raw,
        &[
            (tags::BITS_PER_SAMPLE, 8),
            (tags::COMPRESSION, 1),
            (tags::PHOTOMETRIC, 0), // MinIsWhite
            (tags::SAMPLES_PER_PIXEL, 1),
        ],
        false,
    )
}

/// A misplaced row, column or channel changes the sample.
pub(super) fn strip_pattern_sample(x: u32, y: u32, channel: u32) -> u8 {
    (x * 7 + y * 13 + channel * 101) as u8
}

pub(super) fn strip_pattern_window(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    channels: u32,
) -> Vec<u8> {
    (y..y + height)
        .flat_map(|row| {
            (x..x + width).flat_map(move |col| {
                (0..channels).map(move |channel| strip_pattern_sample(col, row, channel))
            })
        })
        .collect()
}

/// `encode(index, raw)` stores strip `index` from its raw interleaved rows.
/// `tags` adds everything beyond geometry and strips, such as Compression.
pub(super) fn build_strip_only_tiff(
    width: u32,
    height: u32,
    samples_per_pixel: u16,
    rows_per_strip: u32,
    tags: Vec<SyntheticTag>,
    encode: impl Fn(usize, &[u8]) -> Vec<u8>,
) -> NamedTempFile {
    let strips: Vec<Vec<u8>> = (0..height)
        .step_by(rows_per_strip as usize)
        .enumerate()
        .map(|(index, y)| {
            let rows = rows_per_strip.min(height - y);
            let raw = strip_pattern_window(0, y, width, rows, u32::from(samples_per_pixel));
            encode(index, &raw)
        })
        .collect();
    let byte_counts: Vec<u32> = strips.iter().map(|strip| strip.len() as u32).collect();
    let mut ifd_tags = vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, width),
        SyntheticTag::long(tags::IMAGE_LENGTH, height),
        SyntheticTag::long_array(
            tags::BITS_PER_SAMPLE,
            &vec![8; usize::from(samples_per_pixel)],
        ),
        SyntheticTag::short(tags::SAMPLES_PER_PIXEL, samples_per_pixel),
        SyntheticTag::long(tags::ROWS_PER_STRIP, rows_per_strip),
        SyntheticTag::blob_offsets(tags::STRIP_OFFSETS, strips),
        SyntheticTag::long_array(tags::STRIP_BYTE_COUNTS, &byte_counts),
    ];
    ifd_tags.extend(tags);
    build_tiff_tree(&[SyntheticIfd {
        tags: ifd_tags,
        sub_ifds: Vec::new(),
    }])
}

/// TIFF horizontal differencing (Predictor 2) of 8-bit interleaved rows.
pub(super) fn horizontal_difference(raw: &[u8], width: u32, samples_per_pixel: u16) -> Vec<u8> {
    let samples = usize::from(samples_per_pixel);
    raw.chunks(width as usize * samples)
        .flat_map(|row| {
            (0..row.len()).map(move |index| match index.checked_sub(samples) {
                Some(prior) => row[index].wrapping_sub(row[prior]),
                None => row[index],
            })
        })
        .collect()
}

pub(super) fn tiff_lzw(raw: &[u8]) -> Vec<u8> {
    weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
        .encode(raw)
        .unwrap()
}

pub(super) fn tiff_deflate(raw: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(raw).unwrap();
    encoder.finish().unwrap()
}

pub(super) fn solid_rgb_jpeg(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    encode_test_jpeg(&image::RgbImage::from_pixel(width, height, image::Rgb(rgb)))
}
