type RecordedTileBatches = Arc<std::sync::Mutex<Vec<Vec<(i64, i64)>>>>;
use super::*;
use crate::test_support::{regular_rgb_dataset_for_test, RegularLevelForTest};

impl Slide {
    pub(crate) fn from_source_with_config(
        source: Box<dyn SlideReader>,
        cache_config: CacheConfig,
        limits: SlideLimits,
    ) -> Self {
        let managed: Box<dyn ManagedSlideReader> = Box::new(ConservativeManagedReader::new(
            source,
            limits.encoded_unit_bytes(),
        ));
        Self::from_managed_source_with_config(
            managed,
            cache_config,
            limits,
            DecodeExecutionOptions::default(),
        )
    }
}

fn cpu_only_slide(
    source: Box<dyn ManagedSlideReader>,
    cache_config: CacheConfig,
    limits: SlideLimits,
) -> Slide {
    Slide::from_managed_source_with_config(
        source,
        cache_config,
        limits,
        DecodeExecutionOptions::default().with_acceleration(crate::DecodeAcceleration::CpuOnly),
    )
}

fn batch_lengths(calls: &RecordedTileBatches) -> Vec<usize> {
    calls.lock().unwrap().iter().map(Vec::len).collect()
}

struct TinySource {
    dataset: Dataset,
}

impl TinySource {
    fn new() -> Self {
        Self {
            dataset: regular_rgb_dataset_for_test(
                DatasetId::new(77),
                "scene",
                "series",
                RegularLevelForTest {
                    dimensions: (1, 1),
                    tile_width: 1,
                    tile_height: 1,
                    tiles_across: 1,
                    tiles_down: 1,
                },
            ),
        }
    }
}

impl SlideReader for TinySource {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, _req: &TileRequest) -> Result<CpuTile, WsiError> {
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![10, 20, 30])
    }
}

struct TinyBackend;

impl FormatProbe for TinyBackend {
    fn probe(&self, _path: &Path) -> Result<ProbeResult, WsiError> {
        Ok(ProbeResult::detected("tiny", ProbeConfidence::Definite))
    }
}

impl DatasetReader for TinyBackend {
    fn open(&self, _path: &Path) -> Result<Box<dyn SlideReader>, WsiError> {
        Ok(Box::new(TinySource::new()))
    }
}

/// Codec pool dispatches made by re-reading an already cached pixel. Only the
/// region fast path of a custom reader makes one.
fn cached_region_dispatches(slide: &Slide) -> u64 {
    use crate::core::execution_telemetry::{test_count, Event};
    let region = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));
    let expected = slide.read_region(&region).unwrap();
    let before = test_count(Event::CpuPoolDispatches);
    let cached = slide.read_region(&region).unwrap();
    assert_eq!(cached.as_u8(), expected.as_u8());
    test_count(Event::CpuPoolDispatches) - before
}

#[test]
fn explicit_cache_opens_keep_builtin_bounds_and_fast_paths() {
    let codestream = include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.j2k");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rgb.j2k");
    std::fs::write(&path, codestream).unwrap();
    let encoded = codestream.len() as u64;
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let view = TileViewRequest::new(0usize, 0usize, 0u32, 0, 0, 16, 12);
    let region = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));

    let ordinary = Slide::open(&path).unwrap();
    let explicit =
        Slide::open_with_cache_bytes(&path, &FormatRegistry::builtin(), 1024 * 1024).unwrap();
    for (name, slide) in [("ordinary", &ordinary), ("explicit cache", &explicit)] {
        let source = slide.source.as_ref();
        let bounds = [
            source.tile_encoded_upper_bound(&tile),
            source.raw_tile_encoded_upper_bound(&tile),
            source.tile_batch_encoded_upper_bound(std::slice::from_ref(&tile)),
            source.display_tile_encoded_upper_bound(&view),
            source.region_fastpath_encoded_upper_bound(&region),
        ]
        .map(Result::unwrap);
        assert_eq!(bounds, [encoded; 5], "{name}");
        assert_eq!(cached_region_dispatches(slide), 0, "{name}");
    }
}

#[test]
fn explicit_cache_opens_keep_custom_readers_conservative() {
    let mut registry = FormatRegistry::new();
    registry.register(TinyBackend, TinyBackend);
    let slide = Slide::open_with_cache_bytes("custom.tiny", &registry, 4096).unwrap();
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);

    assert_eq!(
        slide.source.tile_encoded_upper_bound(&tile).unwrap(),
        SlideLimits::default().encoded_unit_bytes()
    );
    assert_eq!(cached_region_dispatches(&slide), 1);
}

#[test]
fn slide_cache_poison_recovery_keeps_public_inspection_and_conversion_working() {
    let slide = Arc::new(Slide::from_source(
        Box::new(TinySource::new()),
        Arc::new(TileCache::new(4096)),
    ));
    assert!(format!("{slide:?}").contains("dataset_id"));
    assert_eq!(
        slide.decode_execution_options(),
        DecodeExecutionOptions::default()
    );

    let poisoned = Arc::clone(&slide);
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.cache.write().unwrap();
        panic!("poison slide cache owner");
    })
    .join();

    let replacement = Arc::new(TileCache::new(8192));
    let detached = slide.replace_shared_tile_cache(Arc::clone(&replacement));
    assert!(!Arc::ptr_eq(&detached, &replacement));

    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    assert!(!slide.cached_tile_present(&tile));
    let view = TileViewRequest::new(0usize, 0usize, 0u32, 0, 0, 1, 1);
    assert!(matches!(
        slide.read_raw_compressed_display_tile(&view),
        Err(WsiError::Unsupported { .. })
    ));

    let region = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));
    let rgba = slide
        .read_region_rgba_windowed(&region, &DisplayWindow::new(0.0, 255.0).unwrap())
        .expect("windowed convenience conversion");
    assert_eq!(rgba.get_pixel(0, 0).0, [10, 20, 30, 255]);
}

#[test]
fn subpixel_region_rejects_offsets_outside_one_pixel() {
    let slide = Slide::from_source(Box::new(TinySource::new()), Arc::new(TileCache::new(4096)));
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));

    for offset in [(-0.1, 0.0), (1.0, 0.0), (0.0, f64::NAN)] {
        let err = slide
            .read_region_subpixel(&req, offset)
            .expect_err("invalid subpixel offset must fail");
        assert!(
            err.to_string()
                .contains("subpixel offset must be finite and in [0, 1)"),
            "unexpected error for {offset:?}: {err}"
        );
    }
}

#[test]
fn zero_subpixel_offset_preserves_integral_region_path() {
    let slide = Slide::from_source(Box::new(TinySource::new()), Arc::new(TileCache::new(4096)));
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));

    let integral = slide.read_region(&req).expect("integral region");
    let subpixel = slide
        .read_region_subpixel(&req, (0.0, 0.0))
        .expect("zero-offset region");

    assert_eq!(subpixel.data.as_u8(), integral.data.as_u8());
}

#[test]
fn fractional_region_preserves_filter_coverage_as_rgba() {
    let slide = Slide::from_source(Box::new(TinySource::new()), Arc::new(TileCache::new(4096)));
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));

    let tile = slide
        .read_region_subpixel(&req, (0.5, 0.5))
        .expect("fractional region");
    let pixel = tile.as_u8().expect("RGBA8 fractional region");

    assert_eq!(tile.color_space(), &ColorSpace::Rgba);
    assert_eq!(tile.channels(), 4);
    assert_eq!(pixel, &[8, 20, 28, 64]);
}

#[test]
fn tiny_nonzero_subpixel_offset_still_uses_fractional_composition() {
    let slide = Slide::from_source(Box::new(TinySource::new()), Arc::new(TileCache::new(4096)));
    let req = RegionRequest::new(0usize, 0usize, 0u32, (0, 0), (1, 1));

    let tile = slide
        .read_region_subpixel(&req, (f64::EPSILON, f64::EPSILON))
        .expect("tiny fractional region");

    assert_eq!(tile.color_space(), &ColorSpace::Rgba);
}

struct RegionBatchSource {
    dataset: Dataset,
    calls: RecordedTileBatches,
}

impl RegionBatchSource {
    fn new(
        id: DatasetId,
        tile_size: u32,
        tiles_per_side: u64,
        calls: &RecordedTileBatches,
    ) -> Self {
        let side = u64::from(tile_size) * tiles_per_side;
        Self {
            dataset: regular_rgb_dataset_for_test(
                id,
                "scene",
                "series",
                RegularLevelForTest {
                    dimensions: (side, side),
                    tile_width: tile_size,
                    tile_height: tile_size,
                    tiles_across: tiles_per_side,
                    tiles_down: tiles_per_side,
                },
            ),
            calls: calls.clone(),
        }
    }

    fn pixel_tile(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        let TileLayout::Regular {
            tile_width,
            tile_height,
            ..
        } = self.dataset.scenes[0].series[0].levels[req.level.get() as usize].tile_layout
        else {
            panic!("regular fixture")
        };
        CpuTile::from_u8_interleaved(
            tile_width,
            tile_height,
            3,
            ColorSpace::Rgb,
            [
                req.col as u8 * 40,
                req.row as u8 * 40,
                (123 + 2 * req.level.get() + req.plane.get().z) as u8,
            ]
            .repeat(tile_width as usize * tile_height as usize),
        )
    }
}

impl SlideReader for RegionBatchSource {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }
    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        self.calls.lock().unwrap().push(vec![(req.col, req.row)]);
        self.pixel_tile(req)
    }
    fn read_tiles_cpu(&self, reqs: &[TileRequest]) -> Result<Vec<CpuTile>, WsiError> {
        self.calls
            .lock()
            .unwrap()
            .push(reqs.iter().map(|r| (r.col, r.row)).collect());
        reqs.iter().map(|req| self.pixel_tile(req)).collect()
    }
}

#[test]
fn region_batches_preserve_pixels_and_fit_staging_and_encoded_bounds() {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    for encoded_bound in [0, 1] {
        for offset in [(0.0, 0.0), (0.25, 0.5)] {
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            let source = RegionBatchSource::new(DatasetId::new(90), 4, 4, &calls);
            let req = RegionRequest::new(0, 0, 0, (1, 1), (12, 12));
            let expected = if offset == (0.0, 0.0) {
                composite_region_from_source(&source, None, &req, 1024)
            } else {
                composition::RegionReadPlan::new(
                    source.dataset(),
                    &req,
                    Some((1.0 + offset.0, 1.0 + offset.1)),
                    1024,
                )
                .and_then(|plan| {
                    composition::composite_region_from_plan(&source, None, &req, plan, &[], None)
                })
            }
            .unwrap();
            let expected_order: Vec<_> = calls.lock().unwrap().iter().flatten().copied().collect();
            calls.lock().unwrap().clear();
            let slide = cpu_only_slide(
                Box::new(ConservativeManagedReader::new(
                    Box::new(source),
                    encoded_bound,
                )),
                CacheConfig::deterministic().with_shared_tile_bytes(0),
                SlideLimits::default(),
            );
            let actual = pool
                .install(|| {
                    crate::core::test_hooks::with_idle_cores(0, || {
                        slide.read_region_subpixel(&req, offset)
                    })
                })
                .unwrap();
            assert_eq!(actual.to_rgba().unwrap(), expected.to_rgba().unwrap());
            let lengths = batch_lengths(&calls);
            let calls = calls.lock().unwrap();
            if encoded_bound == 0 {
                assert_eq!(lengths, [2; 8], "two tiles plus codec work fit staging");
            } else {
                assert_eq!(
                    lengths, [1; 16],
                    "unknown concurrent inputs require singleton reads"
                );
            }
            assert_eq!(
                calls.iter().flatten().copied().collect::<Vec<_>>(),
                expected_order
            );
        }
    }
}

#[test]
fn a_complete_region_fitting_admission_keeps_one_batch_with_one_worker() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let source = RegionBatchSource::new(DatasetId::new(93), 4, 2, &calls);
    let req = RegionRequest::new(0, 0, 0, (0, 0), (8, 8));
    let expected = composite_region_from_source(&source, None, &req, 1024).unwrap();
    calls.lock().unwrap().clear();
    let slide = cpu_only_slide(
        Box::new(ConservativeManagedReader::new(Box::new(source), 0)),
        CacheConfig::deterministic().with_shared_tile_bytes(0),
        SlideLimits::default(),
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();
    let actual = pool.install(|| slide.read_region(&req)).unwrap();
    assert_eq!(actual.as_u8(), expected.as_u8());
    assert_eq!(batch_lengths(&calls), [4]);
}

impl ManagedSlideReader for RegionBatchSource {
    fn tile_encoded_upper_bound(&self, _: &TileRequest) -> Result<u64, WsiError> {
        Ok(0)
    }
    fn tile_batch_encoded_upper_bound(&self, _: &[TileRequest]) -> Result<u64, WsiError> {
        Ok(0)
    }
    fn region_fastpath_encoded_upper_bound(&self, _: &RegionRequest) -> Result<u64, WsiError> {
        Ok(1024)
    }
    fn display_tile_encoded_upper_bound(&self, _: &TileViewRequest) -> Result<u64, WsiError> {
        Ok(1024)
    }
    fn associated_encoded_upper_bound(&self, _: &str) -> Result<u64, WsiError> {
        Ok(0)
    }
}

#[test]
fn read_regions_batches_sparse_misses_once_and_preserves_request_order() {
    let calls = Arc::default();
    let source = RegionBatchSource::new(DatasetId::new(90), 4, 4, &calls);
    let slide = cpu_only_slide(
        Box::new(source),
        CacheConfig::deterministic().with_shared_tile_bytes(0),
        SlideLimits::default(),
    );
    let corner = RegionRequest::new(0, 0, 0, (12, 12), (4, 4));
    let requests = [
        corner.clone(),
        RegionRequest::new(0, 0, 0, (1, 0), (6, 4)),
        RegionRequest::new(0, 0, 0, (-1, 1), (5, 3)),
        corner,
    ];
    let expected = requests
        .each_ref()
        .map(|req| slide.read_region(req).unwrap());
    calls.lock().unwrap().clear();
    let check = |tiles: Vec<CpuTile>| {
        assert_eq!(tiles.len(), expected.len());
        for (tile, expected) in tiles.into_iter().zip(&expected) {
            assert_eq!(
                (tile.width(), tile.height()),
                (expected.width(), expected.height())
            );
            assert_eq!(tile.color_space(), expected.color_space());
            assert_eq!(tile.channels(), expected.channels());
            assert_eq!(tile.layout(), expected.layout());
            assert_eq!(tile.as_u8().unwrap(), expected.as_u8().unwrap());
        }
    };
    check(slide.read_regions(&requests).unwrap());
    assert_eq!(batch_lengths(&calls), [3]);

    slide.replace_shared_tile_cache(Arc::new(TileCache::new(4096)));
    slide.read_region(&requests[0]).unwrap();
    calls.lock().unwrap().clear();
    check(
        slide
            .read_regions_controlled(&requests, &crate::ReadControl::default())
            .unwrap(),
    );
    assert_eq!(batch_lengths(&calls), [2]);
    calls.lock().unwrap().clear();
    check(slide.read_regions(&requests).unwrap());
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn read_regions_distinguishes_levels_planes_and_uncovered_pixels() {
    let mut source = RegionBatchSource::new(DatasetId::new(90), 4, 4, &Arc::default());
    let series = &mut source.dataset.scenes[0].series[0];
    series.axes.z = 2;
    series.levels.push(Level::new(
        (8, 8),
        2.0,
        TileLayout::Regular {
            tile_width: 4,
            tile_height: 4,
            tiles_across: 2,
            tiles_down: 2,
        },
    ));
    let slide = cpu_only_slide(
        Box::new(source),
        CacheConfig::default(),
        SlideLimits::default(),
    );
    let base = RegionRequest::new(0, 0, 0, (0, 0), (1, 1));
    let tiles = slide
        .read_regions(&[
            base.clone().with_plane(PlaneSelection::new(1, 0, 0)),
            RegionRequest::new(0, 0, 0, (-1, -1), (1, 1)),
            RegionRequest::new(0, 0, 1, (0, 0), (1, 1)),
            base,
        ])
        .unwrap();
    let samples: Vec<_> = tiles.iter().map(|tile| tile.as_u8().unwrap()[2]).collect();
    assert_eq!(samples, [124, 0, 125, 123]);
}

#[test]
fn read_regions_validates_before_decoding_even_across_chunks() {
    let calls = Arc::default();
    let source = RegionBatchSource::new(DatasetId::new(90), 4, 4, &calls);
    let limits = SlideLimits::default()
        .with_batch_chunk_bytes(1)
        .unwrap()
        .with_region_pixels(16)
        .unwrap();
    let slide = cpu_only_slide(Box::new(source), CacheConfig::default(), limits);
    let requests = [12, 0, 4].map(|x| RegionRequest::new(0, 0, 0, (x, 0), (4, 4)));
    assert!(slide.read_regions(&[]).unwrap().is_empty());
    let control = crate::ReadControl::default();
    control.cancellation().cancel();
    assert!(matches!(
        slide.read_regions_controlled(&requests, &control),
        Err(WsiError::Cancelled)
    ));
    let invalid = requests[1].clone().with_plane(PlaneSelection::new(1, 0, 0));
    assert!(matches!(
        slide.read_regions(&[requests[0].clone(), invalid]),
        Err(WsiError::PlaneOutOfRange { .. })
    ));
    let oversized = RegionRequest::new(0, 0, 0, (0, 0), (5, 4));
    assert!(matches!(
        slide.read_regions(&[requests[0].clone(), oversized]),
        Err(WsiError::ResourceLimit { .. })
    ));
    assert!(calls.lock().unwrap().is_empty());

    let tiles = slide.read_regions(&requests).unwrap();
    let samples: Vec<_> = tiles.iter().map(|tile| tile.as_u8().unwrap()[0]).collect();
    assert_eq!(samples, [120, 0, 40]);
    assert_eq!(batch_lengths(&calls), [1; 3]);
}

/// Models DICOM levels, which know stored tile sizes only after loading an index.
struct LazilyIndexedSource {
    tiles: RegionBatchSource,
    prepared: RecordedTileBatches,
    indexed: std::sync::atomic::AtomicBool,
}

impl LazilyIndexedSource {
    const UNIT_BYTES: u64 = 1024;

    fn new(id: DatasetId, calls: &RecordedTileBatches, prepared: &RecordedTileBatches) -> Self {
        Self {
            tiles: RegionBatchSource::new(id, 4, 2, calls),
            prepared: prepared.clone(),
            indexed: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl SlideReader for LazilyIndexedSource {
    fn dataset(&self) -> &Dataset {
        self.tiles.dataset()
    }
    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        self.tiles.read_tile_cpu(req)
    }
    fn read_tiles_cpu(&self, reqs: &[TileRequest]) -> Result<Vec<CpuTile>, WsiError> {
        self.tiles.read_tiles_cpu(reqs)
    }
}

impl ManagedSlideReader for LazilyIndexedSource {
    fn prepare_tile_encoded_bounds(
        &self,
        reqs: &[TileRequest],
        _: Option<&crate::ReadControl>,
    ) -> Result<(), WsiError> {
        self.prepared
            .lock()
            .unwrap()
            .push(reqs.iter().map(|r| (r.col, r.row)).collect());
        self.indexed
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }
    fn tile_encoded_upper_bound(&self, _: &TileRequest) -> Result<u64, WsiError> {
        let indexed = self.indexed.load(std::sync::atomic::Ordering::Acquire);
        Ok(if indexed { 0 } else { Self::UNIT_BYTES })
    }
    fn tile_batch_encoded_upper_bound(&self, _: &[TileRequest]) -> Result<u64, WsiError> {
        Ok(0)
    }
    fn region_fastpath_encoded_upper_bound(&self, _: &RegionRequest) -> Result<u64, WsiError> {
        Ok(Self::UNIT_BYTES)
    }
    fn display_tile_encoded_upper_bound(&self, _: &TileViewRequest) -> Result<u64, WsiError> {
        Ok(Self::UNIT_BYTES)
    }
    fn associated_encoded_upper_bound(&self, _: &str) -> Result<u64, WsiError> {
        Ok(0)
    }
}

#[test]
fn a_first_region_read_loads_the_index_its_tile_bounds_need() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let source = LazilyIndexedSource::new(DatasetId::new(98), &calls, &prepared);
    let req = RegionRequest::new(0, 0, 0, (0, 0), (8, 8));
    let expected = composite_region_from_source(&source.tiles, None, &req, 1024).unwrap();
    calls.lock().unwrap().clear();
    let slide = cpu_only_slide(
        Box::new(source),
        CacheConfig::deterministic().with_shared_tile_bytes(0),
        SlideLimits::default(),
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap();

    let actual = pool
        .install(|| crate::core::test_hooks::with_idle_cores(0, || slide.read_region(&req)))
        .unwrap();

    assert_eq!(actual.as_u8(), expected.as_u8());
    // Unindexed, each of the four tiles would reserve the whole unit, exceed
    // the region's encoded allowance together, and be read alone.
    assert_eq!(batch_lengths(&calls), [4]);
    let mut prepared = prepared.lock().unwrap().clone();
    assert_eq!(prepared.len(), 1, "one preparation covers the whole plan");
    prepared[0].sort_unstable();
    assert_eq!(prepared[0], [(0, 0), (0, 1), (1, 0), (1, 1)]);
}

#[test]
fn a_region_already_in_the_tile_cache_loads_no_index() {
    let req = RegionRequest::new(0, 0, 0, (0, 0), (8, 8));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let open = |prepared: &RecordedTileBatches| {
        cpu_only_slide(
            Box::new(LazilyIndexedSource::new(
                DatasetId::new(99),
                &calls,
                prepared,
            )),
            CacheConfig::deterministic(),
            SlideLimits::default(),
        )
    };
    let first_prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let first = open(&first_prepared);
    let requests = [req.clone(), RegionRequest::new(0, 0, 0, (2, 2), (4, 4))];
    let expected = first.read_regions(&requests).unwrap();
    assert_eq!(batch_lengths(&first_prepared), [4]);
    assert_eq!(batch_lengths(&calls), [4]);

    let second_prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let second = open(&second_prepared);
    second.replace_shared_tile_cache(first.shared_tile_cache());
    calls.lock().unwrap().clear();

    let actual = second.read_region(&req).unwrap();

    assert_eq!(actual.as_u8(), expected[0].as_u8());
    let batch = second.read_regions(&requests).unwrap();
    assert_eq!(batch.len(), requests.len());
    for ((tile, cold), req) in batch.iter().zip(&expected).zip(&requests) {
        assert_eq!(tile.as_u8(), cold.as_u8());
        assert_eq!(tile.as_u8(), second.read_region(req).unwrap().as_u8());
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "every tile came from the shared cache"
    );
    assert!(
        second_prepared.lock().unwrap().is_empty(),
        "tiles that are not read need no index"
    );
}

#[test]
fn streamed_batches_do_not_repurpose_encoded_allowance_as_decoded_staging() {
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let source = RegionBatchSource::new(DatasetId::new(94), 4, 3, &calls);
    let slide = cpu_only_slide(
        Box::new(source),
        CacheConfig::deterministic().with_shared_tile_bytes(0),
        SlideLimits::default(),
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(8)
        .build()
        .unwrap();
    let tile = pool
        .install(|| {
            crate::core::test_hooks::with_idle_cores(0, || {
                slide.read_region(&RegionRequest::new(0, 0, 0, (1, 1), (8, 8)))
            })
        })
        .unwrap();
    assert_eq!((tile.width(), tile.height()), (8, 8));
    assert_eq!(batch_lengths(&calls), [1; 9]);
}

#[test]
fn streamed_regions_bound_codec_staging_without_changing_pixels() {
    for size in [512, 1024] {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let source = RegionBatchSource::new(DatasetId::new(95), 256, 6, &calls);
        let req = RegionRequest::new(0, 0, 0, (1, 1), (size, size));
        let expected = composite_region_from_source(&source, None, &req, 2 * 1024 * 1024).unwrap();
        calls.lock().unwrap().clear();
        let slide = cpu_only_slide(
            Box::new(source),
            CacheConfig::default().with_shared_tile_bytes(8 * 1024 * 1024),
            SlideLimits::default(),
        );
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(8)
            .build()
            .unwrap();
        let actual = pool
            .install(|| crate::core::test_hooks::with_idle_cores(0, || slide.read_region(&req)))
            .unwrap();
        assert_eq!(actual.as_u8(), expected.as_u8());
        let lengths = batch_lengths(&calls);
        let expected_batches = if size == 512 {
            vec![1; 9]
        } else {
            [vec![2; 12], vec![1]].concat()
        };
        assert_eq!(lengths, expected_batches, "region size {size}");
        calls.lock().unwrap().clear();
        let warm = pool.install(|| slide.read_region(&req)).unwrap();
        assert_eq!(warm.as_u8(), actual.as_u8(), "cached region size {size}");
        assert!(
            calls.lock().unwrap().is_empty(),
            "cached regions must not decode again"
        );
    }
}

#[test]
fn streamed_batches_decode_several_tiles_on_idle_cores_when_admission_allows() {
    let read = |idle, limits: SlideLimits| {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let source = RegionBatchSource::new(DatasetId::new(96), 4, 3, &calls);
        let req = RegionRequest::new(0, 0, 0, (1, 1), (8, 8));
        let expected = composite_region_from_source(&source, None, &req, 1024).unwrap();
        calls.lock().unwrap().clear();
        let slide = cpu_only_slide(
            Box::new(source),
            CacheConfig::deterministic().with_shared_tile_bytes(0),
            limits,
        );
        let tile =
            crate::core::test_hooks::with_idle_cores(idle, || slide.read_region(&req)).unwrap();
        assert_eq!(tile.as_u8(), expected.as_u8());
        batch_lengths(&calls)
    };
    assert_eq!(read(3, SlideLimits::default()), [4, 4, 1]);
    // Without optional headroom beyond the read's own work, tiles stream alone.
    let ordinary = SlideLimits::default()
        .with_operation_transient_bytes(1536)
        .unwrap();
    assert_eq!(read(3, ordinary), [1; 9]);
}

#[test]
fn streamed_tiles_larger_than_the_region_share_a_batch_on_idle_cores() {
    // One decoded 64-pixel tile exceeds a 32-pixel region's own staging.
    let read = |idle| {
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let source = RegionBatchSource::new(DatasetId::new(97), 64, 2, &calls);
        let req = RegionRequest::new(0, 0, 0, (48, 48), (32, 32));
        let expected = composite_region_from_source(&source, None, &req, 1 << 20).unwrap();
        calls.lock().unwrap().clear();
        let slide = cpu_only_slide(
            Box::new(source),
            CacheConfig::deterministic().with_shared_tile_bytes(0),
            SlideLimits::default(),
        );
        let tile =
            crate::core::test_hooks::with_idle_cores(idle, || slide.read_region(&req)).unwrap();
        assert_eq!(tile.as_u8(), expected.as_u8());
        batch_lengths(&calls)
    };
    assert_eq!(read(0), [1; 4]);
    assert_eq!(read(3), [4]);
}

struct RegionFastpathOnly(TinySource);

impl SlideReader for RegionFastpathOnly {
    fn dataset(&self) -> &Dataset {
        self.0.dataset()
    }
    fn read_tile_cpu(&self, _: &TileRequest) -> Result<CpuTile, WsiError> {
        Err(WsiError::Unsupported {
            reason: "use the region path".into(),
        })
    }
    fn read_region_fastpath(
        &self,
        _: &mut SlideReadContext<'_>,
        _: &RegionRequest,
    ) -> Option<Result<CpuTile, WsiError>> {
        Some(self.0.read_tile_cpu(&TileRequest::new(0, 0, 0, 0, 0)))
    }
}

impl ManagedSlideReader for RegionFastpathOnly {
    fn tile_encoded_upper_bound(&self, _: &TileRequest) -> Result<u64, WsiError> {
        Err(WsiError::Unsupported {
            reason: "generic tiles are unavailable".into(),
        })
    }
    fn tile_batch_encoded_upper_bound(&self, _: &[TileRequest]) -> Result<u64, WsiError> {
        Ok(0)
    }
    fn region_fastpath_encoded_upper_bound(&self, _: &RegionRequest) -> Result<u64, WsiError> {
        Ok(0)
    }
    fn display_tile_encoded_upper_bound(&self, _: &TileViewRequest) -> Result<u64, WsiError> {
        Ok(0)
    }
    fn associated_encoded_upper_bound(&self, _: &str) -> Result<u64, WsiError> {
        Ok(0)
    }
}

#[test]
fn a_region_fastpath_does_not_require_unused_generic_tile_bounds() {
    let source = RegionFastpathOnly(TinySource::new());
    let slide = cpu_only_slide(
        Box::new(source),
        CacheConfig::default(),
        SlideLimits::default(),
    );
    let request = RegionRequest::new(0, 0, 0, (0, 0), (1, 1));
    let expected = slide.read_region(&request).unwrap();
    assert_eq!(expected.as_u8().unwrap(), &[10, 20, 30]);
    let tiles = slide.read_regions(&[request.clone(), request]).unwrap();
    assert_eq!(tiles.len(), 2);
    for tile in tiles {
        assert_eq!(tile.as_u8(), expected.as_u8());
    }
}

struct IrregularGridSource {
    dataset: Dataset,
    color_space: ColorSpace,
}

impl IrregularGridSource {
    fn new(color_space: ColorSpace, irregular: bool) -> Self {
        let layout = if irregular {
            TileLayout::Irregular {
                tile_advance: (32.0, 32.0),
                extra_tiles: (0, 0, 0, 0),
                tiles: (0..4)
                    .flat_map(|row| (0..4).map(move |col| (col, row)))
                    .filter(|position| *position != (3, 3))
                    .map(|position| (position, TileEntry::new((0.0, 0.0), (32, 32))))
                    .collect(),
            }
        } else {
            TileLayout::Regular {
                tile_width: 32,
                tile_height: 32,
                tiles_across: 4,
                tiles_down: 4,
            }
        };
        let series = Series::new(
            "grid",
            AxesShape::default(),
            vec![Level::new((128, 128), 1.0, layout)],
            SampleType::Uint8,
            vec![],
        );
        Self {
            dataset: Dataset::new(DatasetId::new(78), vec![Scene::new("grid", vec![series])]),
            color_space,
        }
    }
}

impl SlideReader for IrregularGridSource {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        let channels = if self.color_space == ColorSpace::Rgba {
            4
        } else {
            3
        };
        let mut data = Vec::with_capacity(32 * 32 * channels);
        for y in 0..32 {
            for x in 0..32 {
                let pixel = [(req.col * 32 + x) as u8, (req.row * 32 + y) as u8, 7, 255];
                data.extend_from_slice(&pixel[..channels]);
            }
        }
        CpuTile::from_u8_interleaved(32, 32, channels as u16, self.color_space.clone(), data)
    }
}

#[test]
fn cached_dense_regions_write_argb32_like_the_composed_path() {
    for irregular in [false, true] {
        let slide = Slide::from_source(
            Box::new(IrregularGridSource::new(ColorSpace::Rgb, irregular)),
            Arc::new(TileCache::new(1 << 20)),
        );
        let dense = RegionRequest::new(0usize, 0usize, 0u32, (5, 9), (70, 50));
        let mut pixels = vec![u32::MAX; 70 * 50];

        assert!(!slide
            .read_cached_region_argb32_into(&dense, (0.0, 0.0), &mut pixels)
            .unwrap());
        assert!(pixels.iter().all(|&pixel| pixel == u32::MAX));

        let composed = slide.read_region_subpixel(&dense, (0.0, 0.0)).unwrap();
        let channels = usize::from(composed.channels());
        let expected: Vec<u32> = composed
            .as_u8()
            .unwrap()
            .chunks_exact(channels)
            .map(|pixel| {
                assert!(channels == 3 || pixel[3] == 255);
                0xff00_0000
                    | (u32::from(pixel[0]) << 16)
                    | (u32::from(pixel[1]) << 8)
                    | u32::from(pixel[2])
            })
            .collect();
        assert!(slide
            .read_cached_region_argb32_into(&dense, (0.0, 0.0), &mut pixels)
            .unwrap());
        assert_eq!(pixels, expected);

        let mut short = vec![0; 70 * 50 - 1];
        assert!(slide
            .read_cached_region_argb32_into(&dense, (0.0, 0.0), &mut short)
            .is_err());

        let gap_origin = if irregular { (80, 80) } else { (100, 100) };
        let gap = RegionRequest::new(0usize, 0usize, 0u32, gap_origin, (40, 40));
        for (request, offset) in [(&gap, (0.0, 0.0)), (&dense, (0.25, 0.0))] {
            slide.read_region_subpixel(request, offset).unwrap();
            let mut untouched =
                vec![u32::MAX; request.size_px.0 as usize * request.size_px.1 as usize];
            assert!(!slide
                .read_cached_region_argb32_into(request, offset, &mut untouched)
                .unwrap());
            assert!(untouched.iter().all(|&pixel| pixel == u32::MAX));
        }
    }
}

#[test]
fn cached_argb32_regions_have_nothing_to_write_for_an_empty_region() {
    for irregular in [false, true] {
        let slide = Slide::from_source(
            Box::new(IrregularGridSource::new(ColorSpace::Rgb, irregular)),
            Arc::new(TileCache::new(1 << 20)),
        );
        // Cache the tiles an empty region at the same origin still hits.
        let dense = RegionRequest::new(0usize, 0usize, 0u32, (5, 9), (70, 50));
        slide.read_region_subpixel(&dense, (0.0, 0.0)).unwrap();

        for size in [(0, 50), (70, 0), (0, 0)] {
            let empty = RegionRequest::new(0usize, 0usize, 0u32, (5, 9), size);
            let outcome = slide.read_cached_region_argb32_into(&empty, (0.0, 0.0), &mut []);
            assert!(
                matches!(outcome, Ok(true)),
                "size {size:?}, irregular {irregular}: {outcome:?}"
            );
        }
    }
}

#[test]
fn cached_argb32_regions_decline_alpha_tiles() {
    for irregular in [false, true] {
        let slide = Slide::from_source(
            Box::new(IrregularGridSource::new(ColorSpace::Rgba, irregular)),
            Arc::new(TileCache::new(1 << 20)),
        );
        let request = RegionRequest::new(0usize, 0usize, 0u32, (5, 9), (70, 50));
        slide.read_region_subpixel(&request, (0.0, 0.0)).unwrap();
        let mut pixels = vec![u32::MAX; 70 * 50];
        assert!(!slide
            .read_cached_region_argb32_into(&request, (0.0, 0.0), &mut pixels)
            .unwrap());
        assert!(pixels.iter().all(|&pixel| pixel == u32::MAX));
    }
}
