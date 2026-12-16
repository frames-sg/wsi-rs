use super::fixtures::*;
use super::runtime::frame_index_built;
use super::*;
#[test]
fn dicom_parse_keeps_encapsulated_frame_index_lazy() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("htj2k-rpcl.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );

    let slide = DicomSlide::parse(&path).expect("parse DICOM slide");

    let image = &slide.levels[0].parts[0];
    assert!(
        !frame_index_built(image),
        "encapsulated frame index should stay lazy until first frame read"
    );
}

#[test]
fn read_admission_reserves_indexed_frame_lengths() {
    use crate::core::registry::ManagedSlideReader;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admission-bounds.dcm");
    let frame = vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9];
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX, frame.clone()),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let unit = slide.encoded_unit_bytes;
    let reader = DicomReader { slide };
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);

    // Until the lazy index exists, a frame's length is unknown.
    assert_eq!(reader.tile_encoded_upper_bound(&tile).unwrap(), unit);
    assert_eq!(
        reader
            .tile_batch_encoded_upper_bound(&[tile.clone(), tile.clone()])
            .unwrap(),
        unit
    );

    image.ensure_encapsulated_frames().expect("index frames");
    let bound = reader.tile_encoded_upper_bound(&tile).unwrap();
    // DICOM pads odd fragment lengths to even.
    assert!(
        (frame.len() as u64..=frame.len() as u64 + 1).contains(&bound),
        "bound {bound} should be the indexed frame length"
    );
    // A repeated frame is read once; the batch also holds its read window,
    // the frame plus its 8-byte Item header.
    assert_eq!(
        reader
            .tile_batch_encoded_upper_bound(&[tile.clone(), tile.clone()])
            .unwrap(),
        2 * bound + 8,
    );
    assert_eq!(reader.tile_batch_encoded_upper_bound(&[]).unwrap(), 0);
    assert_eq!(
        reader
            .tile_encoded_upper_bound(&TileRequest::new(0usize, 0usize, 0u32, 9, 9))
            .unwrap(),
        unit,
        "out-of-range requests keep the conservative bound"
    );
}

#[test]
fn preparing_tile_bounds_loads_the_frame_index_once() {
    use crate::core::registry::ManagedSlideReader;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prepare-bounds.dcm");
    let frame = vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9];
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX, frame.clone()),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let unit = slide.encoded_unit_bytes;
    let reader = DicomReader { slide };
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let outside = TileRequest::new(0usize, 0usize, 0u32, 9, 9);
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let control = crate::ReadControl::default().with_diagnostic_sink(Arc::new(
        move |event: crate::DicomIndexDiagnostic| captured.lock().unwrap().push(event.outcome),
    ));

    // A request the read will reject names no frame to index.
    reader
        .prepare_tile_encoded_bounds(std::slice::from_ref(&outside), Some(&control))
        .expect("nothing to load");
    assert!(!frame_index_built(&image));
    assert_eq!(reader.tile_encoded_upper_bound(&tile).unwrap(), unit);

    for _ in 0..2 {
        reader
            .prepare_tile_encoded_bounds(
                &[tile.clone(), tile.clone(), outside.clone()],
                Some(&control),
            )
            .expect("load the frame index");
    }

    assert!(frame_index_built(&image));
    let bound = reader.tile_encoded_upper_bound(&tile).unwrap();
    // DICOM pads odd fragment lengths to even.
    assert!(
        (frame.len() as u64..=frame.len() as u64 + 1).contains(&bound),
        "bound {bound} should be the indexed frame length"
    );
    // An index that is already loaded is left alone: one build, no reuse.
    assert_eq!(
        *events.lock().unwrap(),
        [crate::DicomIndexOutcome::BuiltFast {
            mapping: crate::DicomIndexMapping::SingleFrameItems,
        }]
    );
}

#[test]
fn preparing_tile_bounds_stops_when_the_read_is_cancelled() {
    use crate::core::registry::ManagedSlideReader;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancel-prepare-bounds.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let reader = DicomReader { slide };
    let cancellation = crate::ReadCancellationToken::new();
    cancellation.cancel();

    let error = reader
        .prepare_tile_encoded_bounds(
            &[TileRequest::new(0usize, 0usize, 0u32, 0, 0)],
            Some(&crate::ReadControl::new(cancellation)),
        )
        .expect_err("a cancelled read should stop");

    assert!(matches!(error, WsiError::Cancelled));
    assert!(!frame_index_built(&image));
}

#[test]
fn preparing_tile_bounds_reads_nothing_for_native_pixel_data() {
    use crate::core::registry::ManagedSlideReader;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prepare-bounds-native.dcm");
    write_test_dicom(&path, TestDicomOptions::native(test_rgb_pixel_data()));
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let reader = DicomReader { slide };
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    // A native frame's size is fixed by the image attributes.
    let frame_bytes = reader.tile_encoded_upper_bound(&tile).unwrap();
    assert_eq!(frame_bytes, 2 * 2 * 3);

    reader
        .prepare_tile_encoded_bounds(std::slice::from_ref(&tile), None)
        .expect("native frames need no index");

    assert!(!frame_index_built(&image));
    assert_eq!(reader.tile_encoded_upper_bound(&tile).unwrap(), frame_bytes);
}

#[test]
fn batch_admission_covers_the_coalesced_read_window_between_frames() {
    use crate::core::registry::ManagedSlideReader;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admission-window.dcm");
    let frame = |len: usize| {
        let mut bytes = vec![0xFF, 0x4F];
        bytes.resize(len, 0);
        bytes
    };
    let mut options = TestDicomOptions::native(Vec::new());
    options.transfer_syntax = HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX;
    options.rows = 16;
    options.columns = 16;
    options.total_pixel_matrix_rows = 16;
    options.total_pixel_matrix_columns = 48;
    options.number_of_frames = 3;
    options.pixel_data = TestPixelData::EncapsulatedFrames(vec![frame(6), frame(100), frame(10)]);
    write_test_dicom(&path, options);
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let frames = image.ensure_encapsulated_frames().expect("index frames");
    let reader = DicomReader { slide };

    let first = &frames.fragments[frames.frame_ranges[0].clone()];
    let last = &frames.fragments[frames.frame_ranges[2].clone()];
    let payload = |fragments: &[_]| -> u64 {
        fragments
            .iter()
            .map(
                |fragment: &crate::formats::dicom::frame_index::model::DicomFragmentRef| {
                    u64::from(fragment.len)
                },
            )
            .sum()
    };
    let window_end = last
        .iter()
        .map(|fragment| fragment.payload_offset + u64::from(fragment.len))
        .max()
        .unwrap();
    let window = window_end - first[0].item_offset;
    let bound = reader
        .tile_batch_encoded_upper_bound(&[
            TileRequest::new(0usize, 0usize, 0u32, 0, 0),
            TileRequest::new(0usize, 0usize, 0u32, 2, 0),
        ])
        .unwrap();

    assert_eq!(bound, payload(first) + payload(last) + window);
    assert!(
        window > payload(first) + payload(last) + 100,
        "the coalesced window spans the unrequested middle frame"
    );
}

#[test]
fn prepare_level_controlled_builds_the_lazy_frame_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prepare-level.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let reader = DicomReader { slide };
    let handle = Slide::from_source_with_cache_bytes(Box::new(reader), 1024 * 1024);

    handle
        .prepare_level_controlled(
            SceneId::new(0),
            SeriesId::new(0),
            LevelIdx::new(0),
            &crate::ReadControl::default(),
        )
        .expect("prepare DICOM level");

    assert!(
        frame_index_built(&image),
        "preparation should publish the complete frame index"
    );
}

#[test]
fn controlled_preparation_reports_fast_index_build_then_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prepare-level-diagnostics.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let reader = DicomReader { slide };
    let handle = Slide::from_source_with_cache_bytes(Box::new(reader), 1024 * 1024);
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let control = crate::ReadControl::default().with_diagnostic_sink(Arc::new(
        move |event: crate::DicomIndexDiagnostic| captured.lock().unwrap().push(event),
    ));

    for _ in 0..2 {
        handle
            .prepare_level_controlled(
                SceneId::new(0),
                SeriesId::new(0),
                LevelIdx::new(0),
                &control,
            )
            .expect("prepare DICOM level");
    }

    let outcomes = events
        .lock()
        .unwrap()
        .iter()
        .map(|event| event.outcome)
        .collect::<Vec<_>>();
    assert_eq!(
        outcomes,
        vec![
            crate::DicomIndexOutcome::BuiltFast {
                mapping: crate::DicomIndexMapping::SingleFrameItems,
            },
            crate::DicomIndexOutcome::Reused,
        ]
    );
}

#[test]
fn controlled_preparation_invokes_diagnostic_sink_after_releasing_index_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prepare-level-reentrant-diagnostics.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let reader = DicomReader { slide };
    let handle = Slide::from_source_with_cache_bytes(Box::new(reader), 1024 * 1024);
    let callback_observed_unlocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = Arc::clone(&callback_observed_unlocked);
    let callback_image = image.clone();
    let control = crate::ReadControl::default().with_diagnostic_sink(Arc::new(
        move |_event: crate::DicomIndexDiagnostic| {
            let lock_available = callback_image
                .frame_store
                .encapsulated_frames
                .try_lock()
                .is_ok();
            observed.store(lock_available, std::sync::atomic::Ordering::Release);
        },
    ));

    handle
        .prepare_level_controlled(
            SceneId::new(0),
            SeriesId::new(0),
            LevelIdx::new(0),
            &control,
        )
        .expect("prepare DICOM level");

    assert!(
        callback_observed_unlocked.load(std::sync::atomic::Ordering::Acquire),
        "diagnostic callbacks must not run while the encapsulated-frame index mutex is held"
    );
}

#[test]
fn controlled_indexing_reports_token_fallback_for_implicit_vr_layout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("implicit-vr-index-fallback.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            uids::IMPLICIT_VR_LITTLE_ENDIAN,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let control = crate::ReadControl::default().with_diagnostic_sink(Arc::new(
        move |event: crate::DicomIndexDiagnostic| captured.lock().unwrap().push(event),
    ));

    let frames = scan_encapsulated_frames_controlled(
        &path,
        uids::IMPLICIT_VR_LITTLE_ENDIAN,
        1,
        Some(&control),
    )
    .expect("token parser should index the implicit-VR encapsulated layout");

    assert_eq!(frames.frame_ranges, vec![0..1]);
    let outcomes = events
        .lock()
        .unwrap()
        .iter()
        .map(|event| event.outcome)
        .collect::<Vec<_>>();
    assert_eq!(
        outcomes,
        vec![
            crate::DicomIndexOutcome::FastPathFallback,
            crate::DicomIndexOutcome::TokenFallback,
        ]
    );
}

#[test]
fn disabled_index_diagnostics_do_not_sample_the_clock() {
    let clock_calls = std::cell::Cell::new(0);
    let started = index_diagnostic_timer_with(Some(&crate::ReadControl::default()), false, || {
        clock_calls.set(clock_calls.get() + 1);
        std::time::Instant::now()
    });

    assert!(started.is_none());
    assert_eq!(clock_calls.get(), 0);
}

#[test]
fn concurrent_frame_index_preparation_reuses_one_complete_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("concurrent-prepare-level.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = DicomSlide::parse(&path).expect("parse DICOM slide");
    let image = slide.levels[0].parts[0].clone();
    let workers = (0..8)
        .map(|_| {
            let image = image.clone();
            std::thread::spawn(move || image.ensure_encapsulated_frames().unwrap())
        })
        .collect::<Vec<_>>();
    let indexes = workers
        .into_iter()
        .map(|worker| worker.join().expect("preparation worker did not panic"))
        .collect::<Vec<_>>();

    assert!(
        indexes
            .windows(2)
            .all(|pair| Arc::ptr_eq(&pair[0], &pair[1])),
        "concurrent preparation should publish and reuse one complete index"
    );
}

#[test]
fn cancelled_level_preparation_does_not_publish_an_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancel-prepare-level.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = Arc::new(DicomSlide::parse(&path).expect("parse DICOM slide"));
    let image = slide.levels[0].parts[0].clone();
    let reader = DicomReader { slide };
    let cancellation = crate::ReadCancellationToken::new();
    cancellation.cancel();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let control = crate::ReadControl::new(cancellation).with_diagnostic_sink(Arc::new(
        move |event: crate::DicomIndexDiagnostic| captured.lock().unwrap().push(event),
    ));

    let error = reader
        .prepare_level_controlled(
            SceneId::new(0),
            SeriesId::new(0),
            LevelIdx::new(0),
            &control,
        )
        .expect_err("cancelled preparation should stop");

    assert!(matches!(error, WsiError::Cancelled));
    assert!(
        events.lock().unwrap().is_empty(),
        "cancelled preparation must not report an index outcome"
    );
    assert!(
        !frame_index_built(&image),
        "cancelled preparation must not publish a partial index"
    );
}

#[test]
fn cancellation_during_frame_index_build_does_not_publish_the_completed_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancel-during-index-build.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = DicomSlide::parse(&path).expect("parse DICOM slide");
    let image = slide.levels[0].parts[0].clone();
    let cancellation = crate::ReadCancellationToken::new();
    let control = crate::ReadControl::new(cancellation.clone());

    let error = image
        .ensure_encapsulated_frames_with_builder(Some(&control), || {
            cancellation.cancel();
            Ok(DicomEncapsulatedFrames {
                fragments: vec![DicomFragmentRef {
                    item_offset: 0,
                    payload_offset: 8,
                    len: 4,
                }],
                frame_ranges: std::iter::once(0..1).collect(),
            })
        })
        .expect_err("a cancelled build must not publish its completed candidate");

    assert!(matches!(error, WsiError::Cancelled));
    assert!(
        !frame_index_built(&image),
        "cancellation during the build must leave no cached index"
    );
}

#[test]
fn cancellation_during_extended_table_read_does_not_publish_an_index() {
    struct CancellingTableReader {
        inner: std::io::Cursor<Vec<u8>>,
        cancellation: crate::ReadCancellationToken,
    }

    impl std::io::Read for CancellingTableReader {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let read = self.inner.read(buffer)?;
            if read > 0 {
                self.cancellation.cancel();
            }
            Ok(read)
        }
    }

    impl std::io::Seek for CancellingTableReader {
        fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(position)
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancel-during-extended-table.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = DicomSlide::parse(&path).expect("parse DICOM slide");
    let image = slide.levels[0].parts[0].clone();
    let cancellation = crate::ReadCancellationToken::new();
    let control = crate::ReadControl::new(cancellation.clone());
    let table_len = 64 * 1024u32;
    let mut reader = CancellingTableReader {
        inner: std::io::Cursor::new(vec![0; 2 * table_len as usize]),
        cancellation,
    };

    let error = image
        .ensure_encapsulated_frames_with_builder(Some(&control), || {
            let _ = read_extended_offset_tables_with_reader(
                &mut reader,
                &path,
                0,
                u64::from(table_len),
                table_len,
                2 * u64::from(table_len),
                Some(&control),
            )?;
            Ok(DicomEncapsulatedFrames {
                fragments: Vec::new(),
                frame_ranges: Vec::new(),
            })
        })
        .expect_err("cancellation between bounded table chunks must stop preparation");

    assert!(matches!(error, WsiError::Cancelled));
    assert!(
        !frame_index_built(&image),
        "a cancelled extended-table read must not publish an index"
    );
}

#[test]
fn indexed_fragment_header_is_revalidated_before_payload_read() {
    use std::io::{Seek as _, Write as _};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fragment-header-revalidation.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(
            HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
            vec![0xFF, 0x4F, 0x00, 0xFF, 0xD9],
        ),
    );
    let slide = DicomSlide::parse(&path).expect("parse DICOM slide");
    let image = slide.levels[0].parts[0].clone();
    let frames = image
        .ensure_encapsulated_frames()
        .expect("build the frame index before corrupting the source");
    let item_offset = frames.fragments[0].item_offset;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open fixture for corruption");
    file.seek(std::io::SeekFrom::Start(item_offset))
        .expect("seek to fragment Item header");
    file.write_all(&[0xAA; 4])
        .expect("replace fragment Item tag");
    drop(file);

    let error = image
        .extract_encapsulated_frame(0, 0, 0, 0, false)
        .expect_err("an indexed fragment with a corrupt Item header must not be returned");

    assert!(error
        .to_string()
        .contains("does not match its indexed length"));
}
