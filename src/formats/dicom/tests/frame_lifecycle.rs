use super::fixtures::*;
use super::runtime::{frame_index_built, reader_and_first_image, ObservedCursor};
use super::*;

pub(super) const HTJ2K_FRAME: [u8; 5] = [0xFF, 0x4F, 0x00, 0xFF, 0xD9];

/// A slide of one `HTJ2K_FRAME`. The directory holds its source file.
fn htj2k_reader() -> (tempfile::TempDir, DicomReader, Arc<DicomImage>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("htj2k-rpcl.dcm");
    write_test_dicom(
        &path,
        TestDicomOptions::encapsulated(HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX, HTJ2K_FRAME.to_vec()),
    );
    let (reader, image) = reader_and_first_image(&path);
    (dir, reader, image)
}

#[test]
fn dicom_parse_keeps_encapsulated_frame_index_lazy() {
    let (_dir, _reader, image) = htj2k_reader();

    assert!(
        !frame_index_built(&image),
        "encapsulated frame index should stay lazy until first frame read"
    );
}

#[test]
fn read_admission_reserves_indexed_frame_lengths() {
    use crate::core::registry::ManagedSlideReader;
    let (_dir, reader, image) = htj2k_reader();
    let unit = reader.slide.encoded_unit_bytes;
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);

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
        (HTJ2K_FRAME.len() as u64..=HTJ2K_FRAME.len() as u64 + 1).contains(&bound),
        "bound {bound} should be the indexed frame length"
    );
    // The repeated frame is held once, plus a window of the frame and its 8-byte Item header.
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
    let (_dir, reader, image) = htj2k_reader();
    let unit = reader.slide.encoded_unit_bytes;
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
    let outside = TileRequest::new(0usize, 0usize, 0u32, 9, 9);
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let control = crate::ReadControl::default().with_diagnostic_sink(Arc::new(
        move |event: crate::DicomIndexDiagnostic| captured.lock().unwrap().push(event.outcome),
    ));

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
        (HTJ2K_FRAME.len() as u64..=HTJ2K_FRAME.len() as u64 + 1).contains(&bound),
        "bound {bound} should be the indexed frame length"
    );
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
    let (_dir, reader, image) = htj2k_reader();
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
    let (reader, image) = reader_and_first_image(&path);
    let tile = TileRequest::new(0usize, 0usize, 0u32, 0, 0);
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
    let (reader, image) = reader_and_first_image(&path);
    let frames = image.ensure_encapsulated_frames().expect("index frames");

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
    let (_dir, reader, image) = htj2k_reader();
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
    let (_dir, reader, _) = htj2k_reader();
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
    let (_dir, reader, callback_image) = htj2k_reader();
    let handle = Slide::from_source_with_cache_bytes(Box::new(reader), 1024 * 1024);
    let callback_observed_unlocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = Arc::clone(&callback_observed_unlocked);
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
    let (_dir, _reader, image) = htj2k_reader();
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
    let (_dir, reader, image) = htj2k_reader();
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
    let (_dir, _reader, image) = htj2k_reader();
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
    let (_dir, _reader, image) = htj2k_reader();
    let cancellation = crate::ReadCancellationToken::new();
    let control = crate::ReadControl::new(cancellation.clone());
    let table_len = 64 * 1024u32;
    let mut tables =
        ObservedCursor::cancelling_from(vec![0; 2 * table_len as usize], 0, cancellation);

    let error = image
        .ensure_encapsulated_frames_with_builder(Some(&control), || {
            let _ = read_extended_offset_tables_with_reader(
                &mut tables,
                &image.frame_store.path,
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

    let (_dir, _reader, image) = htj2k_reader();
    let frames = image
        .ensure_encapsulated_frames()
        .expect("build the frame index before corrupting the source");
    let item_offset = frames.fragments[0].item_offset;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(&image.frame_store.path)
        .expect("open fixture for corruption");
    file.seek(std::io::SeekFrom::Start(item_offset))
        .expect("seek to fragment Item header");
    file.write_all(&[0xAA; 4])
        .expect("replace fragment Item tag");
    // The edit alone can land within the file system's timestamp resolution.
    file.set_modified(std::time::SystemTime::UNIX_EPOCH)
        .expect("change the modification time");
    drop(file);

    let path = &image.frame_store.path;
    let error = read_encapsulated_frame(path, &mut File::open(path).unwrap(), &frames.fragments)
        .expect_err("an indexed fragment with a corrupt Item header must not be returned");
    assert!(error
        .to_string()
        .contains("does not match its indexed length"));

    let error = image
        .extract_encapsulated_frame(0, 0, 0, 0, false)
        .expect_err("a source edited in place must be rejected");
    assert!(error
        .to_string()
        .contains("DICOM source changed after metadata was parsed"));
}

/// The replacement frame keeps its length, so its Item header still matches the index.
#[test]
fn encapsulated_reads_reject_a_replaced_source() {
    let mut violations = Vec::new();
    for indexed in [true, false] {
        for batch in [false, true] {
            let (_dir, _reader, image) = htj2k_reader();
            if indexed {
                image.ensure_encapsulated_frames().expect("index frames");
            }
            let path = &image.frame_store.path;
            std::fs::rename(path, path.with_extension("original")).unwrap();
            write_test_dicom(
                path,
                TestDicomOptions::encapsulated(
                    HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX,
                    vec![0xFF, 0x4F, 0x01, 0xFF, 0xD9],
                ),
            );

            let read = if batch {
                image
                    .extract_encapsulated_frames_controlled(&[0], 0, 0, 0, false, None)
                    .map(|frames| frames[&0].clone())
            } else {
                image.extract_encapsulated_frame(0, 0, 0, 0, false)
            };
            let rejected = matches!(
                &read,
                Err(WsiError::InvalidSlide { message, .. })
                    if message.contains("DICOM source changed after metadata was parsed")
            );
            let index_built = frame_index_built(&image);
            if !rejected || index_built != indexed {
                violations.push((indexed, batch, index_built, read));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "(indexed, batch, index built, read): {violations:?}"
    );
}
