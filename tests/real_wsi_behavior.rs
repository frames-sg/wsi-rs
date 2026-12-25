use std::collections::HashSet;
use std::path::{Path, PathBuf};

use wsi_rs::{
    Compression, CpuTile, EncodedTilePhotometricInterpretation, FormatRegistry, PlaneSelection,
    RegionRequest, Slide, StoredFraming, TileLayout, TileLocation, TileRequest,
};

mod support;

#[derive(Clone, Copy, Debug)]
struct RegularLevel {
    index: u32,
    tile_width: u32,
    tile_height: u32,
    tiles_across: u64,
    tiles_down: u64,
}

fn require_corpus_slide(alias: &str) -> PathBuf {
    match support::corpus::find_slide_by_alias(alias) {
        Some(path) => path,
        None => {
            eprintln!(
                "[real_wsi] corpus slide '{alias}' not found; run scripts/parity-corpus-fetch.sh or set WSI_RS_PARITY_CORPUS_CACHE"
            );
            panic!("corpus slide missing: {alias}");
        }
    }
}

fn aperio_jpeg_slide() -> PathBuf {
    require_corpus_slide("svs-001")
}

fn aperio_jp2k_slide() -> PathBuf {
    require_corpus_slide("svs-jp2k-001")
}

fn hamamatsu1_ndpi_slide() -> PathBuf {
    std::env::var_os("WSI_RS_HAMAMATSU1_NDPI_PATH")
        .or_else(|| std::env::var_os("WSI_RS_NDPI_WRAPPED_FIXTURE"))
        .map(PathBuf::from)
        .or_else(|| {
            support::corpus::local_testdata_candidates(Path::new(
                "downloads/openslide-testdata/Hamamatsu/Hamamatsu-1.ndpi",
            ))
            .into_iter()
            .find(|path| path.exists())
        })
        .expect("set WSI_RS_NDPI_WRAPPED_FIXTURE to Hamamatsu-1.ndpi")
}

fn open_with_large_cache(path: &Path) -> Slide {
    let registry = FormatRegistry::builtin();
    Slide::open_with_cache_bytes(path, &registry, 128 * 1024 * 1024).expect("open real WSI fixture")
}

fn regular_level_with_min_tiles(handle: &Slide, min_across: u64, min_down: u64) -> RegularLevel {
    let levels = &handle.dataset().scenes[0].series[0].levels;
    for (index, level) in levels.iter().enumerate() {
        if let TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } = &level.tile_layout
        {
            if *tiles_across >= min_across && *tiles_down >= min_down {
                return RegularLevel {
                    index: index as u32,
                    tile_width: *tile_width,
                    tile_height: *tile_height,
                    tiles_across: *tiles_across,
                    tiles_down: *tiles_down,
                };
            }
        }
    }
    panic!("no regular level has at least {min_across}x{min_down} tiles");
}

fn tile_requests(
    level: RegularLevel,
    start_col: i64,
    start_row: i64,
    cols: i64,
    rows: i64,
) -> Vec<TileRequest> {
    let mut reqs = Vec::with_capacity((cols * rows) as usize);
    for row in start_row..start_row + rows {
        for col in start_col..start_col + cols {
            reqs.push(TileRequest::new(0usize, 0usize, level.index, col, row));
        }
    }
    reqs
}

fn assert_same_buffers(lhs: &CpuTile, rhs: &CpuTile) {
    assert_eq!(lhs.width(), rhs.width());
    assert_eq!(lhs.height(), rhs.height());
    assert_eq!(lhs.channels(), rhs.channels());
    assert_eq!(lhs.color_space(), rhs.color_space());
    assert_eq!(lhs.layout(), rhs.layout());
    assert_eq!(lhs.data().as_u8(), rhs.data().as_u8());
}

fn assert_batch_matches_sequential(handle: &Slide, cols: i64, rows: i64) {
    let level = regular_level_with_min_tiles(handle, cols as u64, rows as u64);
    let reqs = tile_requests(level, 0, 0, cols, rows);
    let batched = handle
        .source()
        .read_tiles_cpu(&reqs)
        .expect("batched read_tiles");
    let sequential = reqs
        .iter()
        .map(|req| handle.source().read_tile_cpu(req))
        .collect::<Result<Vec<_>, _>>()
        .expect("sequential read_tile");

    assert_eq!(batched.len(), sequential.len());
    for (batched, sequential) in batched.iter().zip(sequential.iter()) {
        assert_same_buffers(batched, sequential);
    }
}

fn tile_request(level: u32, col: i64, row: i64) -> TileRequest {
    TileRequest::new(0usize, 0usize, level, col, row)
}

fn region_hits(handle: &Slide, req: &RegionRequest) -> HashSet<(i64, i64)> {
    let level = &handle.dataset().scenes[0].series[0].levels[req.level.get() as usize];
    level
        .tile_layout
        .tiles_for_region(
            req.origin_px.0,
            req.origin_px.1,
            req.size_px.0,
            req.size_px.1,
        )
        .into_iter()
        .map(|hit| (hit.col, hit.row))
        .collect()
}

#[test]
#[ignore = "requires public parity corpus; run after scripts/parity-corpus-fetch.sh"]
fn aperio_jpeg_distinct_tile_batch_matches_sequential_tile_reads() {
    let handle = Slide::open(aperio_jpeg_slide()).expect("open Aperio JPEG slide");
    assert_batch_matches_sequential(&handle, 8, 8);
}

#[test]
#[ignore = "requires public parity corpus; run after scripts/parity-corpus-fetch.sh"]
fn aperio_jpeg_viewport_pan_populates_and_reuses_distinct_tile_cache_entries() {
    let handle = open_with_large_cache(&aperio_jpeg_slide());
    let level = regular_level_with_min_tiles(&handle, 10, 8);

    let first = support::region_request(
        0,
        0,
        level.index,
        PlaneSelection::default(),
        0,
        0,
        level.tile_width * 8,
        level.tile_height * 8,
    );
    let mut second = first.clone();
    second.origin_px = (i64::from(level.tile_width) * 2, first.origin_px.1);

    let first_hits = region_hits(&handle, &first);
    assert_eq!(first_hits.len(), 64);
    let first_image = handle.read_region(&first).expect("read first viewport");
    assert_eq!(
        (first_image.width(), first_image.height()),
        (first.size_px.0, first.size_px.1)
    );

    for &(col, row) in &first_hits {
        let req = tile_request(level.index, col, row);
        assert!(
            handle.cached_tile_present(&req),
            "missing cached tile {col},{row}"
        );
    }

    let second_hits = region_hits(&handle, &second);
    assert_eq!(second_hits.len(), 64);
    let overlap = first_hits.intersection(&second_hits).count();
    assert_eq!(overlap, 48);

    let second_image = handle.read_region(&second).expect("read panned viewport");
    assert_eq!(
        (second_image.width(), second_image.height()),
        (second.size_px.0, second.size_px.1)
    );
    for &(col, row) in &second_hits {
        let req = tile_request(level.index, col, row);
        assert!(
            handle.cached_tile_present(&req),
            "missing panned cached tile {col},{row}"
        );
    }
}

#[test]
#[ignore = "requires WSI_RS_NDPI_WRAPPED_FIXTURE; see cargo xtask conformance-test"]
fn hamamatsu1_ndpi_tile_read_does_not_fail_on_file_absolute_mcu_starts() {
    let handle = Slide::open(hamamatsu1_ndpi_slide()).expect("open Hamamatsu-1 NDPI");
    let tile = handle
        .read_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0))
        .expect("read Hamamatsu-1 NDPI tile without MCU segment bounds failure");
    assert!(tile.width() > 0);
    assert!(tile.height() > 0);
}

#[test]
#[ignore = "requires public parity corpus; run after scripts/parity-corpus-fetch.sh"]
fn aperio_jp2k_distinct_tile_batch_matches_sequential_tile_reads() {
    let handle = Slide::open(aperio_jp2k_slide()).expect("open Aperio JP2K slide");
    assert_batch_matches_sequential(&handle, 4, 4);
}

#[test]
#[ignore = "requires public parity corpus; run after scripts/parity-corpus-fetch.sh"]
fn aperio_jp2k_exposes_raw_compressed_codestream_tile() {
    let handle = Slide::open(aperio_jp2k_slide()).expect("open Aperio JP2K slide");
    let level = regular_level_with_min_tiles(&handle, 1, 1);

    let raw = handle
        .read_raw_compressed_tile(&tile_request(level.index, 0, 0))
        .expect("read raw compressed JP2K tile");

    assert!(matches!(
        raw.compression(),
        Compression::Jp2kRgb | Compression::Jp2kYcbcr
    ));
    assert_eq!(
        (raw.width(), raw.height()),
        (level.tile_width, level.tile_height)
    );
    assert_eq!(raw.bits_allocated(), 8);
    assert_eq!(raw.samples_per_pixel(), 3);
    assert!(matches!(
        raw.photometric_interpretation(),
        EncodedTilePhotometricInterpretation::Rgb
            | EncodedTilePhotometricInterpretation::YbrFull422
    ));
    assert!(raw.data().starts_with(&[0xFF, 0x4F]));
    assert!(raw.data().windows(2).any(|marker| marker == [0xFF, 0x51]));
}

fn assert_location_matches_raw_tile(handle: &Slide, req: &TileRequest) -> StoredFraming {
    let location = handle.tile_location(req).expect("tile location");
    let TileLocation::Stored(stored) = &location else {
        panic!("tile {req:?} should be stored, got {location:?}");
    };
    let unit = stored.single_unit().expect("one stored unit");
    let raw = handle.read_raw_compressed_tile(req).expect("raw tile");
    assert_eq!(
        support::assemble_from_file(unit),
        raw.data(),
        "location of {req:?} differs from the raw tile"
    );
    unit.framing()
}

#[test]
#[ignore = "requires public parity corpus; run after scripts/parity-corpus-fetch.sh"]
fn aperio_jpeg_tile_locations_assemble_to_raw_tiles() {
    let handle = Slide::open(aperio_jpeg_slide()).expect("open Aperio JPEG slide");
    let level = regular_level_with_min_tiles(&handle, 2, 2);
    let locations = handle
        .level_tile_locations(0usize, 0usize, level.index, PlaneSelection::default())
        .expect("level tile locations");
    assert_eq!(
        (locations.tiles_across, locations.tiles_down),
        (level.tiles_across, level.tiles_down)
    );
    for req in tile_requests(level, 0, 0, 2, 2) {
        let framing = assert_location_matches_raw_tile(&handle, &req);
        assert!(matches!(
            framing,
            StoredFraming::JpegTables | StoredFraming::Standalone
        ));
    }
}

#[test]
#[ignore = "requires WSI_RS_NDPI_WRAPPED_FIXTURE; see cargo xtask conformance-test"]
fn hamamatsu1_ndpi_restart_locations_assemble_to_raw_tiles() {
    let handle = Slide::open(hamamatsu1_ndpi_slide()).expect("open Hamamatsu-1 NDPI");
    for col in 0..3 {
        assert_eq!(
            assert_location_matches_raw_tile(&handle, &tile_request(0, col, 0)),
            StoredFraming::Prefixed
        );
    }
}
