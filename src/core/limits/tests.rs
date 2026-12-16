use super::*;

#[test]
fn ordinary_reservations_mark_only_their_holding_thread() {
    let admission = SlideAdmission::new(100);
    assert!(!current_thread_holds_admission());
    let held = admission.reserve(60, None).unwrap();
    assert!(current_thread_holds_admission());
    std::thread::scope(|scope| {
        scope.spawn(|| assert!(!current_thread_holds_admission()));
    });
    let nested = admission.reserve(10, None).unwrap();
    drop(held);
    assert!(current_thread_holds_admission(), "one reservation remains");
    drop(nested);
    assert!(!current_thread_holds_admission());
}

#[test]
fn checked_product_rejects_overflow_and_limit() {
    assert!(checked_product_to_usize(&[u64::MAX, 2], u64::MAX, "image").is_err());
    assert!(checked_product_to_usize(&[8, 8, 3], 100, "image").is_err());
    assert_eq!(
        checked_product_to_usize(&[8, 8, 3], 192, "image").unwrap(),
        192
    );
}

#[test]
fn entry_bytes_counts_whole_entries_and_saturates() {
    assert_eq!(entry_bytes::<(u64, u64)>(3_usize), 48);
    assert_eq!(entry_bytes::<u32>(5_u32), 20);
    assert_eq!(entry_bytes::<u16>(7_u64), 14);
    assert_eq!(entry_bytes::<()>(usize::MAX), 0);
    assert_eq!(entry_bytes::<u8>(u64::MAX), u64::MAX);
    assert_eq!(entry_bytes::<u16>(u64::MAX), u64::MAX);
    assert_eq!(entry_bytes::<u16>(u64::MAX / 2 + 1), u64::MAX);
}

#[test]
fn reservations_are_empty_and_report_failure_with_the_callers_limit() {
    let items = reserved_vec::<u16>(12, "index", 24, 100).unwrap();
    assert!(items.is_empty() && items.capacity() >= 12);
    let entries = reserved_map::<u32, u64>(12, "index", 24, 100).unwrap();
    assert!(entries.is_empty() && entries.capacity() >= 12);
    assert!(reserved_vec::<u16>(0, "index", 0, 100).unwrap().is_empty());

    let failures = [
        reserved_vec::<u16>(usize::MAX, "index", 24, 100).map(drop),
        reserved_map::<u32, u64>(usize::MAX, "index", 24, 100).map(drop),
    ];
    for failure in failures {
        assert!(matches!(
            failure,
            Err(WsiError::ResourceLimit {
                resource: "index",
                requested: 24,
                limit: 100,
            })
        ));
    }
}

#[test]
fn bounded_read_rejects_one_byte_over_limit() {
    assert_eq!(
        read_to_end_bounded(&b"1234"[..], 4, "input").unwrap(),
        b"1234"
    );
    assert!(read_to_end_bounded(&b"12345"[..], 4, "input").is_err());
}

#[test]
fn bounded_file_read_uses_the_open_handle_and_rejects_oversize_input() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("input.bin");
    std::fs::write(&path, b"12345").expect("write bounded-read fixture");

    assert_eq!(read_file_bounded(&path, 5, "input").unwrap(), b"12345");
    assert_eq!(
        read_file_bounded(&path, 4, "input")
            .expect_err("one byte over the limit must fail")
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn every_slide_limit_builder_accepts_positive_values_and_rejects_zero() {
    let limits = SlideLimits::default()
        .with_aggregate_metadata_bytes(1)
        .unwrap()
        .with_metadata_value_bytes(2)
        .unwrap()
        .with_tile_index_bytes(3)
        .unwrap()
        .with_encoded_unit_bytes(4)
        .unwrap()
        .with_decoded_output_bytes(5)
        .unwrap()
        .with_region_pixels(6)
        .unwrap()
        .with_region_rgba_bytes(7)
        .unwrap()
        .with_operation_transient_bytes(8)
        .unwrap()
        .with_slide_transient_bytes(9)
        .unwrap()
        .with_batch_chunk_bytes(10)
        .unwrap()
        .with_lossless_crop_bytes(11)
        .unwrap();
    assert_eq!(limits.aggregate_metadata_bytes(), 1);
    assert_eq!(limits.metadata_value_bytes(), 2);
    assert_eq!(limits.tile_index_bytes(), 3);
    assert_eq!(limits.encoded_unit_bytes(), 4);
    assert_eq!(limits.decoded_output_bytes(), 5);
    assert_eq!(limits.region_pixels(), 6);
    assert_eq!(limits.region_rgba_bytes(), 7);
    assert_eq!(limits.operation_transient_bytes(), 8);
    assert_eq!(limits.slide_transient_bytes(), 9);
    assert_eq!(limits.batch_chunk_bytes(), 10);
    assert_eq!(limits.lossless_crop_bytes(), 11);

    for error in [
        SlideLimits::default().with_aggregate_metadata_bytes(0),
        SlideLimits::default().with_decoded_output_bytes(0),
        SlideLimits::default().with_region_pixels(0),
        SlideLimits::default().with_region_rgba_bytes(0),
        SlideLimits::default().with_slide_transient_bytes(0),
        SlideLimits::default().with_batch_chunk_bytes(0),
        SlideLimits::default().with_lossless_crop_bytes(0),
    ] {
        assert!(error.unwrap_err().to_string().contains("greater than zero"));
    }
}

#[test]
fn default_lossless_crop_working_set_fits_one_operation_beside_the_encoded_unit_limit() {
    let limits = SlideLimits::default();
    assert_eq!(limits.lossless_crop_bytes(), 256 * MIB);
    // A dedicated limit: compressed units keep their own cap.
    assert_eq!(limits.encoded_unit_bytes(), 128 * MIB);
    // Raw reads that may crop reserve the working set as transient work.
    assert!(limits.lossless_crop_bytes() <= limits.operation_transient_bytes());
    assert!(ReadWork::new(limits.lossless_crop_bytes(), 0)
        .encoded_only_bytes(limits.operation_transient_bytes())
        .is_ok());
    let error = SlideLimits::default()
        .with_lossless_crop_bytes(0)
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "lossless crop limit must be greater than zero"
    );
}

#[test]
fn admission_recovers_from_a_poisoned_state_mutex() {
    let admission = SlideAdmission::new(16);
    let poisoner = Arc::clone(&admission);
    assert!(std::thread::spawn(move || {
        let _state = poisoner.state.lock().unwrap();
        panic!("poison admission state");
    })
    .join()
    .is_err());

    let reservation = admission.reserve(8, None).unwrap();
    drop(reservation);
    assert_eq!(
        admission
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .in_flight,
        0
    );
}

#[test]
fn optional_work_respects_operation_and_slide_headroom_without_waiting() {
    let admission = SlideAdmission::new(100);
    let held = admission.reserve(60, None).unwrap();
    let context = super::ReadExecutionContext::new(&held, 80, None);
    assert!(context.try_extra(21).unwrap().is_none());
    let extra = context.try_extra(20).unwrap().unwrap();
    assert!(context.try_extra(1).unwrap().is_none());
    drop(extra);
    let other = admission.reserve(30, None).unwrap();
    assert!(context.try_extra(11).unwrap().is_none());
    let extra = context.try_extra(10).unwrap().unwrap();
    drop(extra);
    drop(other);
    let token = crate::ReadCancellationToken::new();
    token.cancel();
    let control = crate::ReadControl::new(token);
    let cancelled = super::ReadExecutionContext::new(&held, 80, Some(&control));
    assert!(matches!(cancelled.try_extra(1), Err(WsiError::Cancelled)));
    assert!(context.try_extra(20).unwrap().is_some());
}
