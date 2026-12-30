use std::sync::Arc;

use objc2_metal::MTLDevice;

use super::*;

#[test]
fn non_neutral_ycbcr_matches_cpu_rounding_and_clipping() {
    let Some(device) = test_device() else {
        eprintln!("skipping Metal color parity test: no Metal device");
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let pixels = vec![128, 128, 130, 0, 0, 255, 255, 255, 0, 17, 129, 127];
    let expected = crate::decode::jp2k_raster::interleaved_image_to_sample_buffer(
        crate::decode::jp2k_raster::DecodedInterleavedImage {
            width: 4,
            height: 1,
            colorspace: crate::decode::jp2k::Jp2kColorSpace::YCbCr,
            pixels: pixels.clone(),
        },
    )
    .unwrap();
    let input =
        MetalDeviceTile::from_resident(resident_test_image(&device, &pixels, (4, 1), 12)).unwrap();
    let converted = sessions.ycbcr8_tiles_to_rgb8(&[input]).unwrap();
    assert_eq!(
        converted[0].download_cpu().unwrap().as_u8(),
        expected.as_u8()
    );
    assert_eq!(&expected.as_u8().unwrap()[..3], &[131, 127, 128]);
}

#[test]
#[ignore = "exhaustive 256^3 color parity on both Metal addressing kernels"]
fn all_ycbcr8_values_match_cpu_on_both_addressing_kernels() {
    let device = test_device().expect("exhaustive parity requires Metal");
    let sessions = MetalBackendSessions::new(device.clone());
    let pixels: Vec<u8> = (0..=u8::MAX)
        .flat_map(|y| {
            (0..=u8::MAX).flat_map(move |cb| (0..=u8::MAX).flat_map(move |cr| [y, cb, cr]))
        })
        .collect();
    let input = MetalDeviceTile::from_resident(resident_test_image(
        &device,
        &pixels,
        (4096, 4096),
        4096 * 3,
    ))
    .unwrap();
    let expected = crate::decode::jp2k_raster::interleaved_image_to_sample_buffer(
        crate::decode::jp2k_raster::DecodedInterleavedImage {
            width: 4096,
            height: 4096,
            colorspace: crate::decode::jp2k::Jp2kColorSpace::YCbCr,
            pixels,
        },
    )
    .unwrap();
    let converter = sessions.ycbcr_to_rgb8_converter().unwrap();
    for wide in [false, true] {
        let tiles = if wide {
            converter.convert_tiles_u64(std::slice::from_ref(&input))
        } else {
            converter.convert_tiles(std::slice::from_ref(&input))
        }
        .unwrap();
        assert_eq!(
            tiles[0].download_cpu().unwrap().as_u8(),
            expected.as_u8(),
            "u64={wide}"
        );
    }
}

#[test]
fn ycbcr_to_rgb8_converter_is_cached_per_backend_sessions() {
    let Some(device) = test_device() else {
        eprintln!("skipping Metal converter cache test: no Metal device");
        return;
    };
    let sessions = MetalBackendSessions::new(device);

    let first = sessions
        .ycbcr_to_rgb8_converter()
        .expect("first YCbCr converter");
    let second = sessions
        .ycbcr_to_rgb8_converter()
        .expect("second YCbCr converter");

    assert!(Arc::ptr_eq(&first, &second));
}

#[test]
fn backend_sessions_keep_converter_debug_opaque() {
    let Some(device) = test_device() else {
        eprintln!("skipping Metal session converter test: no Metal device");
        return;
    };
    let sessions = MetalBackendSessions::new(device);

    let converter = sessions.ycbcr_to_rgb8_converter().expect("YCbCr converter");
    assert_eq!(format!("{converter:?}"), "YcbcrToRgb8Converter { .. }");
}

#[test]
fn ycbcr_to_rgb8_tiles_converts_batch_in_order() {
    let Some(device) = test_device() else {
        eprintln!("skipping Metal batch conversion test: no Metal device");
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let tiles = [
        ycbcr_test_tile(&device, &[10, 128, 128, 200, 128, 128]),
        ycbcr_test_tile(&device, &[30, 128, 128, 40, 128, 128]),
    ];

    let converted = sessions
        .ycbcr8_tiles_to_rgb8(&tiles)
        .expect("batch YCbCr conversion");

    assert_eq!(converted.len(), 2);
    for (tile, expected) in converted
        .iter()
        .zip([[10, 10, 10, 200, 200, 200], [30, 30, 30, 40, 40, 40]])
    {
        assert_eq!((tile.width, tile.height), (2, 1));
        assert_eq!(tile.pitch_bytes, 6);
        assert_eq!(tile.format, PixelFormat::Rgb8);
        let MetalDeviceStorage::Resident { image } = &tile.storage;
        assert_eq!(image.byte_offset(), 0);
        assert_eq!(image.byte_len(), 6);
        assert_eq!(resident_bytes(image), expected);
    }
}

#[test]
fn cropped_rgb8_tiles_bind_as_whole_words_and_download_tightly() {
    let Some(device) = test_device() else {
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let converter = sessions.ycbcr_to_rgb8_converter().unwrap();
    let pixels: Vec<_> = (0..256 * 256)
        .flat_map(|i| [(i + i / 256) as u8, 128, 128])
        .collect();
    let source =
        MetalDeviceTile::from_resident(resident_test_image(&device, &pixels, (256, 256), 768))
            .unwrap();
    for (height, capacity) in [(62, 31_064), (61, 30_564), (63, 31_564), (64, 32_064)] {
        let crop = source.clone().crop_top_left(167, height).unwrap();
        let tile = crop.ycbcr8_to_rgb8(&converter).unwrap();
        let image = tile.resident_image_for_device(&device).unwrap();
        let mut expected: Vec<_> = (0..height)
            .flat_map(|y| (0..167).flat_map(move |x| [(x + y) as u8; 3]))
            .collect();
        assert_eq!(image.dimensions(), (167, height));
        assert_eq!(image.pitch_bytes(), 501);
        assert_eq!(image.byte_offset(), 0);
        assert_eq!(image.byte_len(), expected.len());
        assert_eq!(
            tile.download_cpu().unwrap().as_u8(),
            Some(expected.as_slice())
        );
        let buffer = interop::test_fixtures::rgb8_buffer_bytes(image);
        assert_eq!(buffer.len(), capacity);
        expected.resize(capacity, 0);
        assert_eq!(buffer, expected);
    }
}

#[test]
fn native_rgb8_single_and_group_preserve_offsets_in_word_aligned_storage() {
    use crate::core::execution_telemetry::{test_count, Event};
    use crate::decode::jp2k::{decode_batch_jp2k_metal, Jp2kDecodeJob};
    let Some(device) = test_device() else {
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let pixels = [0, 1, 2].map(|seed| {
        (0..17 * 15 * 3)
            .map(|i| (i * 7 + seed) as u8)
            .collect::<Vec<_>>()
    });
    let options = j2k_native::EncodeOptions {
        reversible: true,
        num_decomposition_levels: 1,
        ..Default::default()
    };
    let jobs = pixels.each_ref().map(|image| Jp2kDecodeJob {
        data: j2k_native::encode(image, 17, 15, 3, 8, false, &options)
            .unwrap()
            .into(),
        expected_width: 17,
        expected_height: 15,
        rgb_color_space: true,
        backend: j2k_core::BackendRequest::Metal,
    });
    let queues = test_count(Event::ReadbackQueueCreations);
    for count in [1, 3] {
        let tiles = decode_batch_jp2k_metal(&jobs[..count], &sessions);
        assert_eq!(test_count(Event::ReadbackQueueCreations), queues);
        assert_eq!(tiles.len(), count);
        for (index, tile) in tiles.into_iter().enumerate() {
            let pixels = &pixels[index];
            let tile = tile.unwrap();
            let image = tile.resident_image_for_device(&device).unwrap();
            assert_eq!(image.byte_offset(), index * pixels.len());
            assert_eq!(image.byte_len(), pixels.len());
            assert_eq!(
                tile.download_cpu().unwrap().as_u8(),
                Some(pixels.as_slice())
            );
            let buffer = interop::test_fixtures::rgb8_buffer_bytes(image);
            assert_eq!(buffer.len(), (count * pixels.len()).next_multiple_of(4));
            assert!(buffer[count * pixels.len()..].iter().all(|&b| b == 0));
        }
    }
}

#[test]
fn ycbcr_single_tile_and_empty_batch_use_the_shared_converter() {
    let Some(device) = test_device() else {
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let converter = sessions.ycbcr_to_rgb8_converter().expect("YCbCr converter");
    let tile = ycbcr_test_tile(&device, &[16, 128, 128, 32, 128, 128]);

    let converted = tile
        .ycbcr8_to_rgb8(&converter)
        .expect("single YCbCr tile conversion");

    let MetalDeviceStorage::Resident { image } = &converted.storage;
    assert_eq!(resident_bytes(image), [16, 16, 16, 32, 32, 32]);
    assert!(sessions
        .ycbcr8_tiles_to_rgb8(&[])
        .expect("empty YCbCr batch")
        .is_empty());
}

#[test]
fn ycbcr_u64_pipeline_compiles_once_and_is_cached() {
    let Some(device) = test_device() else {
        return;
    };
    let sessions = MetalBackendSessions::new(device);
    let converter = sessions.ycbcr_to_rgb8_converter().expect("YCbCr converter");

    let first = converter.pipeline_u64().expect("u64 YCbCr pipeline");
    let second = converter.pipeline_u64().expect("cached u64 YCbCr pipeline");

    assert!(std::ptr::eq(first, second));
}

#[test]
fn ycbcr_conversion_rejects_non_rgb8_resident_input() {
    let Some(device) = test_device() else {
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let mut tile = ycbcr_test_tile(&device, &[16, 128, 128, 32, 128, 128]);
    tile.format = PixelFormat::Rgba8;

    let error = sessions
        .ycbcr8_tiles_to_rgb8(&[tile])
        .expect_err("YCbCr conversion requires RGB8-compatible planes");

    assert!(matches!(error, WsiError::Unsupported { .. }));
    assert!(error.to_string().contains("Rgb8"));
}

#[test]
fn resident_device_validation_rejects_a_different_metal_device_when_available() {
    let devices = objc2_metal::MTLCopyAllDevices()
        .into_iter()
        .collect::<Vec<_>>();
    let Some(source_device) = devices.first() else {
        return;
    };
    let Some(other_device) = devices
        .iter()
        .find(|device| device.registryID() != source_device.registryID())
    else {
        return;
    };
    let tile = ycbcr_test_tile(source_device, &[16, 128, 128, 32, 128, 128]);

    let error = tile
        .resident_image_for_device(other_device)
        .expect_err("a resident image cannot cross Metal devices");
    assert!(matches!(error, WsiError::Codec { .. }));
}

#[test]
fn ycbcr_conversion_rejects_resident_metadata_mismatch() {
    let Some(device) = test_device() else {
        return;
    };
    let sessions = MetalBackendSessions::new(device.clone());
    let mut tile = ycbcr_test_tile(&device, &[16, 128, 128, 32, 128, 128]);
    tile.pitch_bytes += 1;

    let error = sessions
        .ycbcr8_tiles_to_rgb8(&[tile])
        .expect_err("public tile metadata must match the resident image");

    assert!(matches!(error, WsiError::Unsupported { .. }));
    assert!(error.to_string().contains("metadata"));
}
