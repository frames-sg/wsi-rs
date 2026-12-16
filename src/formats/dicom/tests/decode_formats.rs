use super::fixtures::*;
use super::*;
use ::image::{DynamicImage, ImageFormat};
use std::io::Cursor;

/// Distinct RGB16 samples of a 2x2 frame.
const RGB16_2X2: [u16; 12] = [
    0x0102, 0x0304, 0x0506, 0x1112, 0x1314, 0x1516, 0x2122, 0x2324, 0x2526, 0x3132, 0x3334, 0x3536,
];

fn read_first_tile(path: &Path) -> CpuTile {
    let slide = Slide::open(path).expect("open DICOM slide");
    slide
        .read_tile(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .expect("read first tile")
}

fn read_first_raw_compressed_tile(path: &Path) -> RawCompressedTile {
    Slide::open(path)
        .expect("open DICOM slide")
        .read_raw_compressed_tile(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .expect("read first raw compressed tile")
}

fn assert_ybr_full_raw_compressed_frame_is_ycbcr(file_name: &str, transfer_syntax: &'static str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file_name);
    let codestream = vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9];
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax,
            samples_per_pixel: 3,
            photometric_interpretation: "YBR_FULL",
            planar_configuration: Some(0),
            pixel_spacing: Some("0.00025\\0.00025"),
            shared_pixel_spacing: None,
            pixel_data: TestPixelData::Encapsulated(codestream.clone()),
            ..TestDicomOptions::native(Vec::new())
        },
    );

    let raw = read_first_raw_compressed_tile(&path);
    assert_eq!(raw.compression(), Compression::Jp2kYcbcr);
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
    assert_eq!(raw.data(), codestream);
}

fn rgb_bytes(tile: &CpuTile) -> Vec<u8> {
    assert_eq!(tile.width, 2);
    assert_eq!(tile.height, 2);
    assert_eq!(tile.channels, 3);
    assert_eq!(tile.color_space, ColorSpace::Rgb);
    assert_eq!(tile.layout, CpuTileLayout::Interleaved);
    tile.data.as_u8().expect("u8 RGB tile").to_vec()
}

#[test]
fn native_frame_reads_are_concurrent_and_reject_source_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retained-native.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));
    let slide = DicomSlide::parse(&path).expect("parse native DICOM slide");
    let image = &slide.levels[0].parts[0];
    let expected = image
        .read_tile(0, 0, 0, BackendRequest::Cpu)
        .expect("read native frame");

    std::thread::scope(|scope| {
        let readers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    image
                        .read_tile(0, 0, 0, BackendRequest::Cpu)
                        .expect("read native frame concurrently")
                })
            })
            .collect();
        for reader in readers {
            assert_eq!(reader.join().unwrap().data.as_u8(), expected.data.as_u8());
        }
    });

    std::fs::rename(&path, path.with_extension("original")).expect("rename parsed source");
    write_test_dicom(
        &path,
        TestDicomOptions::native(vec![0; test_rgb_pixel_data().len()]),
    );
    let error = image
        .read_tile(0, 0, 0, BackendRequest::Cpu)
        .expect_err("replacement source must be rejected");
    assert!(error
        .to_string()
        .contains("DICOM source changed after metadata was parsed"));
}

fn load_rgb_fixture(bytes: &[u8]) -> ::image::RgbImage {
    match ::image::load(Cursor::new(bytes), ImageFormat::Pnm).expect("load JP2K reference PPM") {
        DynamicImage::ImageRgb8(image) => image,
        other => other.to_rgb8(),
    }
}

#[test]
fn opens_implicit_vr_little_endian_native_rgb() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("implicit.dcm");
    let mut options = TestDicomOptions::native(vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    options.transfer_syntax = uids::IMPLICIT_VR_LITTLE_ENDIAN;
    write_test_dicom(&path, options);

    assert_eq!(
        rgb_bytes(&read_first_tile(&path)),
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]
    );
}

#[test]
fn opens_explicit_vr_big_endian_native_rgb_8bit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big-endian.dcm");
    let mut options = TestDicomOptions::native(vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]);
    options.transfer_syntax = EXPLICIT_VR_BIG_ENDIAN_TRANSFER_SYNTAX;
    write_test_dicom(&path, options);

    assert_eq!(
        rgb_bytes(&read_first_tile(&path)),
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]
    );
}

#[test]
fn opens_explicit_vr_big_endian_native_rgb_16bit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big-endian16.dcm");
    let pixels = RGB16_2X2
        .iter()
        .flat_map(|sample| sample.to_be_bytes())
        .collect();
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: EXPLICIT_VR_BIG_ENDIAN_TRANSFER_SYNTAX,
            ..TestDicomOptions::uint16(TestPixelData::Native(pixels))
        },
    );

    assert_eq!(
        read_first_tile(&path).data.as_u16(),
        Some(RGB16_2X2.as_slice())
    );
}

#[test]
fn native_twelve_bit_words_clear_unused_high_bits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native12.dcm");
    let stored = [
        0xf102_u16, 0xe304, 0xd506, 0xc112, 0xb314, 0xa516, 0x9122, 0x8324, 0x7526, 0x6132, 0x5334,
        0x4536,
    ];
    let expected = stored.map(|sample| sample & 0x0fff);
    let pixels = le_words(&stored);
    write_test_dicom(
        &path,
        TestDicomOptions {
            bits_stored: 12,
            high_bit: 11,
            ..TestDicomOptions::uint16(TestPixelData::Native(pixels))
        },
    );

    assert_eq!(
        read_first_tile(&path).data.as_u16(),
        Some(expected.as_slice())
    );
}

#[test]
fn converts_planar_rgb_native_frames_to_interleaved_rgb() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("planar.dcm");
    let mut options = TestDicomOptions::native(vec![
        255, 0, 0, 255, // R plane
        0, 255, 0, 255, // G plane
        0, 0, 255, 0, // B plane
    ]);
    options.planar_configuration = Some(1);
    write_test_dicom(&path, options);

    assert_eq!(
        rgb_bytes(&read_first_tile(&path)),
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]
    );
}

#[test]
fn expands_monochrome_8bit_native_frames_to_rgb() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mono.dcm");
    let mut options = TestDicomOptions::native(vec![0, 64, 128, 255]);
    options.samples_per_pixel = 1;
    options.photometric_interpretation = "MONOCHROME2";
    options.planar_configuration = None;
    write_test_dicom(&path, options);

    assert_eq!(
        rgb_bytes(&read_first_tile(&path)),
        vec![0, 0, 0, 64, 64, 64, 128, 128, 128, 255, 255, 255]
    );
}

#[test]
fn decodes_jpeg_extended_sequential_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extended-sequential-jpeg.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::JPEG_EXTENDED12_BIT,
            photometric_interpretation: "YBR_FULL_422",
            rows: 8,
            columns: 8,
            total_pixel_matrix_rows: 8,
            total_pixel_matrix_columns: 8,
            pixel_data: TestPixelData::Encapsulated(extended_sequential_8x8_jpeg()),
            ..TestDicomOptions::native(Vec::new())
        },
    );

    let tile = read_first_tile(&path);
    assert_eq!((tile.width, tile.height, tile.channels), (8, 8, 3));
    assert_eq!(tile.color_space, ColorSpace::Rgb);

    let raw = read_first_raw_compressed_tile(&path);
    assert_eq!(raw.compression(), Compression::Jpeg);
    assert_eq!(raw.data(), extended_sequential_8x8_jpeg());
}

#[test]
fn decodes_progressive_frames_stored_under_the_baseline_syntax() {
    // 3DHISTECH-1 writes SOF2 frames under JPEG Baseline. The committed
    // fixture holds one such frame, relabelled as JPEG Full Progression.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/public_dicom/progressive-sof2.dcm");
    let slide = DicomSlide::parse(&fixture).expect("open progressive fixture");
    let image = &slide.levels[0].parts[0];
    let photometric_interpretation = "YBR_FULL_422";
    assert_eq!(image.photometric_interpretation, photometric_interpretation);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progressive-under-baseline.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::JPEG_BASELINE8_BIT,
            photometric_interpretation,
            rows: image.tile_height as u16,
            columns: image.tile_width as u16,
            total_pixel_matrix_rows: image.tile_height,
            total_pixel_matrix_columns: image.tile_width,
            pixel_data: TestPixelData::Encapsulated(fixture_frames(&fixture).swap_remove(0)),
            ..TestDicomOptions::native(Vec::new())
        },
    );

    let relabelled = read_first_tile(&path);
    let declared = read_first_tile(&fixture);
    assert_eq!(
        (relabelled.width, relabelled.height),
        (declared.width, declared.height)
    );
    assert_eq!(relabelled.data.as_u8(), declared.data.as_u8());
    assert_eq!(
        read_first_raw_compressed_tile(&path).compression(),
        Compression::Jpeg
    );
}

#[test]
fn decodes_rle_lossless_rgb_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rle.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::RLE_LOSSLESS,
            samples_per_pixel: 3,
            photometric_interpretation: "RGB",
            planar_configuration: Some(1),
            pixel_spacing: Some("0.00025\\0.00025"),
            shared_pixel_spacing: None,
            pixel_data: TestPixelData::Encapsulated(rle_rgb_frame(
                &[255, 0, 0, 255],
                &[0, 255, 0, 255],
                &[0, 0, 255, 0],
            )),
            ..TestDicomOptions::native(Vec::new())
        },
    );

    assert_eq!(
        rgb_bytes(&read_first_tile(&path)),
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]
    );
}

#[test]
fn decodes_sixteen_bit_rle_lossless_rgb_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rle16.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::RLE_LOSSLESS,
            samples_per_pixel: 3,
            photometric_interpretation: "RGB",
            planar_configuration: Some(1),
            ..TestDicomOptions::uint16(TestPixelData::Encapsulated(rle_rgb16_frame(
                &[0x0102, 0x1112, 0x2122, 0x3132],
                &[0x0304, 0x1314, 0x2324, 0x3334],
                &[0x0506, 0x1516, 0x2526, 0x3536],
            )))
        },
    );

    let tile = read_first_tile(&path);
    assert_eq!(tile.data.as_u16().unwrap(), RGB16_2X2);
}

/// Lossless 16-bit JPEG 2000 codestream of [`RGB16_2X2`].
fn rgb16_2x2_jpeg2000() -> Vec<u8> {
    j2k_native::encode(
        &le_words(&RGB16_2X2),
        2,
        2,
        3,
        16,
        false,
        &j2k_native::EncodeOptions {
            reversible: true,
            num_decomposition_levels: 0,
            ..Default::default()
        },
    )
    .expect("encode 16-bit JPEG 2000 fixture")
}

#[test]
fn decodes_sixteen_bit_jpeg2000_rgb_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jp2k16.dcm");
    let codestream = rgb16_2x2_jpeg2000();
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::JPEG2000_LOSSLESS,
            samples_per_pixel: 3,
            photometric_interpretation: "RGB",
            planar_configuration: Some(0),
            total_pixel_matrix_columns: 4,
            number_of_frames: 2,
            ..TestDicomOptions::uint16(TestPixelData::EncapsulatedFrames(vec![
                codestream.clone(),
                codestream,
            ]))
        },
    );

    let slide = Slide::open(&path).expect("open 16-bit JPEG 2000 DICOM");
    let tiles = slide
        .read_tiles(&[
            TileRequest::new(0usize, 0usize, 0u32, 1, 0),
            TileRequest::new(0usize, 0usize, 0u32, 0, 0),
        ])
        .expect("read 16-bit JPEG 2000 batch");
    for tile in tiles {
        assert_eq!(tile.data.as_u16(), Some(RGB16_2X2.as_slice()));
    }
}

#[test]
fn decodes_sixteen_bit_jpeg2000_associated_image() {
    let dir = tempfile::tempdir().unwrap();
    write_test_dicom(
        &dir.path().join("a-level.dcm"),
        TestDicomOptions::native(test_rgb_pixel_data()),
    );
    write_test_dicom(
        &dir.path().join("b-label.dcm"),
        TestDicomOptions {
            sop_instance_uid: "1.2.826.0.1.3680043.10.777.2",
            image_type: "ORIGINAL\\PRIMARY\\LABEL\\NONE",
            transfer_syntax: uids::JPEG2000_LOSSLESS,
            ..TestDicomOptions::uint16(TestPixelData::Encapsulated(rgb16_2x2_jpeg2000()))
        },
    );

    let label = Slide::open(dir.path())
        .expect("open DICOM series with a 16-bit JPEG 2000 label")
        .read_associated("label")
        .expect("read 16-bit JPEG 2000 label");
    assert_eq!(label.data.as_u16(), Some(RGB16_2X2.as_slice()));
}

#[test]
fn decodes_sixteen_bit_lossless_jpeg_rgb_frame() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jpeg-lossless16.dcm");
    let encoded = j2k_jpeg::encode_jpeg_lossless(
        j2k_jpeg::JpegLosslessSamples::Rgb16 {
            data: &RGB16_2X2,
            width: 2,
            height: 2,
        },
        j2k_jpeg::JpegLosslessEncodeOptions::new(16),
    )
    .expect("encode 16-bit lossless JPEG fixture");
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::JPEG_LOSSLESS_SV1,
            samples_per_pixel: 3,
            photometric_interpretation: "RGB",
            planar_configuration: Some(0),
            ..TestDicomOptions::uint16(TestPixelData::Encapsulated(encoded.data))
        },
    );

    let tile = read_first_tile(&path);
    assert_eq!(tile.data.as_u16(), Some(RGB16_2X2.as_slice()));
}

#[test]
fn reads_monochrome16_jpeg2000_and_htj2k_as_rgb16() {
    let gray = [0_u16, 1, 32_768, u16::MAX];
    let encoded_samples: Vec<u8> = le_words(&gray);
    let classic = j2k::encode_j2k_lossless(
        j2k::J2kLosslessSamples {
            data: &encoded_samples,
            width: 2,
            height: 2,
            components: 1,
            bit_depth: 16,
            signed: false,
        },
        &j2k::J2kLosslessEncodeOptions::default(),
    )
    .expect("encode monochrome16 JPEG 2000 fixture")
    .codestream;
    let htj2k = j2k::recode_j2k_to_htj2k_lossless(&classic, j2k::J2kToHtj2kOptions::default())
        .expect("recode monochrome16 HTJ2K fixture")
        .bytes;
    let expected: Vec<u16> = gray
        .into_iter()
        .flat_map(|sample| [sample, sample, sample])
        .collect();

    for (name, transfer_syntax, codestream) in [
        ("jpeg2000", uids::JPEG2000_LOSSLESS, classic),
        ("htj2k", HTJ2K_LOSSLESS_TRANSFER_SYNTAX, htj2k),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("monochrome16-{name}.dcm"));
        write_test_dicom(
            &path,
            TestDicomOptions {
                transfer_syntax,
                samples_per_pixel: 1,
                photometric_interpretation: "MONOCHROME2",
                planar_configuration: None,
                ..TestDicomOptions::uint16(TestPixelData::Encapsulated(codestream))
            },
        );

        let tile = read_first_tile(&path);
        assert_eq!(tile.channels, 3);
        assert_eq!(tile.color_space, ColorSpace::Rgb);
        assert_eq!(tile.data.as_u16(), Some(expected.as_slice()), "{name}");
    }
}

#[test]
fn converts_sixteen_bit_jpeg2000_ybr_to_rgb16_once() {
    let ybr = [
        0_u16,
        32_768,
        32_768,
        32_768,
        32_768,
        32_768,
        u16::MAX,
        32_768,
        32_768,
        30_000,
        20_000,
        50_000,
    ];
    let encoded_samples: Vec<u8> = le_words(&ybr);
    let mut options = j2k::J2kLosslessEncodeOptions::default();
    options.reversible_transform = j2k::ReversibleTransform::None53;
    let ybr_full = j2k::encode_j2k_lossless(
        j2k::J2kLosslessSamples {
            data: &encoded_samples,
            width: 2,
            height: 2,
            components: 3,
            bit_depth: 16,
            signed: false,
        },
        &options,
    )
    .expect("encode YBR_FULL JPEG 2000 fixture")
    .codestream;
    let expected = [
        0_u16,
        0,
        0,
        32_768,
        32_768,
        32_768,
        u16::MAX,
        u16::MAX,
        u16::MAX,
        54_159,
        22_088,
        7_375,
    ];
    let rgb_samples: Vec<u8> = le_words(&expected);
    let ybr_rct = j2k::encode_j2k_lossless(
        j2k::J2kLosslessSamples {
            data: &rgb_samples,
            width: 2,
            height: 2,
            components: 3,
            bit_depth: 16,
            signed: false,
        },
        &j2k::J2kLosslessEncodeOptions::default(),
    )
    .expect("encode YBR_RCT JPEG 2000 fixture")
    .codestream;

    for (name, photometric_interpretation, codestream) in [
        ("ybr-full", "YBR_FULL", ybr_full),
        ("ybr-rct", "YBR_RCT", ybr_rct),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}16.dcm"));
        write_test_dicom(
            &path,
            TestDicomOptions {
                transfer_syntax: uids::JPEG2000_LOSSLESS,
                samples_per_pixel: 3,
                photometric_interpretation,
                planar_configuration: Some(0),
                ..TestDicomOptions::uint16(TestPixelData::Encapsulated(codestream))
            },
        );

        assert_eq!(
            read_first_tile(&path).data.as_u16(),
            Some(expected.as_slice()),
            "{name}"
        );
    }
}

/// A 3x2 frame of `samples`, native little-endian and interleaved, RLE-coded
/// by j2k-tilecodec's encoder, which codes runs as pydicom does.
fn rle_encoded(samples: &[u8], samples_per_pixel: u16, bits_allocated: u16) -> Vec<u8> {
    use j2k_tilecodec::{DicomRleCodec, DicomRleLayout, DicomRlePlanarConfiguration};
    let layout = DicomRleLayout::new(
        2,
        3,
        samples_per_pixel,
        bits_allocated,
        DicomRlePlanarConfiguration::Interleaved,
    )
    .unwrap();
    let mut frame = Vec::new();
    DicomRleCodec::encode_frame(samples, layout, &mut frame).unwrap();
    frame
}

#[test]
fn decodes_rle_monochrome_frames_to_gray_rgb() {
    let gray8 = [7, 7, 7, 200, 0, 9];
    let tile = decode_rle_lossless_frame(
        &rle_encoded(&gray8, 1, 8),
        3,
        2,
        1,
        "MONOCHROME2",
        DicomBitDepth::Eight,
    )
    .unwrap();
    let expected: Vec<u8> = gray8.iter().flat_map(|&gray| [gray; 3]).collect();
    assert_eq!(tile.data.as_u8().unwrap(), expected.as_slice());

    // Twelve significant bits of 16: the stored high bits are masked off.
    let gray16 = [0xF123_u16, 0x0FFF, 0x0000, 0xA001, 0x0800, 0x0800];
    let native: Vec<u8> = gray16.iter().flat_map(|word| word.to_le_bytes()).collect();
    let tile = decode_rle_lossless_frame(
        &rle_encoded(&native, 1, 16),
        3,
        2,
        1,
        "MONOCHROME1",
        DicomBitDepth::Uint16 { bits_stored: 12 },
    )
    .unwrap();
    let expected: Vec<u16> = gray16.iter().flat_map(|&word| [word & 0x0FFF; 3]).collect();
    assert_eq!(tile.data.as_u16().unwrap(), expected.as_slice());
}

#[test]
fn rle_frames_are_read_as_pydicom_reads_them() {
    let rgb: Vec<u8> = (0..18).map(|value| value * 13).collect();
    let frame = rle_encoded(&rgb, 3, 8);
    let decode = |frame: &[u8]| {
        decode_rle_lossless_frame(frame, 3, 2, 3, "RGB", DicomBitDepth::Eight)
            .map(|tile| tile.data.as_u8().unwrap().to_vec())
    };
    assert_eq!(decode(&frame).unwrap(), rgb);

    // A last segment that runs on past its rows, as some encoders write it:
    // the extra samples are discarded.
    let mut overlong = frame.clone();
    overlong.extend_from_slice(&[0xFE, 0x55]);
    assert_eq!(decode(&overlong).unwrap(), rgb);

    // A header naming more segments than the frame's samples is an error,
    // not a frame read from its first segments.
    let mut extra_segment = frame.clone();
    extra_segment[0..4].copy_from_slice(&4u32.to_le_bytes());
    let end = extra_segment.len() as u32;
    extra_segment[16..20].copy_from_slice(&end.to_le_bytes());
    extra_segment.extend_from_slice(&[0xFB, 0x00]);
    assert!(matches!(
        decode(&extra_segment),
        Err(WsiError::Codec {
            codec: "DICOM RLE",
            ..
        })
    ));

    // A segment that ends before its rows do is an error.
    assert!(matches!(
        decode(&frame[..frame.len() - 2]),
        Err(WsiError::Codec {
            codec: "DICOM RLE",
            ..
        })
    ));
}

/// A JPEG-LS codestream of `samples`, interleaved, as j2k-jpegls encodes it.
fn jpegls_encoded(samples: j2k_jpegls::JpegLsSamples<'_>, bit_depth: u8, near: u8) -> Vec<u8> {
    let mut options = j2k_jpegls::JpegLsEncodeOptions::new(bit_depth);
    options.near = near;
    j2k_jpegls::encode_jpegls(samples, &options).unwrap().data
}

const RGB8_2X2: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0];

#[test]
fn decodes_jpegls_lossless_rgb_frame_and_passes_its_codestream_through() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jpegls.dcm");
    let codestream = jpegls_encoded(
        j2k_jpegls::JpegLsSamples::U8 {
            data: &RGB8_2X2,
            width: 2,
            height: 2,
            components: 3,
        },
        8,
        0,
    );
    assert_eq!(
        codestream.len() % 2,
        1,
        "the stored frame carries a padding byte"
    );
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(uids::JPEGLS_LOSSLESS, codestream.clone()),
    );

    assert_eq!(rgb_bytes(&read_first_tile(&path)), RGB8_2X2);
    let raw = read_first_raw_compressed_tile(&path);
    assert_eq!(raw.compression(), Compression::JpegLs);
    assert_eq!(
        raw.data(),
        codestream.as_slice(),
        "without the DICOM padding"
    );
}

#[test]
fn decodes_jpegls_gray_and_near_lossless_frames() {
    // Twelve-bit gray words, as DICOM stores them in 16 bits.
    let gray12 = [0x0FFF_u16, 0x0123, 0x0800, 0x0000, 0x0ABC, 0x0007];
    let codestream = jpegls_encoded(
        j2k_jpegls::JpegLsSamples::U16 {
            data: &gray12,
            width: 3,
            height: 2,
            components: 1,
        },
        12,
        0,
    );
    let tile = decode_jpegls_frame(
        &codestream,
        3,
        2,
        1,
        "MONOCHROME2",
        DicomBitDepth::Uint16 { bits_stored: 12 },
    )
    .unwrap();
    let expected: Vec<u16> = gray12.iter().flat_map(|&word| [word; 3]).collect();
    assert_eq!(tile.data.as_u16().unwrap(), expected.as_slice());

    // A near-lossless stream decodes within its NEAR of the source.
    let rgb: Vec<u8> = (0..48u8).map(|value| value.wrapping_mul(37)).collect();
    let near = jpegls_encoded(
        j2k_jpegls::JpegLsSamples::U8 {
            data: &rgb,
            width: 4,
            height: 4,
            components: 3,
        },
        8,
        2,
    );
    let tile = decode_jpegls_frame(&near, 4, 4, 3, "RGB", DicomBitDepth::Eight).unwrap();
    for (decoded, source) in tile.data.as_u8().unwrap().iter().zip(&rgb) {
        assert!(decoded.abs_diff(*source) <= 2, "{decoded} vs {source}");
    }
}

#[test]
fn jpegls_frames_must_match_the_image_they_belong_to() {
    let codestream = jpegls_encoded(
        j2k_jpegls::JpegLsSamples::U8 {
            data: &RGB8_2X2,
            width: 2,
            height: 2,
            components: 3,
        },
        8,
        0,
    );
    for (width, samples, photometric, bit_depth) in [
        (4, 3, "RGB", DicomBitDepth::Eight),
        (2, 1, "MONOCHROME2", DicomBitDepth::Eight),
        (2, 3, "RGB", DicomBitDepth::Uint16 { bits_stored: 12 }),
    ] {
        assert!(
            matches!(
                decode_jpegls_frame(&codestream, width, 2, samples, photometric, bit_depth),
                Err(WsiError::Unsupported { .. })
            ),
            "{width} {samples} {bit_depth:?}"
        );
    }
    assert!(matches!(
        decode_jpegls_frame(&codestream[..20], 2, 2, 3, "RGB", DicomBitDepth::Eight),
        Err(WsiError::Codec {
            codec: "JPEG-LS",
            ..
        })
    ));
    assert!(matches!(
        decode_jpegls_frame(&codestream, 2, 2, 3, "YBR_FULL", DicomBitDepth::Eight),
        Err(WsiError::DisplayConversion(_))
    ));
}

#[test]
fn rejects_rle_working_set_above_decoded_image_budget() {
    let mut frame = vec![0; 64];
    frame[0..4].copy_from_slice(&1u32.to_le_bytes());
    frame[4..8].copy_from_slice(&64u32.to_le_bytes());

    let error = decode_rle_lossless_frame(
        &frame,
        16_384,
        8_193,
        1,
        "MONOCHROME2",
        DicomBitDepth::Eight,
    )
    .expect_err("oversized RLE working set must be rejected before allocation");
    assert!(
        matches!(error, WsiError::ResourceLimit { .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn reads_htj2k_rpcl_raw_compressed_frame_without_dicom_padding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("htj2k-rpcl.dcm");
    let codestream = vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9];
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX, codestream.clone()),
    );

    let raw = read_first_raw_compressed_tile(&path);
    assert_eq!(raw.compression(), Compression::Jp2kRgb);
    assert_eq!(raw.width(), 2);
    assert_eq!(raw.height(), 2);
    assert_eq!(raw.bits_allocated(), 8);
    assert_eq!(raw.samples_per_pixel(), 3);
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    assert_eq!(raw.data(), codestream);
}

#[test]
fn reads_htj2k_rpcl_ybr_full_raw_compressed_frame_as_ycbcr() {
    assert_ybr_full_raw_compressed_frame_is_ycbcr(
        "htj2k-rpcl-ybr-full.dcm",
        HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
    );
}

#[test]
fn reads_general_htj2k_ybr_full_raw_compressed_frame_as_ycbcr() {
    assert_ybr_full_raw_compressed_frame_is_ycbcr(
        "htj2k-general-ybr-full.dcm",
        "1.2.840.10008.1.2.4.203",
    );
}

#[test]
fn reads_legacy_htj2k_ybr_full_422_raw_compressed_frame_as_ycbcr() {
    for transfer_syntax in [HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX, HTJ2K_TRANSFER_SYNTAX] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("htj2k-legacy-ybr-full-422.dcm");
        let codestream = vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9];
        write_test_dicom(
            &path,
            TestDicomOptions {
                transfer_syntax,
                samples_per_pixel: 3,
                photometric_interpretation: "YBR_FULL_422",
                planar_configuration: Some(0),
                pixel_spacing: Some("0.00025\\0.00025"),
                shared_pixel_spacing: None,
                pixel_data: TestPixelData::Encapsulated(codestream.clone()),
                ..TestDicomOptions::native(Vec::new())
            },
        );

        let raw = read_first_raw_compressed_tile(&path);
        assert_eq!(raw.compression(), Compression::Jp2kYcbcr);
        assert_eq!(
            raw.photometric_interpretation(),
            EncodedTilePhotometricInterpretation::YbrFull422
        );
        assert_eq!(raw.data(), codestream);
    }
}

fn tile_codec_kind_of(transfer_syntax_uid: &str) -> TileCodecKind {
    DicomTransferSyntax::from_uid(transfer_syntax_uid)
        .expect("supported transfer syntax")
        .tile_codec_kind()
}

#[test]
fn tile_codec_kind_classifies_dicom_transfer_syntaxes() {
    for transfer_syntax in [
        uids::JPEG_BASELINE8_BIT,
        uids::JPEG_EXTENDED12_BIT,
        JPEG_SPECTRAL_SELECTION_TRANSFER_SYNTAX,
        JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX,
        uids::JPEG_LOSSLESS,
        uids::JPEG_LOSSLESS_SV1,
    ] {
        assert_eq!(tile_codec_kind_of(transfer_syntax), TileCodecKind::Jpeg);
    }
    assert_eq!(
        tile_codec_kind_of(uids::JPEG2000_LOSSLESS),
        TileCodecKind::Jp2k
    );
    assert_eq!(
        tile_codec_kind_of(HTJ2K_LOSSLESS_TRANSFER_SYNTAX),
        TileCodecKind::Htj2k
    );
    assert_eq!(
        tile_codec_kind_of(HTJ2K_TRANSFER_SYNTAX),
        TileCodecKind::Htj2k
    );
    assert_eq!(
        tile_codec_kind_of(uids::EXPLICIT_VR_LITTLE_ENDIAN),
        TileCodecKind::Other
    );
}

#[test]
fn transfer_syntax_classification_covers_every_supported_uid() {
    let rgb = "RGB";
    let cases = [
        (
            uids::IMPLICIT_VR_LITTLE_ENDIAN,
            Compression::None,
            Some(false),
            false,
        ),
        (
            uids::EXPLICIT_VR_LITTLE_ENDIAN,
            Compression::None,
            Some(false),
            false,
        ),
        (
            EXPLICIT_VR_BIG_ENDIAN_TRANSFER_SYNTAX,
            Compression::None,
            Some(false),
            false,
        ),
        (
            uids::JPEG_BASELINE8_BIT,
            Compression::Jpeg,
            Some(true),
            true,
        ),
        (
            uids::JPEG_EXTENDED12_BIT,
            Compression::Jpeg,
            Some(true),
            true,
        ),
        (
            JPEG_SPECTRAL_SELECTION_TRANSFER_SYNTAX,
            Compression::Jpeg,
            Some(true),
            true,
        ),
        (
            JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX,
            Compression::Jpeg,
            Some(true),
            true,
        ),
        (uids::JPEG_LOSSLESS, Compression::Jpeg, Some(false), true),
        (
            uids::JPEG_LOSSLESS_SV1,
            Compression::Jpeg,
            Some(false),
            true,
        ),
        (
            uids::JPEG2000_LOSSLESS,
            Compression::Jp2kRgb,
            Some(false),
            true,
        ),
        (uids::JPEG2000, Compression::Jp2kRgb, None, true),
        (
            HTJ2K_LOSSLESS_TRANSFER_SYNTAX,
            Compression::Jp2kRgb,
            Some(false),
            true,
        ),
        (
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            Compression::Jp2kRgb,
            Some(false),
            true,
        ),
        (HTJ2K_TRANSFER_SYNTAX, Compression::Jp2kRgb, None, true),
        (uids::RLE_LOSSLESS, Compression::Rle, Some(false), true),
        (
            uids::JPEGLS_LOSSLESS,
            Compression::JpegLs,
            Some(false),
            true,
        ),
        (uids::JPEGLS_NEAR_LOSSLESS, Compression::JpegLs, None, true),
    ];
    for (uid, compression, lossy, encapsulated) in cases {
        let transfer_syntax = DicomTransferSyntax::from_uid(uid).expect(uid);
        assert_eq!(
            transfer_syntax.source_compression(rgb),
            compression,
            "{uid}"
        );
        assert_eq!(transfer_syntax.is_lossy(), lossy, "{uid}");
        assert_eq!(transfer_syntax.is_encapsulated(), encapsulated, "{uid}");
    }
    assert_eq!(
        DicomTransferSyntax::from_uid(HTJ2K_TRANSFER_SYNTAX)
            .unwrap()
            .source_compression("YBR_ICT"),
        Compression::Jp2kYcbcr
    );
    assert_eq!(
        DicomTransferSyntax::from_uid(uids::JPEG_BASELINE8_BIT)
            .unwrap()
            .source_compression("YBR_FULL_422"),
        Compression::Jpeg
    );
    for unsupported in [uids::DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN, ""] {
        assert_eq!(
            DicomTransferSyntax::from_uid(unsupported),
            None,
            "{unsupported}"
        );
    }
}

#[test]
fn reads_jpeg2000_ybr_rct_raw_compressed_frame_as_ycbcr() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jpeg2000-ybr-rct.dcm");
    let codestream = vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9];
    write_test_dicom(
        &path,
        TestDicomOptions {
            transfer_syntax: uids::JPEG2000_LOSSLESS,
            samples_per_pixel: 3,
            photometric_interpretation: "YBR_RCT",
            planar_configuration: Some(0),
            pixel_spacing: Some("0.00025\\0.00025"),
            shared_pixel_spacing: None,
            pixel_data: TestPixelData::Encapsulated(codestream.clone()),
            ..TestDicomOptions::native(Vec::new())
        },
    );

    let raw = read_first_raw_compressed_tile(&path);
    assert_eq!(raw.compression(), Compression::Jp2kYcbcr);
    assert_eq!(raw.width(), 2);
    assert_eq!(raw.height(), 2);
    assert_eq!(raw.bits_allocated(), 8);
    assert_eq!(raw.samples_per_pixel(), 3);
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
    assert_eq!(raw.data(), codestream);
}

#[test]
fn decodes_jpeg2000_rgb_ybr_ict_and_ybr_rct_paths_independently() {
    let cases = [
        (
            "rgb",
            uids::JPEG2000,
            "RGB",
            include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.j2k").as_slice(),
            include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.ppm").as_slice(),
            4,
            100,
        ),
        (
            "ybr-ict",
            uids::JPEG2000,
            "YBR_ICT",
            include_bytes!("../../../../tests/fixtures/jp2k/rgb_mct.j2k").as_slice(),
            include_bytes!("../../../../tests/fixtures/jp2k/rgb_mct.ppm").as_slice(),
            4,
            100,
        ),
        (
            "ybr-rct",
            uids::JPEG2000_LOSSLESS,
            "YBR_RCT",
            include_bytes!("../../../../tests/fixtures/jp2k/rgb_rct.j2k").as_slice(),
            include_bytes!("../../../../tests/fixtures/jp2k/rgb_rct.ppm").as_slice(),
            0,
            0,
        ),
    ];

    for (name, transfer_syntax, photometric, codestream, reference, max_delta, mean_x100) in cases {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(format!("{name}.dcm"));
        write_test_dicom(
            &path,
            TestDicomOptions {
                transfer_syntax,
                samples_per_pixel: 3,
                photometric_interpretation: photometric,
                planar_configuration: Some(0),
                rows: 12,
                columns: 16,
                total_pixel_matrix_rows: 12,
                total_pixel_matrix_columns: 16,
                pixel_data: TestPixelData::Encapsulated(codestream.to_vec()),
                ..TestDicomOptions::native(Vec::new())
            },
        );

        let tile = read_first_tile(&path);
        crate::test_support::assert_cpu_tile_matches_rgb_fixture_with_tolerance(
            &tile,
            &load_rgb_fixture(reference),
            max_delta,
            mean_x100,
            name,
        );
    }
}

#[test]
fn corrupt_compressed_frames_preserve_tile_context_for_each_codec() {
    for (file_name, transfer_syntax, frame) in [
        ("corrupt-jpeg.dcm", JPEG_TRANSFER_SYNTAX, vec![0; 16]),
        ("corrupt-jp2k.dcm", uids::JPEG2000_LOSSLESS, vec![0; 16]),
        ("corrupt-rle.dcm", RLE_TRANSFER_SYNTAX, vec![0; 16]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(file_name);
        let mut options = TestDicomOptions::native(Vec::new());
        options.transfer_syntax = transfer_syntax;
        options.pixel_data = TestPixelData::Encapsulated(frame);
        write_test_dicom(&path, options);
        let slide = Slide::open(&path).expect("corrupt payload metadata should still open");
        let request = TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        };

        let error = match slide.read_tile(&request) {
            Ok(_) => panic!("corrupt {transfer_syntax} frame must fail decoding"),
            Err(error) => error,
        };
        let WsiError::TileRead {
            col,
            row,
            level,
            reason,
        } = error
        else {
            panic!("expected contextual tile-read error, got {error:?}");
        };
        assert_eq!((col, row, level), (0, 0, 0));
        assert!(!reason.is_empty());

        let (reader, _) = super::runtime::reader_and_first_image(&path);
        let direct_error = match reader.read_tile_cpu(&request) {
            Ok(_) => panic!("direct corrupt {transfer_syntax} frame decode must fail"),
            Err(error) => error,
        };
        let WsiError::TileRead {
            col,
            row,
            level,
            reason,
        } = direct_error
        else {
            panic!("expected direct contextual tile-read error, got {direct_error:?}");
        };
        assert_eq!((col, row, level), (0, 0, 0));
        assert!(!reason.is_empty());
    }
}

#[test]
fn raw_photometric_keeps_monochrome1_apart_from_monochrome2() {
    use super::super::decode::raw_photometric_interpretation;

    assert_eq!(
        raw_photometric_interpretation(1, "MONOCHROME1").unwrap(),
        EncodedTilePhotometricInterpretation::Monochrome1
    );
    assert_eq!(
        raw_photometric_interpretation(1, "MONOCHROME2").unwrap(),
        EncodedTilePhotometricInterpretation::Monochrome2
    );
    assert!(raw_photometric_interpretation(1, "PALETTE COLOR").is_err());
}
