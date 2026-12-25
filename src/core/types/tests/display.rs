use super::super::*;

#[test]
fn to_rgba_from_rgb_u8() {
    let buf = CpuTile {
        width: 2,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![255, 0, 0, 0, 255, 0]),
    };
    let img = buf.to_rgba().unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(1, 0).0, [0, 255, 0, 255]);
}

#[test]
fn to_rgba_from_rgb_u8_planar() {
    let buf = CpuTile {
        width: 2,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Planar,
        data: CpuTileData::u8(vec![255, 0, 0, 255, 0, 0]),
    };
    let img = buf.to_rgba().unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(1, 0).0, [0, 255, 0, 255]);
    assert_eq!(buf.to_rgb().unwrap().as_raw(), &[255, 0, 0, 0, 255, 0]);
}

#[test]
fn to_rgba_from_grayscale_u8() {
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![128]),
    };
    let img = buf.to_rgba().unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [128, 128, 128, 255]);
}

#[test]
fn to_rgba_from_palette() {
    let lut = vec![[255, 0, 0], [0, 255, 0]];
    let buf = CpuTile {
        width: 3,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Palette(Arc::new(lut)),
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![0, 1, 255]),
    };
    let img = buf.to_rgba().unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(1, 0).0, [0, 255, 0, 255]);
    assert_eq!(img.get_pixel(2, 0).0, [0, 0, 0, 255]);
    assert_eq!(
        buf.to_rgb().unwrap().as_raw(),
        &[255, 0, 0, 0, 255, 0, 0, 0, 0]
    );
}

#[test]
fn to_rgba_from_ycbcr_matches_openslide_lookup_tables() {
    // f64 math put green one unit off OpenSlide on each of these pixels.
    let ycbcr = [
        [100, 12, 186],
        [100, 14, 10],
        [100, 29, 140],
        [100, 61, 224],
    ];
    let expected = [
        [181, 99, 0, 255],
        [0, 224, 0, 255],
        [117, 126, 0, 255],
        [235, 54, 0, 255],
    ];
    let planar: Vec<u8> = (0..3)
        .flat_map(|channel| ycbcr.iter().map(move |pixel| pixel[channel]))
        .collect();
    for (layout, data) in [
        (CpuTileLayout::Interleaved, ycbcr.concat()),
        (CpuTileLayout::Planar, planar),
    ] {
        let buf = CpuTile {
            width: 4,
            height: 1,
            channels: 3,
            color_space: ColorSpace::YCbCr,
            layout,
            data: CpuTileData::u8(data),
        };
        let img = buf.to_rgba().unwrap();
        let actual: Vec<[u8; 4]> = img.pixels().map(|pixel| pixel.0).collect();
        assert_eq!(actual, expected, "{layout:?}");
        let actual: Vec<[u8; 3]> = buf
            .to_rgb()
            .unwrap()
            .pixels()
            .map(|pixel| pixel.0)
            .collect();
        assert_eq!(actual, expected.map(|[r, g, b, _]| [r, g, b]), "{layout:?}");
    }
}

#[test]
fn to_rgba_from_ycbcr_uses_the_shared_table_for_every_chroma_pair() {
    for y in [0_u8, 100, 255] {
        let data: Vec<u8> = (0..=255_u8)
            .flat_map(|cb| (0..=255_u8).flat_map(move |cr| [y, cb, cr]))
            .collect();
        let expected: Vec<u8> = data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[y, cb, cr]| {
                let [r, g, b] = crate::core::types::ycbcr::ycbcr_to_rgb_u8(y, cb, cr);
                [r, g, b, 255]
            })
            .collect();
        let buf = CpuTile {
            width: 256,
            height: 256,
            channels: 3,
            color_space: ColorSpace::YCbCr,
            layout: CpuTileLayout::Interleaved,
            data: CpuTileData::u8(data),
        };
        assert_eq!(buf.to_rgba().unwrap().into_raw(), expected, "Y={y}");
    }
}

#[test]
fn to_rgba_rejects_non_u8() {
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u16(vec![1000]),
    };
    assert!(buf.to_rgba().is_err());
}

#[test]
fn conversions_reject_storage_that_does_not_match_overflowing_dimensions() {
    for data in [CpuTileData::u8(vec![0; 3]), CpuTileData::u16(vec![0; 3])] {
        let buf = CpuTile {
            width: u32::MAX,
            height: u32::MAX,
            channels: 3,
            color_space: ColorSpace::Rgb,
            layout: CpuTileLayout::Interleaved,
            data,
        };
        let window = DisplayWindow::new(0.0, 1000.0).unwrap();
        for result in [
            buf.to_rgba_windowed(&window).map(drop),
            buf.to_rgb_windowed(&window).map(drop),
            buf.clone().into_rgba().map(drop),
        ] {
            assert!(matches!(result, Err(WsiError::DisplayConversion(_))));
        }
    }
}

#[test]
fn u8_conversions_reject_unsupported_color_before_allocating_output() {
    for color_space in [ColorSpace::Unknown, ColorSpace::Rgb] {
        let buf =
            CpuTile::from_u8_interleaved(u32::MAX, u32::MAX, 0, color_space, Vec::new()).unwrap();
        assert!(matches!(buf.to_rgba(), Err(WsiError::DisplayConversion(_))));
        assert!(matches!(buf.to_rgb(), Err(WsiError::DisplayConversion(_))));
    }
}

#[test]
fn to_rgba_windowed_u16() {
    let buf = CpuTile {
        width: 2,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u16(vec![0, 1000]),
    };
    let window = DisplayWindow::new(0.0, 1000.0).unwrap();
    let img = buf.to_rgba_windowed(&window).unwrap();
    assert_eq!(img.get_pixel(0, 0).0[0], 0);
    assert_eq!(img.get_pixel(1, 0).0[0], 255);
}

#[test]
fn to_rgba_windowed_u16_planar_rgb() {
    let buf = CpuTile {
        width: 2,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Planar,
        data: CpuTileData::u16(vec![0, 1000, 0, 1000, 0, 0]),
    };
    let window = DisplayWindow::new(0.0, 1000.0).unwrap();
    let img = buf.to_rgba_windowed(&window).unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [0, 0, 0, 255]);
    assert_eq!(img.get_pixel(1, 0).0, [255, 255, 0, 255]);
    let img = buf.to_rgb_windowed(&window).unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(img.get_pixel(1, 0).0, [255, 255, 0]);
}

#[test]
fn display_window_new_accepts_positive_finite_range() {
    let window = DisplayWindow::new(0.0, 1000.0).unwrap();
    assert_eq!(window.min(), 0.0);
    assert_eq!(window.max(), 1000.0);
}

#[test]
fn display_window_new_rejects_invalid_bounds() {
    for (min, max) in [
        (50.0, 50.0),
        (100.0, 50.0),
        (f64::NAN, 100.0),
        (0.0, f64::INFINITY),
    ] {
        let err = DisplayWindow::new(min, max).unwrap_err();
        assert!(matches!(err, WsiError::DisplayConversion(_)));
    }
}

#[test]
fn into_rgb_reuses_interleaved_rgb_storage() {
    let raw = vec![100, 150, 200];
    let ptr = raw.as_ptr();
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(raw),
    };
    let img = buf.into_rgb().unwrap();
    assert_eq!(img.as_raw().as_ptr(), ptr);
    assert_eq!(img.get_pixel(0, 0).0, [100, 150, 200]);
}

#[test]
fn into_rgba_reuses_interleaved_rgba_storage() {
    let raw = vec![100, 150, 200, 255];
    let ptr = raw.as_ptr();
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 4,
        color_space: ColorSpace::Rgba,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(raw),
    };
    let img = buf.into_rgba().unwrap();
    assert_eq!(img.as_raw().as_ptr(), ptr);
    assert_eq!(img.get_pixel(0, 0).0, [100, 150, 200, 255]);
}

#[test]
fn owned_conversions_copy_shared_storage() {
    let shared = Arc::new(vec![100, 150, 200]);
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::U8(Arc::clone(&shared)),
    };
    let mut img = buf.into_rgb().unwrap();
    assert_eq!(img.as_raw(), &[100, 150, 200]);
    img.get_pixel_mut(0, 0).0 = [0; 3];
    assert_eq!(shared.as_slice(), &[100, 150, 200]);

    let shared = Arc::new(vec![100, 150, 200, 255]);
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 4,
        color_space: ColorSpace::Rgba,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::U8(Arc::clone(&shared)),
    };
    let mut img = buf.into_rgba().unwrap();
    assert_eq!(img.as_raw(), &[100, 150, 200, 255]);
    img.get_pixel_mut(0, 0).0 = [0; 4];
    assert_eq!(shared.as_slice(), &[100, 150, 200, 255]);
}

#[test]
fn to_rgba_reads_interleaved_and_planar_rgba_layouts_identically() {
    let interleaved = CpuTile {
        width: 2,
        height: 1,
        channels: 4,
        color_space: ColorSpace::Rgba,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![10, 20, 30, 0, 40, 50, 60, 80]),
    };
    let planar = CpuTile {
        width: 2,
        height: 1,
        channels: 4,
        color_space: ColorSpace::Rgba,
        layout: CpuTileLayout::Planar,
        data: CpuTileData::u8(vec![10, 40, 20, 50, 30, 60, 0, 80]),
    };

    for buf in [interleaved, planar] {
        assert_eq!(
            buf.to_rgba().unwrap().as_raw(),
            &[10, 20, 30, 0, 40, 50, 60, 80]
        );
        assert_eq!(buf.to_rgb().unwrap().as_raw(), &[10, 20, 30, 40, 50, 60]);
    }
}

#[test]
fn to_rgb_direct_path_rgb8() {
    let buf = CpuTile {
        width: 2,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![255, 0, 0, 0, 255, 0]),
    };
    let img = buf.to_rgb().unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0]);
    assert_eq!(img.get_pixel(1, 0).0, [0, 255, 0]);
}

#[test]
fn to_rgb_direct_path_grayscale() {
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![128]),
    };
    let img = buf.to_rgb().unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [128, 128, 128]);
}

#[test]
fn to_rgb_rejects_non_u8() {
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u16(vec![1000]),
    };
    assert!(buf.to_rgb().is_err());
}

#[test]
fn to_rgb_windowed_u16_direct() {
    let buf = CpuTile {
        width: 2,
        height: 1,
        channels: 1,
        color_space: ColorSpace::Grayscale,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u16(vec![0, 1000]),
    };
    let window = DisplayWindow::new(0.0, 1000.0).unwrap();
    let img = buf.to_rgb_windowed(&window).unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [0, 0, 0]);
    assert_eq!(img.get_pixel(1, 0).0, [255, 255, 255]);
}

#[test]
fn to_rgb_windowed_f32_3ch_direct() {
    let buf = CpuTile {
        width: 1,
        height: 1,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::f32(vec![0.0, 0.5, 1.0]),
    };
    let window = DisplayWindow::new(0.0, 1.0).unwrap();
    let img = buf.to_rgb_windowed(&window).unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [0, 128, 255]);
    let img = buf.to_rgba_windowed(&window).unwrap();
    assert_eq!(img.get_pixel(0, 0).0, [0, 128, 255, 255]);
}

#[test]
fn windowed_conversion_rounds_clamps_and_reads_gray_from_either_layout() {
    let window = DisplayWindow::new(100.0, 1100.0).unwrap();
    for layout in [CpuTileLayout::Interleaved, CpuTileLayout::Planar] {
        let gray_u16 = CpuTile {
            width: 4,
            height: 1,
            channels: 1,
            color_space: ColorSpace::Grayscale,
            layout,
            data: CpuTileData::u16(vec![0, 600, 602, 5000]),
        };
        assert_eq!(
            gray_u16.to_rgb_windowed(&window).unwrap().into_raw(),
            [0, 0, 0, 128, 128, 128, 128, 128, 128, 255, 255, 255]
        );
        let gray_f32 = CpuTile {
            width: 2,
            height: 1,
            channels: 1,
            color_space: ColorSpace::Grayscale,
            layout,
            data: CpuTileData::f32(vec![350.0, 1099.0]),
        };
        assert_eq!(
            gray_f32.to_rgba_windowed(&window).unwrap().into_raw(),
            [64, 64, 64, 255, 255, 255, 255, 255]
        );
    }
}

#[test]
fn windowed_conversion_names_unsupported_channel_layouts() {
    let window = DisplayWindow::new(0.0, 1.0).unwrap();
    let message = |channels: u16, layout: CpuTileLayout, data: CpuTileData| {
        let tile = CpuTile {
            width: 1,
            height: 1,
            channels,
            color_space: ColorSpace::Unknown,
            layout,
            data,
        };
        let rgb = tile.to_rgb_windowed(&window).unwrap_err().to_string();
        let rgba = tile.to_rgba_windowed(&window).unwrap_err().to_string();
        assert_eq!(rgb, rgba);
        rgb
    };

    assert_eq!(
        message(2, CpuTileLayout::Interleaved, CpuTileData::u16(vec![0; 2])),
        "display conversion error: unsupported channel count 2 for windowed conversion"
    );
    assert_eq!(
        message(
            2,
            CpuTileLayout::Interleaved,
            CpuTileData::f32(vec![0.0; 2])
        ),
        "display conversion error: unsupported channel count 2 for F32 windowed conversion"
    );
    // Float RGB converts from interleaved samples only.
    assert_eq!(
        message(3, CpuTileLayout::Planar, CpuTileData::f32(vec![0.0; 3])),
        "display conversion error: unsupported channel count 3 for F32 windowed conversion"
    );
}

#[test]
fn palette_clone_is_cheap() {
    let lut = Arc::new(vec![[255, 0, 0]; 256]);
    let cs = ColorSpace::Palette(lut.clone());
    let cs2 = cs.clone();
    drop(cs2);
    assert_eq!(Arc::strong_count(&lut), 2);
}
