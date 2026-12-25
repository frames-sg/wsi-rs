use super::super::*;
use std::io::Write;
use tempfile::NamedTempFile;

use crate::formats::tiff_family::test_support::{build_ndpi, build_ndpi_with_strips, InlineTag};

pub(super) fn synthetic_dri_420_jpeg_header() -> Vec<u8> {
    vec![
        0xFF, 0xD8, // SOI
        0xFF, 0xDD, 0x00, 0x04, 0x00, 0x0A, // DRI = 10 MCUs
        0xFF, 0xC0, 0x00, 0x11, // SOF0
        0x08, // precision
        0x00, 0x80, // height = 128
        0x01, 0x00, // width = 256
        0x03, // components
        0x01, 0x22, 0x00, // Y: H=2, V=2
        0x02, 0x11, 0x01, // Cb: H=1, V=1
        0x03, 0x11, 0x01, // Cr: H=1, V=1
        0xFF, 0xDA, 0x00, 0x0C, // SOS
        0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
    ]
}

pub(super) fn long_tag(tag: u16, value: u32) -> InlineTag {
    (tag, 4, 1, value.to_le_bytes())
}

pub(super) fn float_tag(tag: u16, value: f32) -> InlineTag {
    (tag, 11, 1, value.to_le_bytes())
}

/// NDPI with one 256x128 IFD per focal plane, followed by `other_ifds`. The planes
/// share one [`synthetic_dri_420_jpeg_header`] strip.
pub(super) fn build_ndpi_with_dri_planes(
    focal_planes: &[f32],
    other_ifds: &[Vec<InlineTag>],
) -> NamedTempFile {
    let jpeg = synthetic_dri_420_jpeg_header();
    let build = |strip_offset: u32| {
        let mut ifds: Vec<_> = focal_planes
            .iter()
            .map(|&focal_plane| {
                vec![
                    long_tag(tags::IMAGE_WIDTH, 256),
                    long_tag(tags::IMAGE_LENGTH, 128),
                    long_tag(tags::STRIP_OFFSETS, strip_offset),
                    long_tag(tags::STRIP_BYTE_COUNTS, jpeg.len() as u32),
                    float_tag(tags::NDPI_SOURCELENS, 40.0),
                    float_tag(tags::NDPI_FOCAL_PLANE, focal_plane),
                ]
            })
            .collect();
        ifds.extend_from_slice(other_ifds);
        build_ndpi(&[], ifds)
    };
    // Tag values are inline, so the file length does not depend on the offset.
    let strip_offset = build(0).as_file().metadata().unwrap().len() as u32;
    let mut file = build(strip_offset);
    file.write_all(&jpeg).unwrap();
    file.flush().unwrap();
    file
}

pub(super) fn build_ndpi_with_jpeg_strips(entries: &[(u32, u32, f32, i32)]) -> NamedTempFile {
    let entries_with_compression: Vec<_> = entries
        .iter()
        .map(|&(w, h, lens, focal)| (w, h, lens, focal, Some(7)))
        .collect();
    build_ndpi_with_strips(&entries_with_compression, None)
}
