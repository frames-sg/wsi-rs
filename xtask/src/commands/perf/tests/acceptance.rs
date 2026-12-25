use super::*;
use crate::commands::perf::PERF_CAPTURE_SCHEMA_VERSION;
use serde_json::{json, Value};

fn evaluate_openslide_acceptance(
    openslide: &Value,
    wsi_rs: &Value,
) -> Result<OpenSlideAcceptance, String> {
    super::evaluate_openslide_acceptance(
        &CaptureDocument::parse(openslide)?,
        &CaptureDocument::parse(wsi_rs)?,
    )
}

fn validate_declared_capture_plan(capture: &Value) -> Result<(), String> {
    super::validate_declared_capture_plan(&CaptureDocument::parse(capture)?)
}

fn validate_mandatory_acceptance_matrix(capture: &Value) -> Result<(), String> {
    super::validate_mandatory_acceptance_matrix(&CaptureDocument::parse(capture)?)
}

fn validate_cpu_decode_evidence(capture: &Value) -> Result<(), String> {
    super::validate_cpu_decode_evidence(&CaptureDocument::parse(capture)?)
}

fn validate_paired_run_order(capture: &Value) -> Result<(), String> {
    super::validate_paired_run_order(&CaptureDocument::parse(capture)?)
}

fn engine_capture(library: &str, p50: u64, p95: u64, p99: u64, rss: u64) -> Value {
    const SLIDES: [(&str, &str, &str); 7] = [
        ("svs-001", "aperio", "aperio/jpeg"),
        ("svs-jp2k-001", "aperio", "aperio/j2k"),
        ("ndpi-001", "ndpi", "ndpi/jpeg"),
        ("vms-001", "hamamatsu_vms", "hamamatsu_vms/jpeg"),
        ("leica-001", "leica", "leica/jpeg"),
        ("ventana-001", "ventana", "ventana/jpeg"),
        ("mirax-001", "mirax", "mirax/jpeg"),
    ];
    const WORKERS: [u64; 3] = [1, 2, 4];
    let mut runs = Vec::new();
    for (alias, format, benchmark_group) in SLIDES {
        for worker_count in WORKERS {
            for repeat_index in 0..5 {
                let engine_order = if repeat_index % 2 == 0 {
                    ["wsi_rs", "openslide"]
                } else {
                    ["openslide", "wsi_rs"]
                };
                let engine_position = engine_order
                    .iter()
                    .position(|engine| *engine == library)
                    .expect("known paired engine");
                let workloads = viewer_workloads()
                    .iter()
                    .copied()
                    .map(|name| {
                        json!({
                            "name": name,
                            "n": 128,
                            "p50_us": p50,
                            "p95_us": p95,
                            "p99_us": p99,
                            "mean_us": p50,
                            "checksum_sha256": format!("pixels-{alias}-{name}"),
                            "diagnostics": {
                                "device_decode": {
                                    "metal_batch_submissions": 0,
                                    "metal_single_decodes": 0,
                                    "cuda_decode_jobs": 0,
                                }
                            },
                        })
                    })
                    .collect::<Vec<_>>();
                runs.push(json!({
                    "slide_path": format!("{alias}.svs"),
                    "slide_sha256": format!("hash-{alias}"),
                    "alias": alias,
                    "format": format,
                    "benchmark_group": benchmark_group,
                    "repeat_index": repeat_index,
                    "worker_count": worker_count,
                    "engine_order": engine_order,
                    "engine_position": engine_position,
                    "peak_rss_bytes": rss,
                    "level0_bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
                    "levels": [{"width": 1000, "height": 800, "downsample": 1.0}],
                    "workloads": workloads,
                }));
            }
        }
    }
    json!({
        "schema_version": PERF_CAPTURE_SCHEMA_VERSION,
        "repeat_count": 5,
        "slide_manifest": SLIDES.into_iter().map(|(alias, format, benchmark_group)| json!({
            "path": format!("{alias}.svs"),
            "alias": alias,
            "format": format,
            "benchmark_group": benchmark_group,
        })).collect::<Vec<_>>(),
        "metadata": {
            "host": {
                "os": "macos",
                "arch": "aarch64",
                "cpu": "test-cpu",
                "gpu": "test-metal-gpu",
                "pinned_host_id": "test-metal-host",
            },
            "build": {
                "profile": "release",
                "features": ["metal"],
                "rustflags": null,
                "native_cpu_tuned": false,
            },
            "benchmark": {
                "library": library,
                "cache_bytes": 268_435_456,
                "planned_workloads": viewer_workloads(),
                "client_worker_matrix": WORKERS,
                "physical_core_count": 4,
                "internal_codec_thread_budget": {"enforced_by_harness": true},
            },
        },
        "runs": runs,
    })
}

#[test]
fn openslide_acceptance_rejects_a_complete_but_partial_headline_matrix() {
    let partial = |library| {
        let mut capture = engine_capture(library, 10_000, 20_000, 30_000, 1_000);
        capture["slide_manifest"]
            .as_array_mut()
            .expect("slide manifest")
            .retain(|slide| slide["alias"] == "svs-001");
        capture["runs"]
            .as_array_mut()
            .expect("runs")
            .retain(|run| run["alias"] == "svs-001");
        capture
    };
    let openslide = partial("openslide");
    let wsi_rs = partial("wsi_rs");

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("a declared subset must not certify the final acceptance gate");

    assert!(error.contains("mandatory OpenSlide aliases"), "{error}");
    assert!(error.contains("svs-jp2k-001"), "{error}");
}

#[test]
fn openslide_acceptance_rejects_relabelled_required_benchmark_groups() {
    let relabel = |library| {
        let mut capture = engine_capture(library, 10_000, 20_000, 30_000, 1_000);
        for slide in capture["slide_manifest"]
            .as_array_mut()
            .expect("slide manifest")
        {
            if slide["alias"] == "svs-jp2k-001" {
                slide["benchmark_group"] = json!("aperio/jpeg");
            }
        }
        for run in capture["runs"].as_array_mut().expect("runs") {
            if run["alias"] == "svs-jp2k-001" {
                run["benchmark_group"] = json!("aperio/jpeg");
            }
        }
        capture
    };

    let error = evaluate_openslide_acceptance(&relabel("openslide"), &relabel("wsi_rs"))
        .expect_err("required format groups must not be relabelled for headline weighting");

    assert!(error.contains("svs-jp2k-001"), "{error}");
    assert!(error.contains("aperio/j2k"), "{error}");
}

#[test]
fn openslide_acceptance_rejects_cross_host_or_unequal_cache_comparisons() {
    let openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    wsi_rs["metadata"]["host"]["cpu"] = json!("different-cpu");

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("cross-host results must not be interchangeable");
    assert!(error.contains("host metadata"), "{error}");

    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    wsi_rs["metadata"]["benchmark"]["cache_bytes"] = json!(1);
    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("unequal decoded-cache budgets must not be compared");
    assert!(error.contains("cache_bytes"), "{error}");

    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    wsi_rs["runs"][0]["schema_version"] = json!(wsi_rs_perf::WORKER_SCHEMA_VERSION);
    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("different worker protocols must not be compared");
    assert!(error.contains("worker schema"), "{error}");
}

#[test]
fn mandatory_matrix_requires_all_viewer_workloads_and_host_worker_counts() {
    let mut missing_workload = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    missing_workload["metadata"]["benchmark"]["planned_workloads"]
        .as_array_mut()
        .expect("planned workloads")
        .retain(|workload| workload != "cache_pressure_l0");
    for run in missing_workload["runs"].as_array_mut().expect("runs") {
        run["workloads"]
            .as_array_mut()
            .expect("workloads")
            .retain(|workload| workload["name"] != "cache_pressure_l0");
    }
    validate_declared_capture_plan(&missing_workload).expect("internally complete subset");
    assert!(validate_mandatory_acceptance_matrix(&missing_workload)
        .unwrap_err()
        .contains("cache_pressure_l0"));

    let mut missing_worker = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    missing_worker["metadata"]["benchmark"]["client_worker_matrix"] = json!([1, 2]);
    missing_worker["runs"]
        .as_array_mut()
        .expect("runs")
        .retain(|run| run["worker_count"] != 4);
    validate_declared_capture_plan(&missing_worker).expect("internally complete worker subset");
    assert!(validate_mandatory_acceptance_matrix(&missing_worker)
        .unwrap_err()
        .contains("[4]"));
}

#[test]
fn openslide_acceptance_requires_parity_and_treats_two_x_as_evidence() {
    let openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let twice_as_fast = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_200);

    let report =
        evaluate_openslide_acceptance(&openslide, &twice_as_fast).expect("comparable captures");

    assert_eq!(report.headline_ratio, 0.5);
    assert!(report.failures.is_empty());

    let evidence_only = engine_capture("wsi_rs", 6_000, 10_000, 15_000, 1_200);
    let report =
        evaluate_openslide_acceptance(&openslide, &evidence_only).expect("comparable captures");
    assert!(report.failures.is_empty());

    let too_slow = engine_capture("wsi_rs", 10_600, 21_200, 31_800, 1_200);
    let report = evaluate_openslide_acceptance(&openslide, &too_slow).expect("comparable captures");
    assert!(report
        .failures
        .iter()
        .any(|failure| failure.contains("geometric-mean")));

    let too_much_memory = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_201);
    let report =
        evaluate_openslide_acceptance(&openslide, &too_much_memory).expect("comparable captures");
    assert!(report
        .failures
        .iter()
        .any(|failure| failure.contains("peak RSS")));
}

#[test]
fn openslide_acceptance_fails_closed_without_peak_rss_measurements() {
    let openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    for run in wsi_rs["runs"].as_array_mut().expect("runs") {
        run.as_object_mut()
            .expect("run object")
            .remove("peak_rss_bytes");
    }

    let report =
        evaluate_openslide_acceptance(&openslide, &wsi_rs).expect("otherwise comparable captures");

    assert!(report
        .failures
        .iter()
        .any(|failure| failure.contains("peak RSS measurements are missing")));
}

fn first_jp2k_run(capture: &mut Value) -> &mut Value {
    capture["runs"]
        .as_array_mut()
        .expect("runs")
        .iter_mut()
        .find(|run| run["benchmark_group"] == "aperio/j2k")
        .expect("JP2K run")
}

#[test]
fn openslide_acceptance_accepts_cpu_only_and_gpu_feature_builds() {
    for features in [json!([]), json!(["metal"]), json!(["cuda"])] {
        let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
        let mut wsi_rs = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
        openslide["metadata"]["build"]["features"] = features.clone();
        wsi_rs["metadata"]["build"]["features"] = features.clone();

        let acceptance = evaluate_openslide_acceptance(&openslide, &wsi_rs)
            .unwrap_or_else(|error| panic!("features={features}: {error}"));

        assert!(acceptance.failures.is_empty(), "features={features}");
    }
}

#[test]
fn openslide_acceptance_fails_closed_without_device_decode_telemetry() {
    let openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
    for workload in first_jp2k_run(&mut wsi_rs)["workloads"]
        .as_array_mut()
        .expect("workloads")
    {
        workload["diagnostics"] = json!({});
    }

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("a run without device telemetry must fail closed");

    assert!(error.contains("lacks device_decode telemetry"), "{error}");
}

#[test]
fn cpu_decode_evidence_rejects_any_gpu_decode() {
    for counter in [
        "metal_batch_submissions",
        "metal_single_decodes",
        "cuda_decode_jobs",
    ] {
        let mut capture = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
        // GPU decodes in non-viewer workloads also invalidate the run.
        let workloads = first_jp2k_run(&mut capture)["workloads"]
            .as_array_mut()
            .expect("workloads");
        let mut decoded = workloads[0].clone();
        decoded["name"] = json!("large_region_l0");
        decoded["diagnostics"]["device_decode"][counter] = json!(1);
        workloads.push(decoded);

        let error = validate_cpu_decode_evidence(&capture).expect_err("GPU decode must fail");

        assert!(error.contains("workload=large_region_l0"), "{error}");
        assert!(error.contains(&format!("{counter}=1")), "{error}");
    }
}

#[test]
fn cpu_decode_evidence_rejects_malformed_counters() {
    for malformed in [
        json!({}),
        json!([0]),
        json!({"metal_batch_submissions": "0"}),
    ] {
        let mut capture = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
        first_jp2k_run(&mut capture)["workloads"][0]["diagnostics"]["device_decode"] =
            malformed.clone();

        assert!(
            validate_cpu_decode_evidence(&capture).is_err(),
            "{malformed} must not count as evidence"
        );
    }
}

#[test]
fn cpu_decode_evidence_ignores_non_decode_workloads() {
    let mut capture = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
    first_jp2k_run(&mut capture)["workloads"]
        .as_array_mut()
        .expect("workloads")
        .push(json!({"name": "open_latency", "n": 10}));

    validate_cpu_decode_evidence(&capture).expect("metadata-only work does not decode tiles");
}

#[test]
fn openslide_acceptance_rejects_missing_mandatory_tail_metrics() {
    let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    for capture in [&mut openslide, &mut wsi_rs] {
        for run in capture["runs"].as_array_mut().expect("runs") {
            let workload = run["workloads"]
                .as_array_mut()
                .expect("workloads")
                .iter_mut()
                .find(|workload| workload["name"] == "viewport_region_l2")
                .expect("viewport workload");
            workload
                .as_object_mut()
                .expect("workload object")
                .remove("p99_us");
        }
    }

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("missing p99 must not be silently omitted");

    assert!(error.contains("viewport_region_l2"), "{error}");
    assert!(error.contains("p99_us"), "{error}");
}

#[test]
fn openslide_acceptance_fails_when_codec_threads_are_observational_only() {
    let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    openslide["metadata"]["benchmark"]["internal_codec_thread_budget"] = json!({
        "enforced_by_harness": false,
    });
    let wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);

    let report = evaluate_openslide_acceptance(&openslide, &wsi_rs).expect("comparable captures");

    assert!(report
        .failures
        .iter()
        .any(|failure| failure.contains("not equalized")));
}

#[test]
fn openslide_acceptance_fails_closed_when_codec_controls_are_missing() {
    let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    openslide["metadata"]["benchmark"]
        .as_object_mut()
        .expect("benchmark metadata")
        .remove("internal_codec_thread_budget");
    let wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);

    let report = evaluate_openslide_acceptance(&openslide, &wsi_rs).expect("comparable captures");

    assert!(report
        .failures
        .iter()
        .any(|failure| failure.contains("not equalized")));
}

#[test]
fn openslide_acceptance_rejects_a_workload_missing_from_both_captures() {
    let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    for capture in [&mut openslide, &mut wsi_rs] {
        for run in capture["runs"].as_array_mut().expect("runs") {
            run["workloads"]
                .as_array_mut()
                .expect("workloads")
                .retain(|workload| workload["name"] != "zoom_trace");
        }
    }

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("symmetric workload omission must fail closed");

    assert!(error.contains("missing declared cell"), "{error}");
    assert!(error.contains("workload=zoom_trace"), "{error}");
}

#[test]
fn openslide_acceptance_rejects_a_worker_count_missing_from_both_captures() {
    let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    for capture in [&mut openslide, &mut wsi_rs] {
        capture["runs"]
            .as_array_mut()
            .expect("runs")
            .retain(|run| run["worker_count"] != 2);
    }

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("symmetric worker omission must fail closed");

    assert!(error.contains("missing declared cell"), "{error}");
    assert!(error.contains("workers=2"), "{error}");
}

#[test]
fn openslide_acceptance_rejects_a_repeat_missing_from_both_captures() {
    let mut openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    for capture in [&mut openslide, &mut wsi_rs] {
        capture["repeat_count"] = json!(6);
    }

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("symmetric repeat omission must fail closed");

    assert!(error.contains("missing declared cell"), "{error}");
    assert!(error.contains("repeat=5"), "{error}");
}

#[test]
fn openslide_acceptance_requires_exactly_five_complete_repeats() {
    let with_repeats = |library: &str, repeats: u64| {
        let mut capture = engine_capture(library, 10_000, 20_000, 30_000, 1_000);
        let runs = capture["runs"].as_array_mut().expect("runs");
        let sixth = runs
            .iter()
            .filter(|run| run["repeat_index"] == 3)
            .cloned()
            .map(|mut run| {
                run["repeat_index"] = json!(5);
                run
            })
            .collect::<Vec<_>>();
        runs.extend(sixth);
        runs.retain(|run| run["repeat_index"].as_u64().expect("repeat index") < repeats);
        capture["repeat_count"] = json!(repeats);
        validate_declared_capture_plan(&capture).expect("internally complete repeats");
        capture
    };

    evaluate_openslide_acceptance(&with_repeats("openslide", 5), &with_repeats("wsi_rs", 5))
        .expect("five repeats");
    for repeats in [4, 6] {
        let error = evaluate_openslide_acceptance(
            &with_repeats("openslide", repeats),
            &with_repeats("wsi_rs", repeats),
        )
        .expect_err("only five repeats may be gated");

        assert!(error.contains("exactly 5"), "{error}");
        assert!(error.contains(&format!("found {repeats}")), "{error}");
    }
}

#[test]
fn cache_pressure_is_a_headline_and_critical_viewer_cell() {
    let openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    for run in wsi_rs["runs"].as_array_mut().expect("runs") {
        for workload in run["workloads"].as_array_mut().expect("workloads") {
            if workload["name"] == "cache_pressure_l0" {
                workload["p50_us"] = json!(10_600);
                workload["p95_us"] = json!(21_200);
                workload["p99_us"] = json!(31_800);
            }
        }
    }

    let report = evaluate_openslide_acceptance(&openslide, &wsi_rs).expect("comparable captures");

    assert_eq!(report.headline_cells, 147);
    assert!(report
        .failures
        .iter()
        .any(|failure| failure.contains("cache_pressure_l0")));
}

#[test]
fn openslide_headline_weights_formats_before_slides() {
    let summaries = [
        headline_summary("aperio/jpeg", 0.25),
        headline_summary("aperio/jpeg", 0.25),
        headline_summary("ndpi/jpeg", 1.0),
    ];
    let (ratio, _) = headline_viewer_ratio(&summaries).expect("headline ratio");

    assert!((ratio - 0.5).abs() < f64::EPSILON);
}

#[test]
fn openslide_headline_weights_aperio_codecs_as_separate_groups() {
    let summaries = [
        headline_summary("aperio/jpeg", 0.25),
        headline_summary("aperio/jpeg", 0.25),
        headline_summary("aperio/j2k", 1.0),
    ];
    let (ratio, _) = headline_viewer_ratio(&summaries).expect("headline ratio");

    assert!((ratio - 0.5).abs() < f64::EPSILON);
}

#[test]
fn openslide_comparison_rejects_a_missing_worker_cell() {
    let openslide = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    let mut wsi_rs = engine_capture("wsi_rs", 5_000, 10_000, 15_000, 1_000);
    wsi_rs["runs"]
        .as_array_mut()
        .expect("runs")
        .retain(|run| !(run["alias"] == "svs-001" && run["worker_count"] == 2));

    let error = evaluate_openslide_acceptance(&openslide, &wsi_rs)
        .expect_err("missing required worker cell must fail closed");

    assert!(error.contains("missing declared"), "{error}");
    assert!(error.contains("workers=2"), "{error}");
}

fn headline_summary(benchmark_group: &str, ratio: f64) -> super::super::comparison::MetricSummary {
    super::super::comparison::MetricSummary {
        cell: super::super::comparison::MetricKey {
            slide_path: "fixture.svs".into(),
            alias: "fixture".into(),
            format: "fixture".into(),
            benchmark_group: benchmark_group.into(),
            workload: "pan_trace_l0".into(),
            worker_count: 1,
            metric: "p50_us",
        },
        comparable_runs: 3,
        regressed_runs: 0,
        median_before: 10_000,
        median_after: (10_000.0 * ratio) as u64,
        ratio,
    }
}

fn record_three_way_order(capture: &mut Value, library: &str) {
    for run in capture["runs"].as_array_mut().expect("runs") {
        let repeat = run["repeat_index"].as_u64().expect("repeat index");
        let order = if repeat % 2 == 0 {
            ["wsi_rs", "openslide", "wsi_rs_previous"]
        } else {
            ["wsi_rs_previous", "openslide", "wsi_rs"]
        };
        run["engine_order"] = json!(order);
        run["engine_position"] = json!(order
            .iter()
            .position(|engine| *engine == library)
            .expect("engine in order"));
    }
}

#[test]
fn paired_run_order_accepts_the_three_way_interleaving() {
    for library in ["wsi_rs", "openslide"] {
        let mut capture = engine_capture(library, 10_000, 20_000, 30_000, 1_000);
        validate_paired_run_order(&capture).expect("two-engine order");
        record_three_way_order(&mut capture, library);
        validate_paired_run_order(&capture).expect("three-engine order");
    }
}

#[test]
fn paired_run_order_rejects_mixed_reversed_or_mispositioned_runs() {
    let mut mixed = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
    record_three_way_order(&mut mixed, "wsi_rs");
    let first_two_engine =
        engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000)["runs"][0].clone();
    mixed["runs"][0] = first_two_engine;
    assert!(validate_paired_run_order(&mixed)
        .unwrap_err()
        .contains("mixes two-engine and three-engine"));

    let mut reversed = engine_capture("wsi_rs", 10_000, 20_000, 30_000, 1_000);
    reversed["runs"][0]["engine_order"] = json!(["openslide", "wsi_rs"]);
    assert!(validate_paired_run_order(&reversed)
        .unwrap_err()
        .contains("has engine_order"));

    let mut mispositioned = engine_capture("openslide", 10_000, 20_000, 30_000, 1_000);
    record_three_way_order(&mut mispositioned, "openslide");
    mispositioned["runs"][0]["engine_position"] = json!(0);
    assert!(validate_paired_run_order(&mispositioned)
        .unwrap_err()
        .contains("engine_position"));
}
