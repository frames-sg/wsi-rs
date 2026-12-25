use std::ffi::OsString;

use super::*;

fn command_environment(
    command: &Command,
) -> std::collections::BTreeMap<OsString, Option<OsString>> {
    command
        .get_envs()
        .map(|(name, value)| (name.to_os_string(), value.map(OsStr::to_os_string)))
        .collect()
}

#[test]
fn worker_arguments_use_one_real_binary_for_both_engines() {
    let invocation = BenchInvocation {
        worker: PathBuf::from("/tmp/wsi-rs-perf"),
        library: PathBuf::from("/tmp/libopenslide.dylib"),
    };

    let args = worker_config(
        Engine::OpenSlide,
        &invocation,
        Path::new("/tmp/fixture.svs"),
        2,
        4_096,
        3,
        Some("zoom_trace"),
    )
    .to_args();

    assert_eq!(args[0], "--engine");
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--library", "/tmp/libopenslide.dylib"]));
    assert!(args.windows(2).any(|pair| pair == ["--repeat-index", "2"]));
    assert!(args.windows(2).any(|pair| pair == ["--workers", "3"]));
    assert!(args.windows(2).any(|pair| pair == ["--only", "zoom_trace"]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--require-version-prefix", "4.0.1"]));
}

#[test]
fn wsi_worker_arguments_omit_openslide_version_and_optional_workload() {
    let invocation = BenchInvocation {
        worker: PathBuf::from("/tmp/wsi-rs-perf"),
        library: PathBuf::from("/tmp/libshim.dylib"),
    };

    let args = worker_config(
        Engine::WsiRs,
        &invocation,
        Path::new("/tmp/fixture.svs"),
        0,
        DEFAULT_CACHE_BYTES,
        1,
        None,
    )
    .to_args();

    assert!(!args.iter().any(|arg| arg == "--only"));
    assert!(!args.iter().any(|arg| arg == "--require-version-prefix"));
    assert_eq!(WORKER_BINARY, "wsi-rs-perf");
    assert_eq!(required_version_prefix(Engine::WsiRs), None);
    assert_eq!(
        required_version_prefix(Engine::OpenSlide),
        Some(PINNED_OPENSLIDE_VERSION)
    );
}

#[test]
fn worker_configuration_round_trips_through_the_worker_parser() {
    let invocation = BenchInvocation {
        worker: PathBuf::from("/tmp/wsi-rs-perf"),
        library: PathBuf::from("/tmp/libopenslide.dylib"),
    };
    let config = worker_config(
        Engine::OpenSlide,
        &invocation,
        Path::new("/tmp/fixture.svs"),
        4,
        8_192,
        2,
        Some("pan_trace_l0"),
    );

    assert_eq!(WorkerConfig::parse(config.to_args()), Ok(config));
}

#[test]
fn wsi_rs_library_override_replaces_the_checkout_shim() {
    let target_dir = Path::new("/tmp/current-target");
    let detached = OsStr::new("/tmp/baseline/libwsi_rs_openslide_shim.dylib");

    assert_eq!(
        wsi_rs_library_candidate(target_dir, Some(detached)),
        PathBuf::from(detached)
    );
    assert_eq!(
        wsi_rs_library_candidate(target_dir, None),
        target_dir.join("release").join(shim_library_name())
    );
}

#[test]
fn worker_environment_equalizes_decode_cpu_concurrency() {
    let mut wsi_rs = Command::new("worker");
    let wsi_rs_control = configure_worker_environment(&mut wsi_rs, Engine::WsiRs, 8);
    let wsi_rs_env = command_environment(&wsi_rs);
    assert_eq!(
        wsi_rs_env.get(OsStr::new("RAYON_NUM_THREADS")),
        Some(&Some(OsString::from("8")))
    );
    assert_eq!(
        wsi_rs_env.get(OsStr::new("WSI_RS_SHIM_JP2K_CPU_THREADS")),
        Some(&Some(OsString::from("1")))
    );
    assert_eq!(wsi_rs_control["client_handles"], 8);
    assert_eq!(wsi_rs_control["legacy_per_handle_jp2k_threads"], 1);
    assert_eq!(wsi_rs_control["rayon_threads_process_wide"], 8);
    assert_eq!(wsi_rs_control["active_jp2k_thread_budget"], 8);
    assert_eq!(wsi_rs_control["enforced"], true);

    let mut openslide = Command::new("worker");
    let openslide_control = configure_worker_environment(&mut openslide, Engine::OpenSlide, 8);
    let openslide_env = command_environment(&openslide);
    assert_eq!(
        openslide_env.get(OsStr::new("RAYON_NUM_THREADS")),
        Some(&None)
    );
    assert_eq!(
        openslide_env.get(OsStr::new("WSI_RS_SHIM_JP2K_CPU_THREADS")),
        Some(&None)
    );
    assert_eq!(openslide_control["client_handles"], 8);
    assert_eq!(openslide_control["decoder_threads_per_handle"], 1);
    assert_eq!(openslide_control["active_decode_thread_budget"], 8);
    assert_eq!(openslide_control["enforced"], true);
}

#[test]
fn worker_paths_and_workspace_metadata_are_resolved_fail_closed() {
    let root = workspace_root();
    assert!(root.join("Cargo.toml").is_file());
    assert!(default_public_fixture().is_file());
    assert!(!shim_library_name().is_empty());
    assert!(!result_dir().as_os_str().is_empty());
    assert!(cache_bytes().is_ok_and(|bytes| bytes > 0));
    assert!(target_directory().expect("target directory").is_absolute());
    assert_eq!(
        cargo(),
        std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
    );

    let manifest = root.join("Cargo.toml");
    assert_eq!(
        canonical_file(&manifest, "fixture").expect("canonical fixture"),
        manifest.canonicalize().expect("canonical manifest")
    );
    assert!(canonical_file(Path::new("missing-library"), "fixture")
        .unwrap_err()
        .contains("is not a file"));
    let missing = explicit_openslide_library_from(None).unwrap_err();
    assert!(missing.contains("requires an exact"), "{missing}");
    assert!(
        missing.contains("WSI_RS_OPENSLIDE_LIBRARY (or OPENSLIDE_LIB_PATH)"),
        "{missing}"
    );
    assert_eq!(
        explicit_openslide_library_from(Some(manifest.clone())).expect("configured OpenSlide path"),
        manifest.canonicalize().expect("canonical manifest")
    );
}

#[test]
fn default_results_are_partitioned_by_host_commit_and_dirty_state() {
    assert_eq!(
        default_result_dir("Example Host.local", "abcdef0", Some(true)),
        PathBuf::from("bench/results/example-host-local/abcdef0-dirty")
    );
    assert_eq!(
        default_result_dir("wsl-host", "abc123", Some(false)),
        PathBuf::from("bench/results/wsl-host/abc123")
    );
    assert_eq!(
        default_result_dir("host", "unknown", None),
        PathBuf::from("bench/results/host/unknown-state-unknown")
    );
}

#[cfg(unix)]
#[test]
fn worker_process_failure_reports_engine_slide_and_repeat() {
    let invocation = BenchInvocation {
        worker: PathBuf::from("/usr/bin/false"),
        library: workspace_root().join("Cargo.toml"),
    };
    let error = run_bench(
        Engine::WsiRs,
        &invocation,
        Path::new("fixture.svs"),
        7,
        1_024,
        1,
        None,
    )
    .err()
    .expect("worker must fail");

    assert!(error.contains("wsi-rs-perf"));
    assert!(error.contains("fixture.svs"));
    assert!(error.contains("repeat 7"));
}

#[cfg(unix)]
#[test]
fn pixel_worker_protocol_preserves_the_reference_and_reports_failures() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let worker = dir.path().join("pixel-worker");
    let candidate = BenchInvocation {
        worker: worker.clone(),
        library: PathBuf::from("candidate library"),
    };
    let reference = BenchInvocation {
        worker: worker.clone(),
        library: PathBuf::from("reference library"),
    };
    let report = serde_json::json!({
        "reference_version": "4.0.1",
        "workloads": [{
            "name": "pan_trace_l0", "regions": 128,
            "candidate_checksum_sha256": "candidate pixels",
            "reference_checksum_sha256": "reference pixels",
            "max_abs": 1, "max_mean_abs": 0.01, "alpha_exact": true
        }]
    });
    std::fs::write(
        &worker,
        format!(
            r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
    case "$1" in
        --compare-library) reference="$2" ;;
        --library) candidate="$2" ;;
        --only) workload="$2" ;;
    esac
    shift 2
done
[ "$reference" = 'reference library' ] || exit 21
[ "$candidate" = 'candidate library' ] || exit 22
[ "$workload" = pan_trace_l0 ] || exit 23
[ "$RAYON_NUM_THREADS" = 1 ] || exit 24
cat <<'JSON'
{report}
JSON
"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
    let run = || {
        run_pixel_comparison(
            &candidate,
            &reference,
            Path::new("slide.svs"),
            1024,
            Some("pan_trace_l0"),
        )
    };
    let actual = run().unwrap();
    assert_eq!(serde_json::to_value(actual).unwrap(), report);

    std::fs::write(&worker, "#!/bin/sh\necho 'decode failed' >&2\nexit 2\n").unwrap();
    let error = run().unwrap_err();
    assert!(error.contains("slide.svs"));
    assert!(error.contains("decode failed"));
    std::fs::write(&worker, "#!/bin/sh\necho '{}'\n").unwrap();
    assert!(run().unwrap_err().contains("invalid pixel comparison"));
}
