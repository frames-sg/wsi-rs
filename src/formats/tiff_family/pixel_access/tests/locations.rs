use super::*;
use crate::core::registry::ManagedSlideReader;
pub(super) use crate::test_support::locations::{single_unit, stored_tile};

pub(super) fn tile_location(reader: &TiffPixelReader, req: &TileRequest) -> TileLocation {
    reader
        .tile_location(req)
        .unwrap_or_else(|err| panic!("tile location of {req:?}: {err}"))
}

/// The standalone stream, using the reader's still-open fixture file.
pub(super) fn assemble_unit(reader: &TiffPixelReader, unit: &EncodedUnit) -> Vec<u8> {
    crate::test_support::locations::assemble_with(unit, |segment| {
        reader
            .container
            .pread(segment.offset, segment.length)
            .unwrap()
    })
}

pub(super) fn assert_location_round_trip(
    reader: &TiffPixelReader,
    req: &TileRequest,
) -> (EncodedUnit, RawCompressedTile) {
    let location = tile_location(reader, req);
    let unit = single_unit(&location).clone();
    let raw = reader
        .read_raw_compressed_tile(req)
        .unwrap_or_else(|err| panic!("raw tile {req:?}: {err}"));
    assert_eq!(
        assemble_unit(reader, &unit),
        raw.data(),
        "assembled location of {req:?} differs from the raw tile"
    );
    assert_eq!(
        (raw.width(), raw.height()),
        unit.stored_size(),
        "raw tile {req:?} size differs from its stored unit"
    );
    assert_eq!(
        raw.tile_region(),
        unit.source_region(),
        "raw tile {req:?} region differs from its location's source region"
    );
    (unit, raw)
}

fn request(col: i64, row: i64) -> TileRequest {
    TileRequest::new(0usize, 0usize, 0u32, col, row)
}

fn deflate(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), DeflateCompression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn inflate(bytes: &[u8]) -> Vec<u8> {
    use std::io::Read;
    let mut decoded = Vec::new();
    flate2::read::ZlibDecoder::new(bytes)
        .read_to_end(&mut decoded)
        .unwrap();
    decoded
}

fn gray_ramp(width: u32, height: u32, seed: u8) -> Vec<u8> {
    (0..width * height)
        .map(|index| (index as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

/// Applies TIFF Predictor 2 to rows of `width` 8-bit samples.
fn horizontal_difference(pixels: &[u8], width: usize) -> Vec<u8> {
    pixels
        .chunks(width)
        .flat_map(|row| {
            (0..width).map(move |x| {
                if x == 0 {
                    row[0]
                } else {
                    row[x].wrapping_sub(row[x - 1])
                }
            })
        })
        .collect()
}

#[test]
fn tiled_jpeg_locations_assemble_to_the_raw_tiles() {
    let tiles = [
        encode_solid_rgb_jpeg(8, 8, [200, 10, 30]),
        encode_solid_rgb_jpeg(8, 8, [10, 200, 30]),
    ];
    let reader = build_tiled_encoded_reader(16, 8, 8, 8, &tiles, Compression::Jpeg, 7, 3, 6);

    for (col, tile) in tiles.iter().enumerate() {
        let (unit, raw) = assert_location_round_trip(&reader, &request(col as i64, 0));
        assert_eq!(raw.data(), tile.as_slice());
        assert_eq!(unit.framing(), StoredFraming::Standalone);
        assert_eq!(unit.codec().compression(), Compression::Jpeg);
        assert_eq!(unit.codec().samples_per_pixel(), 3);
        assert_eq!(unit.codec().bits_per_sample(), 8);
        assert_eq!(unit.stored_size(), (8, 8));
        assert_eq!(unit.path(), reader.container.path());
    }
}

#[test]
fn edge_tiles_report_the_size_their_stream_is_encoded_at() {
    let clipped_jpeg = encode_solid_rgb_jpeg(12, 10, [200, 10, 30]);
    let reader =
        build_tiled_encoded_reader(12, 10, 16, 16, &[clipped_jpeg], Compression::Jpeg, 7, 3, 6);
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (12, 10));

    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let reader = build_tiled_encoded_reader(
        16,
        12,
        32,
        16,
        &[codestream],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (16, 12));

    let padded_jpeg = encode_solid_rgb_jpeg(16, 16, [10, 200, 30]);
    let reader =
        build_tiled_encoded_reader(12, 10, 16, 16, &[padded_jpeg], Compression::Jpeg, 7, 3, 6);
    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (16, 16));
    assert_eq!(raw.tile_region(), PixelRect::new(0, 0, 12, 10));

    let oversized_jpeg = encode_solid_rgb_jpeg(20, 18, [30, 30, 200]);
    let reader = build_tiled_encoded_reader(
        12,
        10,
        16,
        16,
        &[oversized_jpeg],
        Compression::Jpeg,
        7,
        3,
        6,
    );
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (20, 18));

    // A stray byte between markers, which the raw JPEG scanner skips.
    let mut padded_markers = encode_solid_rgb_jpeg(12, 10, [90, 90, 90]);
    padded_markers.insert(2, 0x00);
    let reader = build_tiled_encoded_reader(
        12,
        10,
        16,
        16,
        &[padded_markers],
        Compression::Jpeg,
        7,
        3,
        6,
    );
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (12, 10));

    let codestream = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k");
    let reader = build_tiled_encoded_reader(
        16,
        12,
        32,
        16,
        &[jp2_wrapped(codestream, (16, 12), 3)],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (16, 12));

    // Headers longer than the first read are found by the second.
    let mut long_headers = encode_solid_rgb_jpeg(12, 10, [60, 120, 180]);
    let mut app15 = vec![0xFF, 0xEF];
    app15.extend_from_slice(&6002u16.to_be_bytes());
    app15.resize(app15.len() + 6000, 0);
    long_headers.splice(2..2, app15);
    let reader =
        build_tiled_encoded_reader(12, 10, 16, 16, &[long_headers], Compression::Jpeg, 7, 3, 6);
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (12, 10));

    // A first read that ends on a marker's FF byte before the first scan
    // does not decide: the later SOF0, which raw reads take, follows it.
    let real = encode_solid_rgb_jpeg(12, 10, [20, 160, 60]);
    let sof = real.windows(2).position(|m| m == [0xFF, 0xC0]).unwrap();
    let sof_len = usize::from(u16::from_be_bytes([real[sof + 2], real[sof + 3]]));
    let mut early_sof = real[sof..sof + 2 + sof_len].to_vec();
    early_sof[5..9].copy_from_slice(&[0, 32, 0, 32]);
    let payload = 4095 - 2 - early_sof.len() - 4;
    let mut padding = vec![0xFF, 0xEF];
    padding.extend_from_slice(&((payload + 2) as u16).to_be_bytes());
    padding.resize(padding.len() + payload, 0);
    let mut double_sof = real.clone();
    double_sof.splice(2..2, [early_sof, padding].concat());
    assert_eq!(double_sof[4095], 0xFF);
    let reader =
        build_tiled_encoded_reader(12, 10, 16, 16, &[double_sof], Compression::Jpeg, 7, 3, 6);
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (12, 10));

    // A trailing free box makes the JP2 file longer than both bounded reads.
    let mut long_jp2 = jp2_wrapped(codestream, (16, 12), 3);
    long_jp2.extend_from_slice(&(8u32 + 70_000).to_be_bytes());
    long_jp2.extend_from_slice(b"free");
    long_jp2.resize(long_jp2.len() + 70_000, 0);
    let reader = build_tiled_encoded_reader(
        16,
        12,
        32,
        16,
        &[long_jp2],
        Compression::Jp2kRgb,
        33004,
        3,
        2,
    );
    let (unit, _) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.stored_size(), (16, 12));

    let reader =
        build_tiled_encoded_reader(12, 10, 16, 16, &[vec![7; 64]], Compression::Jpeg, 7, 3, 6);
    let location = tile_location(&reader, &request(0, 0));
    assert_eq!(single_unit(&location).stored_size(), (16, 16));
}

fn jp2_wrapped(codestream: &[u8], (width, height): (u32, u32), components: u16) -> Vec<u8> {
    let boxed = |kind: &[u8; 4], payload: &[u8]| {
        let mut out = (8 + payload.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    };
    let mut ihdr = height.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&components.to_be_bytes());
    ihdr.extend_from_slice(&[7, 7, 0, 0]); // 8-bit unsigned, J2K, known color, no IPR
    let colr = [1, 0, 0, 0, 0, 0, 16]; // enumerated sRGB
    let header = [boxed(b"ihdr", &ihdr), boxed(b"colr", &colr)].concat();
    [
        boxed(b"jP  ", &[0x0D, 0x0A, 0x87, 0x0A]),
        boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "),
        boxed(b"jp2h", &header),
        boxed(b"jp2c", codestream),
    ]
    .concat()
}

#[test]
fn tiled_jpeg_tables_locations_share_the_tables_and_assemble_to_the_raw_tiles() {
    let (first, tables) = split_test_jpeg_tables(&encode_solid_rgb_jpeg(8, 8, [40, 180, 90]));
    let (second, _) = split_test_jpeg_tables(&encode_solid_rgb_jpeg(8, 8, [180, 40, 90]));
    let reader = build_tiled_jpeg_reader_with_tables(16, 8, 8, 8, &[first, second], tables.clone());

    let units: Vec<EncodedUnit> = (0..2)
        .map(|col| assert_location_round_trip(&reader, &request(col, 0)).0)
        .collect();
    for unit in &units {
        assert_eq!(unit.framing(), StoredFraming::JpegTables);
        assert_eq!(unit.codec().jpeg_tables(), Some(tables.as_slice()));
        assert_eq!(
            unit.codec().photometric_interpretation(),
            EncodedTilePhotometricInterpretation::YbrFull422
        );
    }
    assert_eq!(
        units[0].codec().jpeg_tables().unwrap().as_ptr(),
        units[1].codec().jpeg_tables().unwrap().as_ptr(),
        "tiles of one IFD share one table buffer"
    );
}

#[test]
fn deflate_tiles_pass_through_as_stored_with_clipped_edge_regions() {
    let pixels = [gray_ramp(8, 8, 3), gray_ramp(8, 8, 90)];
    let spec = TiledTiffSpec::new(12, 8, (8, 8), 8);
    let file = spec.write(&[deflate(&pixels[0]), deflate(&pixels[1])]);
    let reader = spec.reader(&file, Compression::Deflate);

    for col in 0..2 {
        let req = request(col, 0);
        let (unit, raw) = assert_location_round_trip(&reader, &req);
        assert_eq!(unit.framing(), StoredFraming::BarePayload);
        assert_eq!(unit.codec().compression(), Compression::Deflate);
        assert_eq!(unit.codec().predictor(), Predictor::None);
        assert_eq!(unit.codec().byte_order(), Some(ByteOrder::LittleEndian));
        assert_eq!(unit.stored_size(), (8, 8));
        assert_eq!(raw.compression(), Compression::Deflate);
        assert_eq!((raw.width(), raw.height()), (8, 8));
        assert_eq!(inflate(raw.data()), pixels[col as usize]);

        let tile = reader.read_tile_cpu(&req).unwrap();
        let width = if col == 0 { 8 } else { 4 };
        let clipped = PixelRect::new(0, 0, width, 8);
        assert_eq!(
            stored_tile(&tile_location(&reader, &req)).tile_size(),
            (width, 8)
        );
        assert_eq!(unit.source_region(), clipped);
        assert_eq!(unit.tile_region(), clipped);
        assert_eq!(raw.tile_region(), clipped);
        let visible: Vec<u8> = pixels[col as usize]
            .chunks(8)
            .flat_map(|row| row[..width as usize].to_vec())
            .collect();
        assert_eq!(tile.data.as_u8(), Some(visible.as_slice()));
    }
}

#[test]
fn uncompressed_rgb_tiles_pass_through_as_the_decoded_samples() {
    let pixels: Vec<u8> = (0..8 * 8 * 3).map(|value| value as u8).collect();
    let spec = TiledTiffSpec::new(8, 8, (8, 8), 1).rgb();
    let file = spec.write(std::slice::from_ref(&pixels));
    let reader = spec.reader(&file, Compression::None);

    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.framing(), StoredFraming::BarePayload);
    assert_eq!(raw.compression(), Compression::None);
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    assert_eq!((raw.bits_allocated(), raw.samples_per_pixel()), (8, 3));
    assert_eq!(raw.data(), pixels.as_slice());
    assert_eq!(
        reader.read_tile_cpu(&request(0, 0)).unwrap().data.as_u8(),
        Some(pixels.as_slice())
    );
}

#[test]
fn predictor_tiles_report_the_predictor_and_pass_through_decoded() {
    let pixels = gray_ramp(8, 8, 11);
    let differenced = horizontal_difference(&pixels, 8);
    let spec = TiledTiffSpec::new(8, 8, (8, 8), 8).tag(317, 2);
    let file = spec.write(&[deflate(&differenced)]);
    let reader = spec.reader(&file, Compression::Deflate);
    let req = request(0, 0);

    let location = tile_location(&reader, &req);
    let unit = single_unit(&location);
    assert_eq!(unit.codec().predictor(), Predictor::Horizontal);
    assert_eq!(inflate(&assemble_unit(&reader, unit)), differenced);

    let raw = reader.read_raw_compressed_tile(&req).unwrap();
    assert_eq!(raw.compression(), Compression::None);
    assert_eq!((raw.width(), raw.height()), (8, 8));
    assert_eq!(raw.data(), pixels.as_slice());
    assert!(reader.tile_encoded_upper_bound(&req).unwrap() >= raw.data().len() as u64);
}

#[test]
fn empty_tiles_are_absent_and_have_no_raw_payload() {
    let spec = TiledTiffSpec::new(16, 8, (8, 8), 8);
    let file = spec.write(&[deflate(&gray_ramp(8, 8, 1)), Vec::new()]);
    let reader = spec.reader(&file, Compression::Deflate);

    assert!(matches!(
        tile_location(&reader, &request(0, 0)),
        TileLocation::Stored(_)
    ));
    assert_eq!(tile_location(&reader, &request(1, 0)), TileLocation::Absent);
    let err = reader.read_raw_compressed_tile(&request(1, 0)).unwrap_err();
    assert!(
        err.to_string().contains("Absent"),
        "unexpected error: {err}"
    );
}

#[test]
fn planar_tiles_list_one_unit_per_sample_plane_and_interleave_raw_samples() {
    let planes: Vec<Vec<u8>> = (0..3).map(|plane| vec![plane * 40; 64]).collect();
    let spec = TiledTiffSpec::new(8, 8, (8, 8), 1).rgb().tag(284, 2);
    let file = spec.write(&planes);
    let reader = spec.reader(&file, Compression::None);
    let req = request(0, 0);

    let location = tile_location(&reader, &req);
    let units = stored_tile(&location).units();
    assert_eq!(units.len(), 3);
    for (unit, plane) in units.iter().zip(&planes) {
        assert_eq!(
            unit.codec().planar_configuration(),
            PlanarConfiguration::Planar
        );
        assert_eq!(unit.tile_region(), PixelRect::new(0, 0, 8, 8));
        assert_eq!(&assemble_unit(&reader, unit), plane);
    }

    let raw = reader.read_raw_compressed_tile(&req).unwrap();
    assert_eq!(raw.compression(), Compression::None);
    assert_eq!((raw.width(), raw.height()), (8, 8));
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    assert_eq!(raw.data(), [0, 40, 80].repeat(64).as_slice());
    assert!(reader.tile_encoded_upper_bound(&req).unwrap() >= raw.data().len() as u64);
}

#[test]
fn planar_predictor_tiles_undo_the_predictor_per_plane() {
    let planes: Vec<Vec<u8>> = (0..3u8).map(|plane| gray_ramp(8, 8, plane * 50)).collect();
    let differenced: Vec<Vec<u8>> = planes
        .iter()
        .map(|plane| deflate(&horizontal_difference(plane, 8)))
        .collect();
    let spec = TiledTiffSpec::new(8, 8, (8, 8), 8)
        .rgb()
        .tag(284, 2)
        .tag(317, 2);
    let file = spec.write(&differenced);
    let reader = spec.reader(&file, Compression::Deflate);

    let raw = reader.read_raw_compressed_tile(&request(0, 0)).unwrap();
    let interleaved: Vec<u8> = (0..64)
        .flat_map(|pixel| planes.iter().map(move |plane| plane[pixel]))
        .collect();
    assert_eq!(raw.data(), interleaved.as_slice());

    // Floating-point differencing has no sample decoder here.
    let spec = TiledTiffSpec::new(8, 8, (8, 8), 8)
        .rgb()
        .tag(284, 2)
        .tag(317, 3);
    let file = spec.write(&differenced);
    let reader = spec.reader(&file, Compression::Deflate);
    let err = reader.read_raw_compressed_tile(&request(0, 0)).unwrap_err();
    assert!(
        err.to_string().contains("horizontal differencing"),
        "unexpected error: {err}"
    );
}

#[test]
fn jpegxr_tiles_locate_complete_streams() {
    let encoded = include_bytes!("../../../../../tests/fixtures/jxr/rgb.jxr").to_vec();
    let reader = build_tiled_encoded_reader(
        19,
        16,
        16,
        16,
        &[encoded.clone(), encoded.clone()],
        Compression::JpegXr,
        22610,
        3,
        2,
    );

    for col in 0..2 {
        let (unit, raw) = assert_location_round_trip(&reader, &request(col, 0));
        assert_eq!(unit.framing(), StoredFraming::Standalone);
        assert_eq!(raw.compression(), Compression::JpegXr);
        assert_eq!(raw.data(), encoded.as_slice());
        assert_eq!(unit.stored_size(), (16, 16));
    }
    let edge = tile_location(&reader, &request(1, 0));
    assert_eq!(
        single_unit(&edge).source_region(),
        PixelRect::new(0, 0, 3, 16)
    );
}

#[test]
fn jp2k_tiles_locate_their_codestream() {
    use EncodedTilePhotometricInterpretation::{Rgb, YbrFull422};
    let rgb = include_bytes!("../../../../../tests/fixtures/jp2k/rgb_nomct.j2k").to_vec();
    let ycbcr = include_bytes!("../../../../../tests/fixtures/jp2k/ycbcr_420.j2k").to_vec();

    // The compression code decides the color, whatever the RGB Photometric tag says.
    for (codestream, compression, compression_tag, expected) in [
        (rgb, Compression::Jp2kRgb, 33004, Rgb),
        (ycbcr, Compression::Jp2kYcbcr, 33003, YbrFull422),
    ] {
        let (width, height) = j2k::J2kDecoder::inspect(&codestream).unwrap().dimensions;
        let reader = build_tiled_encoded_reader(
            width,
            height,
            width,
            height,
            std::slice::from_ref(&codestream),
            compression,
            compression_tag,
            3,
            2,
        );

        let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
        assert_eq!(unit.framing(), StoredFraming::Standalone);
        assert_eq!(unit.codec().photometric_interpretation(), expected);
        assert_eq!(raw.photometric_interpretation(), expected);
        assert_eq!(raw.data(), codestream.as_slice());
    }
}

#[test]
fn malformed_tile_ranges_fail_without_panicking() {
    let tile = deflate(&gray_ramp(8, 8, 5));
    for byte_counts in [vec![u32::MAX], vec![tile.len() as u32 + 4096]] {
        let mut spec = TiledTiffSpec::new(8, 8, (8, 8), 8);
        spec.byte_counts = Some(byte_counts);
        let file = spec.write(std::slice::from_ref(&tile));
        let reader = spec.reader(&file, Compression::Deflate);

        let err = reader.tile_location(&request(0, 0)).unwrap_err();
        assert!(
            err.to_string().contains("exceeds"),
            "unexpected error: {err}"
        );
    }

    let spec = TiledTiffSpec::new(8, 8, (8, 8), 8);
    let file = spec.write(std::slice::from_ref(&tile));
    let mut reader = spec.reader(&file, Compression::Deflate);
    reader.layout.dataset.scenes[0].series[0].levels[0].dimensions = (16, 8);
    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Regular {
        tile_width: 8,
        tile_height: 8,
        tiles_across: 2,
        tiles_down: 1,
    };
    let err = reader.tile_location(&request(1, 0)).unwrap_err();
    assert!(
        err.to_string().contains("out of range"),
        "unexpected error: {err}"
    );
}

#[test]
fn synthetic_levels_are_not_addressable() {
    let mut reader = build_tiled_jpeg_reader(8, 8, 8, 8, &[encode_solid_rgb_jpeg(8, 8, [1, 2, 3])]);
    reader.layout.tile_sources.insert(
        tile_source_key(0),
        TileSource::SyntheticDownsample {
            base_level: 0,
            factor: 2,
        },
    );

    assert_eq!(
        tile_location(&reader, &request(0, 0)),
        TileLocation::NotAddressable(NotAddressableReason::SyntheticLevel {
            base_level: LevelIdx::new(0),
            factor: 2,
        })
    );
    let err = reader.read_raw_compressed_tile(&request(0, 0)).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("synthesized") && message.contains("tile_location"),
        "unexpected error: {message}"
    );
}

#[test]
fn level_tile_locations_list_every_grid_cell_of_a_slide() {
    let tiles = [
        encode_solid_rgb_jpeg(8, 8, [200, 10, 10]),
        Vec::new(),
        encode_solid_rgb_jpeg(8, 8, [10, 200, 10]),
        encode_solid_rgb_jpeg(8, 8, [10, 10, 200]),
    ];
    let file = build_tiled_encoded_tiff(16, 16, 8, 8, &tiles, 7, 3, 6);
    let slide = crate::Slide::open(file.path()).unwrap();

    let level = slide
        .level_tile_locations(0usize, 0usize, 0u32, PlaneSelection::default())
        .unwrap();
    assert_eq!((level.tile_width, level.tile_height), (8, 8));
    assert_eq!((level.tiles_across, level.tiles_down), (2, 2));
    let cells: Vec<(i64, i64)> = level
        .tiles
        .iter()
        .map(|tile| (tile.col, tile.row))
        .collect();
    assert_eq!(cells, [(0, 0), (1, 0), (0, 1), (1, 1)]);
    assert_eq!(level.tiles[1].location, TileLocation::Absent);

    let file_bytes = std::fs::read(file.path()).unwrap();
    for (entry, tile) in level.tiles.iter().zip(&tiles) {
        let TileLocation::Stored(stored) = &entry.location else {
            continue;
        };
        let unit = stored.single_unit().unwrap();
        assert_eq!(unit.path(), file.path());
        let segments: Vec<&[u8]> = unit
            .segments()
            .iter()
            .map(|segment| {
                &file_bytes[segment.offset as usize..(segment.offset + segment.length) as usize]
            })
            .collect();
        let assembled = unit.assemble(segments).unwrap();
        assert_eq!(&assembled, tile);
        let req = TileRequest::new(0usize, 0usize, 0u32, entry.col, entry.row);
        assert_eq!(slide.read_raw_compressed_tile(&req).unwrap().data(), tile);
        assert_eq!(slide.tile_location(&req).unwrap(), entry.location);
    }
}

#[test]
fn ventana_subtile_locations_select_the_stored_tile_share() {
    let stored = [
        encode_solid_rgb_jpeg(8, 8, [200, 10, 10]),
        encode_solid_rgb_jpeg(8, 8, [10, 200, 10]),
    ];
    let mut reader = build_tiled_jpeg_reader(16, 8, 8, 8, &stored);
    let ifd_id = reader.container.top_ifds()[0];
    reader.layout.tile_sources.insert(
        tile_source_key(0),
        TileSource::TiledIfdSubtiles {
            ifd_id,
            jpeg_tables: None,
            compression: Compression::Jpeg,
            subtiles_per_tile: 2,
        },
    );
    let mut tiles: HashMap<(i64, i64), TileEntry> = (0..4)
        .flat_map(|col| (0..2).map(move |row| ((col, row), TileEntry::new((0.0, 0.0), (4, 4)))))
        .collect();
    tiles.insert(
        (5, 0),
        TileEntry::new((0.0, 0.0), (4, 4)).with_extent((3.5, 3.5)),
    );
    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Irregular {
        tile_advance: (4.0, 4.0),
        extra_tiles: (0, 0, 0, 0),
        tiles,
    };

    let location = tile_location(&reader, &request(3, 1));
    let unit = single_unit(&location);
    assert_eq!(stored_tile(&location).tile_size(), (4, 4));
    assert_eq!(unit.source_region(), PixelRect::new(4, 4, 4, 4));
    assert_eq!(unit.tile_region(), PixelRect::new(0, 0, 4, 4));
    assert_eq!(unit.stored_size(), (8, 8));
    assert_eq!(assemble_unit(&reader, unit), stored[1]);

    assert_eq!(
        tile_location(&reader, &request(5, 0)),
        TileLocation::NotAddressable(NotAddressableReason::Resampled)
    );
}

/// A 300 x 4 Deflate grayscale TIFF in two 2-row strips.
fn stripped_level_fixture() -> (NamedTempFile, Vec<Vec<u8>>) {
    let rows: Vec<Vec<u8>> = (0..2u8)
        .map(|strip| {
            (0..600u32)
                .map(|index| (index as u8).wrapping_add(strip * 70))
                .collect()
        })
        .collect();
    let strips: Vec<Vec<u8>> = rows.iter().map(|raw| deflate(raw)).collect();
    (build_multi_stripped_tiff(300, 4, 2, &strips, 8, 1, 1), rows)
}

#[test]
fn stripped_level_locations_list_each_strip_a_tile_covers() {
    let (file, rows) = stripped_level_fixture();
    let slide = crate::Slide::open(file.path()).unwrap();
    let reader = slide.source();

    for (col, x, width) in [(0, 0, 256), (1, 256, 44)] {
        let req = request(col, 0);
        let location = reader.tile_location(&req).unwrap();
        let stored = stored_tile(&location);
        assert_eq!(stored.tile_size(), (width, 4));
        assert_eq!(stored.units().len(), 2);
        for (strip, unit) in stored.units().iter().enumerate() {
            assert_eq!(unit.framing(), StoredFraming::BarePayload);
            assert_eq!(unit.stored_size(), (300, 2));
            assert_eq!(unit.source_region(), PixelRect::new(x, 0, width, 2));
            assert_eq!(
                unit.tile_region(),
                PixelRect::new(0, 2 * strip as u32, width, 2)
            );
            let bytes = std::fs::read(file.path()).unwrap();
            let segment = unit.segments()[0];
            let stream = unit
                .assemble([
                    &bytes[segment.offset as usize..(segment.offset + segment.length) as usize]
                ])
                .unwrap();
            assert_eq!(inflate(&stream), rows[strip]);
        }

        let raw = slide.read_raw_compressed_tile(&req).unwrap();
        assert_eq!(raw.compression(), Compression::None);
        assert_eq!((raw.width(), raw.height()), (width, 4));
        let tile = slide.read_tile(&req).unwrap();
        assert_eq!(tile.data.as_u8(), Some(raw.data()));
    }
}

#[test]
fn stripped_level_tiles_outside_the_level_fail_instead_of_wrapping() {
    let (file, _) = stripped_level_fixture();
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    let source = stripped_level_source(&container, ifd_id, Compression::Deflate, None, 2);
    let layout = single_series_layout(
        DatasetId::new(53),
        vec![regular_level(300, 4, 256, 256)],
        HashMap::from([(tile_source_key(0), source)]),
    );
    let mut reader = TiffPixelReader::new(container, layout);
    let assert_rejected = |reader: &TiffPixelReader, (col, row): (i64, i64), expected: &str| {
        let req = request(col, row);
        for err in [
            reader.read_tile_cpu(&req).unwrap_err(),
            reader.tile_location(&req).unwrap_err(),
            reader.read_raw_compressed_tile(&req).unwrap_err(),
        ] {
            assert!(
                matches!(err, WsiError::TileRead { col: c, row: r, .. } if (c, r) == (col, row)),
                "unexpected error: {err}"
            );
            assert!(
                err.to_string().contains(expected),
                "unexpected error: {err}"
            );
        }
    };

    for coordinates in [(1 << 32, 0), (0, 1 << 32), (2, 0), (-1, 0)] {
        assert_rejected(&reader, coordinates, "out of range (2x1)");
    }

    // A declared grid can be larger than the level it tiles.
    reader.layout.dataset.scenes[0].series[0].levels[0].tile_layout = TileLayout::Regular {
        tile_width: 256,
        tile_height: 256,
        tiles_across: 3,
        tiles_down: 1,
    };
    assert_rejected(&reader, (2, 0), "outside the 300x4 level");
}

#[test]
fn rgb_tagged_subsampled_jpeg_locations_follow_the_tile_color_markers() {
    let image = image::RgbImage::from_fn(16, 16, |x, y| image::Rgb([x as u8 * 9, y as u8 * 9, 90]));
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new(&mut jpeg, 90);
    encoder.set_sampling_factor(JpegSamplingFactor::R_4_2_0);
    encoder
        .encode(image.as_raw(), 16, 16, JpegColorType::Rgb)
        .unwrap();
    let reader = build_tiled_encoded_reader(
        16,
        16,
        16,
        16,
        std::slice::from_ref(&jpeg),
        Compression::Jpeg,
        7,
        3,
        2,
    );

    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
    assert_eq!(
        unit.codec().photometric_interpretation(),
        raw.photometric_interpretation()
    );
}

fn jpeg_tile(seed: u8, sampling: JpegSamplingFactor) -> Vec<u8> {
    let image = image::RgbImage::from_fn(16, 16, |x, y| {
        image::Rgb([x as u8 * 9, y as u8 * 9, seed.wrapping_add((x + y) as u8)])
    });
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new(&mut jpeg, 90);
    encoder.set_sampling_factor(sampling);
    encoder
        .encode(image.as_raw(), 16, 16, JpegColorType::Rgb)
        .unwrap();
    jpeg
}

/// Adobe APP14 with transform 0, which marks untransformed samples.
pub(super) const ADOBE_RGB: [u8; 16] = [
    0xFF, 0xEE, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 0,
];

pub(super) fn with_leading_segment(jpeg: &[u8], segment: &[u8]) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(segment);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn max_length_app_segment(marker: u8) -> Vec<u8> {
    let mut segment = vec![0xFF, marker, 0xFF, 0xFF];
    segment.resize(2 + 0xFFFF, 0);
    segment
}

#[test]
fn rgb_tagged_jpeg_tiles_each_follow_their_own_color_markers() {
    use EncodedTilePhotometricInterpretation::{Rgb, YbrFull422};
    let adobe_ycbcr = [
        0xFF, 0xEE, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 1,
    ];
    let tiles = [
        (jpeg_tile(10, JpegSamplingFactor::R_4_2_0), YbrFull422),
        (jpeg_tile(20, JpegSamplingFactor::R_4_4_4), Rgb),
        (
            with_leading_segment(&jpeg_tile(30, JpegSamplingFactor::R_4_4_4), &adobe_ycbcr),
            YbrFull422,
        ),
        // A first tile's interpretation is not reused for later tiles.
        (jpeg_tile(40, JpegSamplingFactor::R_4_4_4), Rgb),
    ];
    let stored: Vec<Vec<u8>> = tiles.iter().map(|(jpeg, _)| jpeg.clone()).collect();
    let reader = build_tiled_encoded_reader(64, 16, 16, 16, &stored, Compression::Jpeg, 7, 3, 2);

    for (col, (_, expected)) in tiles.iter().enumerate() {
        let (unit, raw) = assert_location_round_trip(&reader, &request(col as i64, 0));
        assert_eq!(
            unit.codec().photometric_interpretation(),
            *expected,
            "tile {col} location"
        );
        assert_eq!(
            raw.photometric_interpretation(),
            *expected,
            "tile {col} raw"
        );
    }
}

#[test]
fn raw_jpeg_tiles_follow_an_adobe_marker_only_in_the_shared_tables() {
    let (tile, tables) = split_test_jpeg_tables(&jpeg_tile(80, JpegSamplingFactor::R_4_4_4));
    let tables = with_leading_segment(&tables, &ADOBE_RGB);
    let reader = build_tiled_jpeg_reader_with_tables(16, 16, 16, 16, &[tile], tables);

    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    let expected = EncodedTilePhotometricInterpretation::Rgb;
    assert_eq!(unit.codec().photometric_interpretation(), expected);
    assert_eq!(raw.photometric_interpretation(), expected, "raw tile");
}

#[test]
fn raw_philips_grayscale_jpeg_tiles_ignore_an_adobe_marker() {
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg, 90)
        .encode(&gray_ramp(8, 8, 5), 8, 8, JpegColorType::Luma)
        .unwrap();
    let tile = with_leading_segment(&jpeg, &ADOBE_RGB);
    let mut reader = build_tiled_encoded_reader(8, 8, 8, 8, &[tile], Compression::Jpeg, 7, 1, 1);
    reader
        .layout
        .dataset
        .properties
        .insert("openslide.vendor", "philips");

    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    let expected = EncodedTilePhotometricInterpretation::Monochrome2;
    assert_eq!(raw.samples_per_pixel(), 1);
    assert_eq!(unit.codec().photometric_interpretation(), expected);
    assert_eq!(raw.photometric_interpretation(), expected, "raw tile");
}

#[test]
fn jpeg_color_markers_after_a_max_length_app_segment_still_decide() {
    // Two 64 KiB APP segments put the SOF past any fixed header window.
    let padding = [max_length_app_segment(0xE1), max_length_app_segment(0xE2)].concat();
    let tile = with_leading_segment(&jpeg_tile(50, JpegSamplingFactor::R_4_2_0), &padding);
    let reader = build_tiled_encoded_reader(
        16,
        16,
        16,
        16,
        std::slice::from_ref(&tile),
        Compression::Jpeg,
        7,
        3,
        2,
    );

    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(
        unit.codec().photometric_interpretation(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
    assert_eq!(
        raw.photometric_interpretation(),
        unit.codec().photometric_interpretation()
    );
}

#[test]
fn jpeg_tiles_whose_color_markers_are_out_of_reach_fail_their_location() {
    // The APP segment states more bytes than the tile holds, so its SOF
    // cannot be reached.
    let jpeg = jpeg_tile(60, JpegSamplingFactor::R_4_4_4);
    let mut truncated = with_leading_segment(&jpeg, &[0xFF, 0xE1, 0xFF, 0xFF]);
    truncated.truncate(jpeg.len());
    let tiles = [jpeg_tile(70, JpegSamplingFactor::R_4_4_4), truncated];

    let reader = build_tiled_encoded_reader(32, 16, 16, 16, &tiles, Compression::Jpeg, 7, 3, 2);
    assert_eq!(
        single_unit(&tile_location(&reader, &request(0, 0)))
            .codec()
            .photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
    );
    let err = reader.tile_location(&request(1, 0)).unwrap_err();
    assert!(
        err.to_string().contains("color markers cannot be read"),
        "unexpected error: {err}"
    );

    // A YCbCr tag decides every tile's color, so no tile is read.
    let reader = build_tiled_encoded_reader(32, 16, 16, 16, &tiles, Compression::Jpeg, 7, 3, 6);
    assert_eq!(
        single_unit(&tile_location(&reader, &request(1, 0)))
            .codec()
            .photometric_interpretation(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
}

#[test]
fn unsubsampled_ycbcr_payloads_pass_through_and_subsampled_ones_are_refused() {
    let samples: Vec<u8> = (0..8 * 8 * 3).map(|value| value as u8).collect();
    let ycbcr = |spec: TiledTiffSpec| {
        let mut spec = spec;
        spec.samples = 3;
        spec.photometric = 6;
        spec
    };
    let mut unsubsampled = ycbcr(TiledTiffSpec::new(8, 8, (8, 8), 1));
    unsubsampled.extra_tags.push((530, 3, 2, [1, 0, 1, 0]));
    let file = unsubsampled.write(std::slice::from_ref(&samples));
    let reader = unsubsampled.reader(&file, Compression::None);
    let (unit, raw) = assert_location_round_trip(&reader, &request(0, 0));
    assert_eq!(unit.codec().chroma_subsampling(), Some((1, 1)));
    assert_eq!(raw.compression(), Compression::None);
    assert_eq!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::YbrFull422
    );
    assert_eq!(raw.data(), samples.as_slice());

    // Without the tag TIFF packs YCbCr samples 2x2 subsampled.
    let subsampled = ycbcr(TiledTiffSpec::new(8, 8, (8, 8), 1));
    let file = subsampled.write(std::slice::from_ref(&samples));
    let reader = subsampled.reader(&file, Compression::None);
    let location = tile_location(&reader, &request(0, 0));
    assert_eq!(
        single_unit(&location).codec().chroma_subsampling(),
        Some((2, 2))
    );
    let err = reader.read_raw_compressed_tile(&request(0, 0)).unwrap_err();
    assert!(
        err.to_string().contains("subsampled"),
        "unexpected error: {err}"
    );
}

#[test]
fn whole_bare_strips_pass_through_as_stored() {
    let rows: Vec<Vec<u8>> = (0..2u8)
        .map(|strip| {
            (0..200 * 16u32)
                .map(|index| (index as u8) ^ (strip * 99))
                .collect()
        })
        .collect();
    let strips: Vec<Vec<u8>> = rows.iter().map(|raw| deflate(raw)).collect();
    let file = build_multi_stripped_tiff(200, 32, 16, &strips, 8, 1, 1);
    let container = Arc::new(TiffContainer::open(file.path()).unwrap());
    let ifd_id = container.top_ifds()[0];
    let layout = single_series_layout(
        DatasetId::new(52),
        vec![regular_level(200, 32, 200, 16)],
        HashMap::from([(
            tile_source_key(0),
            stripped_level_source(&container, ifd_id, Compression::Deflate, None, 16),
        )]),
    );
    let reader = TiffPixelReader::new(container, layout);

    let (_, raw) = assert_location_round_trip(&reader, &request(0, 1));
    assert_eq!(raw.compression(), Compression::Deflate);
    assert_eq!((raw.width(), raw.height()), (200, 16));
    assert_eq!(raw.data(), strips[1].as_slice());
    assert_eq!(inflate(raw.data()), rows[1]);
}

#[test]
fn decoded_raw_fallback_admission_covers_the_physical_stored_tile() {
    let stored = gray_ramp(64, 64, 9);
    let differenced = horizontal_difference(&stored, 64);
    let spec = TiledTiffSpec::new(1, 1, (64, 64), 8).tag(317, 2);
    let file = spec.write(&[deflate(&differenced)]);
    let reader = spec.reader(&file, Compression::Deflate);
    let req = request(0, 0);

    let raw = reader.read_raw_compressed_tile(&req).unwrap();
    assert_eq!(raw.data(), &stored[..1]);
    assert!(
        reader.tile_encoded_upper_bound(&req).unwrap() >= 2 * 64 * 64,
        "admission must cover the inflated stored tile and its sample copy"
    );
}
