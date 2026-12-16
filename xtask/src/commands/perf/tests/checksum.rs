use super::*;
use serde_json::{json, Value};

// These tests build captures as JSON. Each adapter parses it the way
// `perf-compare` does before it validates a capture.
fn validate_capture_checksums(capture: &Value) -> Result<(), String> {
    super::validate_capture_checksums(&CaptureDocument::parse(capture)?)
}

fn validate_cross_capture_checksums(before: &Value, after: &Value) -> Result<(), String> {
    super::validate_cross_capture_checksums(
        &CaptureDocument::parse(before)?,
        &CaptureDocument::parse(after)?,
    )
}

fn validate_declared_capture_plan(capture: &Value) -> Result<(), String> {
    super::validate_declared_capture_plan(&CaptureDocument::parse(capture)?)
}

fn validate_worker_run(
    run: &Value,
    expected_engine: &str,
    slide: &Path,
    repeat: u32,
) -> Result<(), String> {
    let run = serde_json::from_value::<CaptureRun>(run.clone())
        .map_err(|error| format!("invalid performance worker JSON: {error}"))?;
    super::validate_worker_run(&run, expected_engine, slide, repeat)
}

#[test]
fn capture_checksum_validation_fails_on_nondeterministic_repeat() {
    let capture = json!({
        "schema_version": PERF_CAPTURE_SCHEMA_VERSION,
        "runs": [
            {
                "slide_path": "fixture.svs",
                "repeat_index": 0,
                "slide_sha256": "slide-hash",
                "workloads": [{"name": "pan_trace_l0", "checksum_sha256": "aaa"}],
            },
            {
                "slide_path": "fixture.svs",
                "repeat_index": 1,
                "slide_sha256": "slide-hash",
                "workloads": [{"name": "pan_trace_l0", "checksum_sha256": "bbb"}],
            },
        ],
    });

    let error = validate_capture_checksums(&capture).expect_err("checksum mismatch must fail");

    assert!(error.contains("pan_trace_l0"));
    assert!(error.contains("nondeterministic"));
}

#[test]
fn cross_capture_checksum_validation_rejects_unequal_output() {
    let capture = |checksum: &str| {
        json!({
            "schema_version": PERF_CAPTURE_SCHEMA_VERSION,
            "runs": [{
                "slide_path": "fixture.svs",
                "repeat_index": 0,
                "slide_sha256": "slide-hash",
                "level0_bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
                "levels": [{"width": 1000, "height": 800, "downsample": 1.0}],
                "workloads": [{"name": "viewport_region_l2", "checksum_sha256": checksum}],
            }],
        })
    };

    let error = validate_cross_capture_checksums(&capture("aaa"), &capture("bbb"))
        .expect_err("different pixels must invalidate comparison");

    assert!(error.contains("viewport_region_l2"));
    assert!(error.contains("output checksum mismatch"));
}

#[test]
fn cross_capture_accepts_bound_numerical_parity_and_rejects_invalid_evidence() {
    let mut reference = declared_capture();
    reference["metadata"]["benchmark"]["library"] = json!("openslide");
    reference["runs"][0]["workloads"][0]["checksum_sha256"] = json!("reference-pixels");
    let mut candidate = declared_capture();
    candidate["metadata"]["benchmark"]["library"] = json!("wsi_rs");
    candidate["runs"][0]["workloads"][0]["n"] = json!(128);
    candidate["runs"][0]["pixel_comparison"] = json!({
        "reference_version": "4.0.1",
        "workloads": [{
            "name": "pan_trace_l0",
            "candidate_checksum_sha256": "pixels",
            "reference_checksum_sha256": "reference-pixels",
            "regions": 128,
            "max_abs": 1,
            "max_mean_abs": 0.01,
            "alpha_exact": true,
        }],
    });
    validate_cross_capture_checksums(&reference, &candidate)
        .expect("JPEG parity permits the existing numerical tolerance");

    for (field, value) in [
        ("candidate_checksum_sha256", json!("different-candidate")),
        ("reference_checksum_sha256", json!("different-reference")),
        ("regions", json!(0)),
        ("max_abs", json!(2)),
        ("max_mean_abs", json!(0.051)),
        ("alpha_exact", json!(false)),
    ] {
        let mut invalid = candidate.clone();
        invalid["runs"][0]["pixel_comparison"]["workloads"][0][field] = value;
        assert!(
            validate_cross_capture_checksums(&reference, &invalid).is_err(),
            "{field}"
        );
    }
    let mut stale = candidate.clone();
    stale["runs"][0]["pixel_comparison"]["reference_version"] = json!("4.0.0");
    assert!(validate_cross_capture_checksums(&reference, &stale).is_err());

    let mut previous = reference;
    previous["metadata"]["benchmark"]["library"] = json!("wsi_rs");
    previous["runs"][0]["workloads"][0]["checksum_sha256"] = json!("old-incorrect-pixels");
    validate_cross_capture_checksums(&previous, &candidate)
        .expect("a corrected candidate is checked against OpenSlide, not old incorrect pixels");
}

#[test]
fn numerical_parity_uses_the_tolerance_recorded_for_each_corpus_entry() {
    use wsi_rs_test_support::corpus::CorpusEntry;

    let entry = |format: &str, codec: &str, lossless: bool| CorpusEntry {
        alias: "fixture".into(),
        format: format.into(),
        codecs: vec![codec.into()],
        lossless,
        ..CorpusEntry::default()
    };
    let captures = |entry: &CorpusEntry, max_abs: u8, max_mean_abs: f64| {
        let mut reference = declared_capture();
        reference["metadata"]["benchmark"]["library"] = json!("openslide");
        reference["runs"][0]["workloads"][0]["checksum_sha256"] = json!("reference-pixels");
        let mut candidate = declared_capture();
        candidate["metadata"]["benchmark"]["library"] = json!("wsi_rs");
        candidate["slide_manifest"][0]["pixel_tolerance"] =
            serde_json::to_value(entry.pixel_tolerance()).unwrap();
        for capture in [&mut reference, &mut candidate] {
            capture["runs"][0]["format"] = json!(entry.format);
            capture["runs"][0]["benchmark_group"] = json!(entry.benchmark_group());
        }
        candidate["runs"][0]["workloads"][0]["n"] = json!(128);
        candidate["runs"][0]["pixel_comparison"] = json!({
            "reference_version": "4.0.1",
            "workloads": [{
                "name": "pan_trace_l0",
                "candidate_checksum_sha256": "pixels",
                "reference_checksum_sha256": "reference-pixels",
                "regions": 128,
                "max_abs": max_abs,
                "max_mean_abs": max_mean_abs,
                "alpha_exact": true,
            }],
        });
        (reference, candidate)
    };
    let gate = |entry: &CorpusEntry, max_abs: u8, max_mean_abs: f64| {
        let (reference, candidate) = captures(entry, max_abs, max_mean_abs);
        validate_cross_capture_checksums(&reference, &candidate)
    };

    let dicom_jpeg = entry("dicom", "jpeg-baseline", false);
    assert_eq!(dicom_jpeg.benchmark_group(), "dicom/jpeg-baseline");
    gate(&dicom_jpeg, 1, 0.05).expect("lossy DICOM JPEG gets the JPEG parity tolerance");
    assert!(gate(&dicom_jpeg, 2, 0.01).is_err());
    assert!(gate(&dicom_jpeg, 1, 0.051).is_err());

    let htj2k = entry("raw_jp2k", "htj2k", false);
    gate(&htj2k, 4, 1.0).expect("lossy HTJ2K gets the JPEG 2000 parity tolerance");
    assert!(gate(&htj2k, 5, 0.5).is_err());
    assert!(gate(&htj2k, 4, 1.01).is_err());

    let lossless = entry("raw_jp2k", "j2k", true);
    assert_eq!(lossless.benchmark_group(), "raw_jp2k/j2k");
    assert!(
        gate(&lossless, 1, 0.01).is_err(),
        "a lossless entry must match exactly"
    );

    // A capture written before tolerances were recorded keeps the rule it was
    // gated by, which allowed any `/j2k` group the JPEG 2000 tolerance.
    let (reference, mut legacy) = captures(&lossless, 1, 0.01);
    legacy["slide_manifest"][0]
        .as_object_mut()
        .unwrap()
        .remove("pixel_tolerance");
    validate_cross_capture_checksums(&reference, &legacy)
        .expect("legacy captures keep their benchmark-group tolerance");
}

#[test]
fn cross_capture_checksum_validation_rejects_unequal_geometry() {
    let capture = |bounds_x: i64| {
        json!({
            "schema_version": PERF_CAPTURE_SCHEMA_VERSION,
            "runs": [{
                "slide_path": "fixture.svs",
                "repeat_index": 0,
                "slide_sha256": "slide-hash",
                "level0_bounds": {"x": bounds_x, "y": 0, "width": 1000, "height": 800},
                "levels": [{"width": 1000, "height": 800, "downsample": 1.0}],
                "workloads": [{"name": "pan_trace_l0", "checksum_sha256": "same-pixels"}],
            }],
        })
    };

    let error = validate_cross_capture_checksums(&capture(0), &capture(1))
        .expect_err("different geometry must invalidate comparison");

    assert!(error.contains("geometry"), "{error}");
}

#[test]
fn cross_capture_checksum_validation_fails_closed_without_current_schema() {
    let legacy = json!({"runs": []});

    let error = validate_cross_capture_checksums(&legacy, &legacy)
        .expect_err("legacy captures cannot establish output parity");

    assert!(error.contains("requires schema_version"));
}

fn declared_capture() -> Value {
    json!({
        "schema_version": PERF_CAPTURE_SCHEMA_VERSION,
        "repeat_count": 1,
        "slide_manifest": [{"alias": "fixture"}],
        "metadata": {"benchmark": {
            "planned_workloads": ["pan_trace_l0"],
            "client_worker_matrix": [1],
        }},
        "runs": [{
            "slide_path": "fixture.svs",
            "slide_sha256": "slide-hash",
            "alias": "fixture",
            "format": "aperio",
            "benchmark_group": "aperio/jpeg",
            "repeat_index": 0,
            "worker_count": 1,
            "level0_bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
            "levels": [{"width": 1000, "height": 800, "downsample": 1.0}],
            "workloads": [{"name": "pan_trace_l0", "checksum_sha256": "pixels"}],
        }],
    })
}

#[test]
fn declared_plan_validation_rejects_malformed_declarations() {
    let invalid = [
        ("missing manifest", json!({})),
        ("empty manifest", {
            let mut capture = declared_capture();
            capture["slide_manifest"] = json!([]);
            capture
        }),
        ("duplicate alias", {
            let mut capture = declared_capture();
            capture["slide_manifest"] = json!([{"alias": "fixture"}, {"alias": "fixture"}]);
            capture
        }),
        ("empty workload", {
            let mut capture = declared_capture();
            capture["metadata"]["benchmark"]["planned_workloads"] = json!([""]);
            capture
        }),
        ("duplicate workload", {
            let mut capture = declared_capture();
            capture["metadata"]["benchmark"]["planned_workloads"] =
                json!(["pan_trace_l0", "pan_trace_l0"]);
            capture
        }),
        ("zero worker", {
            let mut capture = declared_capture();
            capture["metadata"]["benchmark"]["client_worker_matrix"] = json!([0]);
            capture
        }),
        ("duplicate worker", {
            let mut capture = declared_capture();
            capture["metadata"]["benchmark"]["client_worker_matrix"] = json!([1, 1]);
            capture
        }),
        ("zero repeats", {
            let mut capture = declared_capture();
            capture["repeat_count"] = json!(0);
            capture
        }),
    ];

    for (case, capture) in invalid {
        assert!(validate_declared_capture_plan(&capture).is_err(), "{case}");
    }
}

#[test]
fn declared_plan_validation_rejects_malformed_or_extra_run_cells() {
    for field in ["alias", "worker_count", "repeat_index", "workloads"] {
        let mut capture = declared_capture();
        capture["runs"][0]
            .as_object_mut()
            .expect("run")
            .remove(field);
        assert!(validate_declared_capture_plan(&capture).is_err(), "{field}");
    }

    let mut duplicate = declared_capture();
    duplicate["runs"][0]["workloads"] = json!([
        {"name": "pan_trace_l0", "checksum_sha256": "pixels"},
        {"name": "pan_trace_l0", "checksum_sha256": "pixels"},
    ]);
    assert!(validate_declared_capture_plan(&duplicate)
        .unwrap_err()
        .contains("duplicate declared"));

    let mut extra = declared_capture();
    extra["runs"][0]["workloads"][0]["name"] = json!("zoom_trace");
    assert!(validate_declared_capture_plan(&extra)
        .unwrap_err()
        .contains("missing declared"));
}

#[test]
fn worker_run_validation_checks_kind_engine_repeat_and_canonical_slide() {
    let slide = crate::commands::process::workspace_root().join("Cargo.toml");
    let canonical = slide.canonicalize().expect("canonical slide");
    let valid = || {
        json!({
            "schema_version": wsi_rs_perf::WORKER_SCHEMA_VERSION,
            "kind": "wsi-rs-perf-worker",
            "engine": "wsi_rs",
            "repeat_index": 2,
            "slide_path": canonical.display().to_string(),
            "slide_sha256": "b".repeat(64),
            "library_sha256": "a".repeat(64),
            "level0_bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
            "levels": [{"width": 1000, "height": 800, "downsample": 1.0}],
        })
    };
    assert!(validate_worker_run(&valid(), "wsi_rs", &slide, 2).is_ok());

    for field in ["slide_sha256", "library_sha256", "level0_bounds", "levels"] {
        let mut missing = valid();
        missing
            .as_object_mut()
            .expect("worker result")
            .remove(field);
        assert!(validate_worker_run(&missing, "wsi_rs", &slide, 2)
            .unwrap_err()
            .contains(field));
    }

    let mut stale_schema = valid();
    stale_schema["schema_version"] = json!(0);
    assert!(validate_worker_run(&stale_schema, "wsi_rs", &slide, 2)
        .unwrap_err()
        .contains("schema"));

    for (field, value) in [
        ("kind", json!("wrong")),
        ("engine", json!("openslide")),
        ("repeat_index", json!(3)),
        ("slide_path", json!("wrong")),
    ] {
        let mut run = valid();
        run[field] = value;
        assert!(
            validate_worker_run(&run, "wsi_rs", &slide, 2).is_err(),
            "{field}"
        );
    }
}

#[test]
fn checksum_maps_reject_missing_duplicate_and_changed_cells() {
    assert!(
        validate_capture_checksums(&json!({"schema_version": PERF_CAPTURE_SCHEMA_VERSION}))
            .is_err()
    );
    assert!(validate_capture_checksums(&json!({"schema_version": 1})).is_ok());

    let mut changed_slide = declared_capture();
    let mut repeat = changed_slide["runs"][0].clone();
    repeat["repeat_index"] = json!(1);
    repeat["slide_sha256"] = json!("other-hash");
    changed_slide["runs"]
        .as_array_mut()
        .expect("runs")
        .push(repeat);
    assert!(validate_capture_checksums(&changed_slide)
        .unwrap_err()
        .contains("slide contents changed"));

    let mut duplicate = declared_capture();
    let duplicate_run = duplicate["runs"][0].clone();
    duplicate["runs"]
        .as_array_mut()
        .expect("runs")
        .push(duplicate_run);
    assert!(
        validate_cross_capture_checksums(&duplicate, &declared_capture())
            .unwrap_err()
            .contains("duplicate required")
    );

    let missing = json!({"schema_version": PERF_CAPTURE_SCHEMA_VERSION, "runs": []});
    assert!(
        validate_cross_capture_checksums(&declared_capture(), &missing)
            .unwrap_err()
            .contains("second capture")
    );
    assert!(
        validate_cross_capture_checksums(&missing, &declared_capture())
            .unwrap_err()
            .contains("first capture")
    );
}
