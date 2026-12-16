use super::*;
use crate::Engine;

#[test]
fn reader_active_diagnostics_exclude_verification_and_keep_routes() {
    let workers = vec![
        WorkerReads {
            samples: vec![],
            elapsed_us: 200,
            reader_active_us: 100,
            verification_us: 60,
        },
        WorkerReads {
            samples: vec![],
            elapsed_us: 300,
            reader_active_us: 150,
            verification_us: 90,
        },
    ];
    let mut diagnostics = Some(json!({"device_decode": {"metal_batch_submissions": 0}}));
    append_reader_timing(&mut diagnostics, &workers, 3000);
    let diagnostics = diagnostics.unwrap();
    assert_eq!(diagnostics["device_decode"]["metal_batch_submissions"], 0);
    assert_eq!(diagnostics["reader_timing"]["active_elapsed_us"], 150);
    assert_eq!(
        diagnostics["reader_timing"]["active_bytes_per_second"],
        20_000_000
    );
    assert_eq!(diagnostics["reader_timing"]["summed_verification_us"], 150);
    assert_eq!(diagnostics["reader_timing"]["summed_other_us"], 100);

    let mut empty = None;
    append_reader_timing(&mut empty, &[], 0);
    let empty = empty.unwrap();
    assert_eq!(empty["reader_timing"]["active_elapsed_us"], 0);
    assert_eq!(empty["reader_timing"]["active_bytes_per_second"], 0);
}

#[test]
fn capture_bounds_checksum_preserves_signed_coordinates_and_dimensions() {
    let bounds = full_level0_bounds(&[LevelInfo {
        width: 4096,
        height: 2048,
        downsample: 1.0,
    }]);
    assert_eq!(
        (bounds.x, bounds.y, bounds.width, bounds.height),
        (0, 0, 4096, 2048)
    );
    let bounds = Level0Bounds {
        x: -7,
        y: 11,
        ..bounds
    };
    let mut actual = Sha256::new();
    hash_bounds(&mut actual, bounds);
    let bytes: Vec<_> = [-7_i64, 11, 4096, 2048]
        .into_iter()
        .flat_map(i64::to_le_bytes)
        .collect();
    assert_eq!(
        actual.finalize().as_slice(),
        Sha256::digest(bytes).as_slice()
    );
}

fn manifest_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")
}

#[test]
fn pinned_version_check_fails_closed() {
    assert!(validate_version("4.0.1", Some("4.0.1")).is_ok());
    assert!(validate_version("4.0.1-custom", Some("4.0.1")).is_ok());
    assert!(validate_version("4.0.0", Some("4.0.1")).is_err());
    assert!(validate_version("anything", None).is_ok());
}

#[test]
fn read_checksum_includes_coordinates_and_argb_bytes() {
    let spec = ReadSpec {
        x: 10,
        y: 20,
        level: 1,
        width: 2,
        height: 1,
    };
    let digest = |spec, pixels: &[u32]| {
        let mut checksum = Sha256::new();
        hash_read(&mut checksum, spec, pixels);
        format!("{:x}", checksum.finalize())
    };

    let first = digest(spec, &[0x1122_3344, 0x5566_7788]);

    assert_eq!(first, digest(spec, &[0x1122_3344, 0x5566_7788]));
    assert_ne!(
        first,
        digest(ReadSpec { x: 11, ..spec }, &[0x1122_3344, 0x5566_7788])
    );
    assert_ne!(first, digest(spec, &[0x1122_3344, 0x5566_7789]));

    for len in [0, 1, 1023, 1024, 1025, 2048] {
        let pixels: Vec<u32> = (0..len).map(|i| 0x1122_3344_u32.wrapping_mul(i)).collect();
        let mut reference = Sha256::new();
        reference.update(spec.x.to_le_bytes());
        reference.update(spec.y.to_le_bytes());
        reference.update(spec.level.to_le_bytes());
        reference.update(spec.width.to_le_bytes());
        reference.update(spec.height.to_le_bytes());
        for pixel in &pixels {
            reference.update(pixel.to_le_bytes());
        }
        assert_eq!(digest(spec, &pixels), format!("{:x}", reference.finalize()));
    }
}

#[test]
fn files_are_canonicalized_or_rejected() {
    let manifest = manifest_path();
    let canonical = canonical_file(&manifest, "manifest").expect("canonical manifest");
    assert!(canonical.is_absolute());

    let missing = Path::new("definitely-missing-perf-runner-input");
    assert!(canonical_file(missing, "fixture")
        .unwrap_err()
        .contains("not a file"));
}

#[test]
fn workload_accounting_covers_cache_shares_buffers_and_checksums() {
    assert_eq!(cache_share(10, 3, 0), 4);
    assert_eq!(cache_share(10, 3, 1), 3);
    assert_eq!(cache_share(10, 3, 2), 3);

    let spec = ReadSpec {
        x: 1,
        y: 2,
        level: 0,
        width: 3,
        height: 2,
    };
    let mut buffer = vec![1; 20];
    prepare_buffer(spec, &mut buffer).expect("buffer");
    assert_eq!(buffer, vec![1; 6]);
    assert_ne!(
        read_digest(spec, &buffer),
        read_digest(ReadSpec { x: 2, ..spec }, &buffer)
    );

    let mut checksum = Sha256::new();
    hash_levels(
        &mut checksum,
        &[LevelInfo {
            width: 3,
            height: 2,
            downsample: 1.0,
        }],
    );
    let first =
        finish_workload("first", vec![10, 20, 30], 3_000, 2, 30, checksum, None).expect("workload");
    assert_eq!(first.n, 3);
    assert_eq!(first.throughput_bytes_per_second, 100_000_000);

    let zero_elapsed = finish_workload("zero", vec![1], 100, 1, 0, Sha256::new(), None)
        .expect("zero-elapsed workload");
    assert_eq!(zero_elapsed.throughput_bytes_per_second, 0);
    assert!(finish_workload("empty", vec![], 0, 1, 0, Sha256::new(), None).is_err());
    assert_ne!(first.checksum_sha256, zero_elapsed.checksum_sha256);

    let level = LevelInfo {
        width: 5,
        height: 4,
        downsample: 2.0,
    };
    assert_eq!(
        serde_json::to_value(level).expect("level JSON"),
        json!({"width": 5, "height": 4, "downsample": 2.0})
    );
    assert!(elapsed_micros(Instant::now()) <= 1_000_000);
}

fn telemetry(counters: &[(&str, u64)]) -> RouteTelemetrySnapshot {
    RouteTelemetrySnapshot {
        execution: counters
            .iter()
            .map(|(name, value)| ((*name).to_owned(), *value))
            .collect(),
    }
}

#[test]
fn route_diagnostics_report_every_device_decode_counter_delta() {
    let before = telemetry(&[
        ("metal_batch_submissions", 4),
        ("metal_single_decodes", 1),
        ("cuda_decode_jobs", 0),
        ("cpu_jp2k_tiles", 10),
    ]);
    let after = telemetry(&[
        ("metal_batch_submissions", 4),
        ("metal_single_decodes", 3),
        ("cuda_decode_jobs", 0),
        ("cpu_jp2k_tiles", 90),
    ]);

    let diagnostics = route_diagnostics(Some(before.clone()), Some(after))
        .unwrap()
        .expect("telemetry present");
    assert_eq!(
        diagnostics,
        json!({"device_decode": {
            "metal_batch_submissions": 0,
            "metal_single_decodes": 2,
            "cuda_decode_jobs": 0,
        }})
    );
    assert_eq!(route_diagnostics(None, Some(before)).unwrap(), None);
}

#[test]
fn route_diagnostics_fail_closed_when_a_device_counter_is_missing() {
    let partial = telemetry(&[("metal_batch_submissions", 0)]);
    let error = route_diagnostics(Some(partial.clone()), Some(partial)).unwrap_err();
    assert!(error.contains("execution.metal_single_decodes"), "{error}");
}

#[test]
fn orchestration_fails_with_context_before_or_during_dynamic_loading() {
    let missing = Path::new("definitely-missing-perf-input").to_path_buf();
    let manifest = manifest_path();
    let config = |library_path, slide_path| WorkerConfig {
        engine: Engine::WsiRs,
        library_path,
        slide_path,
        repeat_index: 0,
        cache_bytes: 1_024,
        workers: 2,
        only: Some("single_tile_l0".into()),
        required_version_prefix: None,
        comparison_library: None,
    };

    assert!(run(&config(missing.clone(), manifest.clone()))
        .unwrap_err()
        .contains("OpenSlide library is not a file"));
    assert!(run(&config(manifest.clone(), missing))
        .unwrap_err()
        .contains("slide is not a file"));
    assert!(run(&config(manifest.clone(), manifest.clone()))
        .unwrap_err()
        .contains("failed to load"));

    let workload = Workload {
        name: "test_reads",
        warmup: true,
        reads: vec![
            ReadSpec {
                x: 0,
                y: 0,
                level: 0,
                width: 1,
                height: 1,
            },
            ReadSpec {
                x: 1,
                y: 1,
                level: 0,
                width: 1,
                height: 1,
            },
        ],
    };
    assert!(
        run_read_workload(&manifest, &manifest, 1_024, 2, workload, None)
            .unwrap_err()
            .contains("failed to load")
    );
}
