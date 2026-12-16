use std::io::Write;
use tempfile::NamedTempFile;

use crate::formats::tiff_family::container::tags;
use crate::formats::tiff_family::test_support::{
    build_tiff_tree, encode_test_jpeg, SyntheticIfd, SyntheticTag,
};

/// Build a synthetic NDPI TIFF file with embedded JPEG data.
/// Each entry is (width, height, source_lens).
pub(super) fn build_ndpi_tiff(entries: &[(u32, u32, f32)]) -> NamedTempFile {
    // Step 1: Build minimal JPEG for each entry
    let mut jpeg_blocks: Vec<Vec<u8>> = Vec::new();
    for &(w, h, _) in entries {
        let actual_w = w.min(64);
        let actual_h = h.min(64);
        let rgb = image::RgbImage::new(actual_w, actual_h);
        jpeg_blocks.push(encode_test_jpeg(&rgb));
    }

    let mut buf = Vec::new();

    // TIFF header: little-endian, classic TIFF
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&42u16.to_le_bytes());
    let first_ifd_offset_pos = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());

    // Write JPEG data blocks
    let mut strip_offsets: Vec<u32> = Vec::new();
    let mut strip_byte_counts: Vec<u32> = Vec::new();
    for jpeg in &jpeg_blocks {
        strip_offsets.push(buf.len() as u32);
        strip_byte_counts.push(jpeg.len() as u32);
        buf.extend_from_slice(jpeg);
    }

    // Write IFDs
    let mut ifd_offsets: Vec<u32> = Vec::new();
    let mut next_ifd_patch_positions: Vec<usize> = Vec::new();

    for (i, &(w, h, lens)) in entries.iter().enumerate() {
        let ifd_offset = buf.len() as u32;
        ifd_offsets.push(ifd_offset);

        let mut tags: Vec<(u16, u16, u32, [u8; 4])> = vec![
            (256, 4, 1, w.to_le_bytes()),                    // IMAGE_WIDTH
            (257, 4, 1, h.to_le_bytes()),                    // IMAGE_LENGTH
            (273, 4, 1, strip_offsets[i].to_le_bytes()),     // STRIP_OFFSETS
            (279, 4, 1, strip_byte_counts[i].to_le_bytes()), // STRIP_BYTE_COUNTS
            (65421, 11, 1, lens.to_le_bytes()),              // SOURCELENS (float)
        ];

        // Add NDPI marker tag to first IFD
        if i == 0 {
            tags.push((65420, 4, 1, 1u32.to_le_bytes())); // NDPI marker
        }

        tags.sort_by_key(|t| t.0);

        let entry_count = tags.len() as u16;
        buf.extend_from_slice(&entry_count.to_le_bytes());

        for (tag_id, type_id, count, value) in &tags {
            buf.extend_from_slice(&tag_id.to_le_bytes());
            buf.extend_from_slice(&type_id.to_le_bytes());
            buf.extend_from_slice(&count.to_le_bytes());
            buf.extend_from_slice(value);
        }

        // NDPI uses 8-byte next-IFD pointers
        let next_pos = buf.len();
        buf.extend_from_slice(&0u64.to_le_bytes());
        next_ifd_patch_positions.push(next_pos);
    }

    // Patch first IFD offset
    buf[first_ifd_offset_pos..first_ifd_offset_pos + 4]
        .copy_from_slice(&ifd_offsets[0].to_le_bytes());

    // Chain IFDs
    for i in 0..ifd_offsets.len().saturating_sub(1) {
        let next = ifd_offsets[i + 1] as u64;
        let pos = next_ifd_patch_positions[i];
        buf[pos..pos + 8].copy_from_slice(&next.to_le_bytes());
    }

    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&buf).unwrap();
    file.flush().unwrap();
    file
}

/// Build a synthetic tiled TIFF with Aperio-style detection tags.
/// Returns a NamedTempFile with valid JPEG tile data.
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

/// Build a generic tiled TIFF (no vendor-specific tags).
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

/// TIFF of one `width` x `height` image stored as a single `tile_width` x
/// `tile_height` tile holding `tile`, in either byte order. `short_tags` are
/// the `(tag, value)` SHORT tags beyond geometry and the tile.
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

/// A little-endian SHORT in the 4-byte tag value slot.
fn short_slot(value: u16) -> [u8; 4] {
    let mut slot = [0u8; 4];
    slot[..2].copy_from_slice(&value.to_le_bytes());
    slot
}

/// Build an uncompressed RGB TIFF with separate sample planes and no native tiles.
pub(super) fn build_planar_stripped_rgb_tiff(
    width: u32,
    height: u32,
    rows_per_strip: u32,
) -> NamedTempFile {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&42u16.to_le_bytes());
    let first_ifd_pos = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());

    let mut strip_offsets = Vec::new();
    let mut strip_byte_counts = Vec::new();
    for channel in 0..3 {
        for strip_y in (0..height).step_by(rows_per_strip as usize) {
            strip_offsets.push(buf.len() as u32);
            let strip_height = rows_per_strip.min(height - strip_y);
            for y in strip_y..strip_y + strip_height {
                for x in 0..width {
                    let sample = match channel {
                        0 => x as u8,
                        1 => y as u8,
                        _ => x.wrapping_add(y) as u8,
                    };
                    buf.push(sample);
                }
            }
            strip_byte_counts.push(width * strip_height);
        }
    }

    let bits_per_sample_offset = buf.len() as u32;
    for bits in [8u16; 3] {
        buf.extend_from_slice(&bits.to_le_bytes());
    }
    let strip_offsets_offset = buf.len() as u32;
    for offset in &strip_offsets {
        buf.extend_from_slice(&offset.to_le_bytes());
    }
    let strip_byte_counts_offset = buf.len() as u32;
    for byte_count in &strip_byte_counts {
        buf.extend_from_slice(&byte_count.to_le_bytes());
    }

    let ifd_offset = buf.len() as u32;
    buf[first_ifd_pos..first_ifd_pos + 4].copy_from_slice(&ifd_offset.to_le_bytes());
    let mut tags: Vec<(u16, u16, u32, [u8; 4])> = vec![
        (256, 4, 1, width.to_le_bytes()),
        (257, 4, 1, height.to_le_bytes()),
        (258, 3, 3, bits_per_sample_offset.to_le_bytes()),
        (259, 3, 1, short_slot(1)),
        (262, 3, 1, short_slot(2)),
        (
            273,
            4,
            strip_offsets.len() as u32,
            strip_offsets_offset.to_le_bytes(),
        ),
        (274, 3, 1, short_slot(1)),
        (277, 3, 1, short_slot(3)),
        (278, 4, 1, rows_per_strip.to_le_bytes()),
        (
            279,
            4,
            strip_byte_counts.len() as u32,
            strip_byte_counts_offset.to_le_bytes(),
        ),
        (284, 3, 1, short_slot(2)),
    ];
    tags.sort_by_key(|tag| tag.0);
    buf.extend_from_slice(&(tags.len() as u16).to_le_bytes());
    for (tag, typ, count, value) in tags {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&typ.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&value);
    }
    buf.extend_from_slice(&0u32.to_le_bytes());

    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&buf).unwrap();
    file.flush().unwrap();
    file
}

// ── Additional TIFF regression fixtures ──────────────────────

/// Build a tiled TIFF with uncompressed RGB data (compression=1).
pub(super) fn build_uncompressed_tiled_tiff(
    width: u32,
    height: u32,
    big_endian: bool,
) -> NamedTempFile {
    // Write test pattern: pixel (x, y) = (x % 256, y % 256, 128)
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

/// Build a tiled TIFF with uncompressed u16 grayscale data to test endianness.
pub(super) fn build_u16_grayscale_tiff(width: u32, height: u32, big_endian: bool) -> NamedTempFile {
    // Write u16 test pattern: value = x + y * width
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

/// Build a MinIsWhite grayscale TIFF.
pub(super) fn build_min_is_white_tiff(width: u32, height: u32) -> NamedTempFile {
    // White background (0 = white in MinIsWhite), pattern: value = x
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

// ── Strip-only TIFF fixtures ─────────────────────────────────

/// Sample `channel` of pixel `(x, y)` in the strip-only fixtures; a misplaced
/// row, column or channel changes it.
pub(super) fn strip_pattern_sample(x: u32, y: u32, channel: u32) -> u8 {
    (x * 7 + y * 13 + channel * 101) as u8
}

/// Interleaved pattern samples of the `width` x `height` window at `(x, y)`.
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

/// Strip-only 8-bit TIFF of the strip pattern. `encode(index, raw)` stores
/// strip `index` from its raw interleaved rows; `tags` adds Compression,
/// PhotometricInterpretation and anything else beyond geometry and strips.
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

/// Baseline JPEG of a `width` x `height` image filled with `rgb`.
pub(super) fn solid_rgb_jpeg(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
    encode_test_jpeg(&image::RgbImage::from_pixel(width, height, image::Rgb(rgb)))
}
