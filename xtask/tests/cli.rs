use std::process::Command;

fn xtask() -> Command {
    Command::new(env!("CARGO_BIN_EXE_xtask"))
}

#[test]
fn help_is_the_default_and_explicit_success_path() {
    for arguments in [Vec::<&str>::new(), vec!["help"], vec!["--help"]] {
        let output = xtask().args(arguments).output().unwrap();
        assert!(output.status.success());
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains("usage: cargo xtask <task>"));
        assert!(stdout.contains("perf-capture-pair"));
    }
}

#[test]
fn unknown_task_returns_a_diagnostic_failure() {
    let output = xtask().arg("not-a-real-task").output().unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("xtask failed: unknown task `not-a-real-task`"));
}

#[cfg(unix)]
mod unix {
    use std::ffi::OsString;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::*;

    /// Makes the fake cargo list the ignored tests that the corpus runs select. Handwritten, so a
    /// run that selects a renamed or unlisted test fails.
    const CORPUS_LISTING: &str = r#"
case "$*" in
    *"--list"*) printf '%s: test\n' \
        public_brightfield_color_sanity_svs_ndpi_dicom \
        svs_and_ndpi_overview_color_matches_openslide \
        public_argos_slides_expose_sparse_pyramids_z_planes_and_associated_images \
        public_huron_jpeg_and_uncompressed_slides_decode_with_associated_images \
        local_huron_uncompressed_tiles_pass_through_at_their_locations \
        preflight \
        j2k_cpu_vs_reference_within_tolerance \
        dicom_public_corpus_decodes_with_wsi_rs \
        dicom_public_corpus_matches_openslide_within_tolerance \
        aperio_jpeg_probe \
        aperio_jpeg_other_probe \
        aperio_jp2k_probe \
        fixture::opens_public_dicom_folder_and_member_with_matching_levels_when_available \
        fixture::opens_olympus_vsi_when_corpus_is_available \
        vendor_native_pixels_match_independent_reference;;
esac
"#;

    struct FakeRepository {
        _directory: tempfile::TempDir,
        _tools: tempfile::TempDir,
        _log: tempfile::NamedTempFile,
        root: PathBuf,
        cargo: PathBuf,
        path: OsString,
        log_path: PathBuf,
    }

    impl FakeRepository {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let tools = tempfile::tempdir().unwrap();
            let log = tempfile::NamedTempFile::new().unwrap();
            let root = directory.path().to_path_buf();

            fs::create_dir_all(root.join("api")).unwrap();
            fs::create_dir_all(root.join("fuzz")).unwrap();
            fs::create_dir_all(root.join("scripts")).unwrap();
            fs::create_dir_all(root.join("src")).unwrap();
            fs::create_dir_all(root.join("target")).unwrap();
            fs::write(
                root.join("Cargo.toml"),
                "[package]\nname = \"wsi-rs\"\nversion = \"0.8.1\"\n",
            )
            .unwrap();
            fs::write(root.join("Cargo.lock"), "root-lock\n").unwrap();
            fs::write(root.join("fuzz/Cargo.lock"), "fuzz-lock\n").unwrap();
            fs::write(
                root.join("src/lib.rs"),
                "#[cfg(feature = \"fuzzing\")]\nfn fuzz_only() {}\n",
            )
            .unwrap();
            for snapshot in [
                "api/wsi-rs-public-api.txt",
                "api/wsi-rs-public-api-cuda.txt",
                "api/wsi-rs-public-api-metal.txt",
            ] {
                fs::write(root.join(snapshot), "API surface\n").unwrap();
            }
            fs::write(root.join("lcov.info"), complete_lcov()).unwrap();

            let tool_script = "#!/bin/sh\n\
                printf '%s %s\\n' \"$0\" \"$*\" >> \"$XTASK_FAKE_LOG\"\n\
                if [ \"$(basename \"$0\")\" = rustup ]; then printf 'API surface\\n'; fi\n";
            for tool in ["cargo", "cargo-machete", "rustup", "typos"] {
                write_executable(&tools.path().join(tool), tool_script);
            }
            write_executable(
                &root.join("scripts/check-semver.sh"),
                "#!/bin/sh\nprintf 'semver %s\\n' \"$*\" >> \"$XTASK_FAKE_LOG\"\n",
            );

            git(&root, &["init", "--quiet"]);
            git(&root, &["add", "."]);
            git(
                &root,
                &[
                    "-c",
                    "user.name=xtask-test",
                    "-c",
                    "user.email=xtask@example.invalid",
                    "commit",
                    "--quiet",
                    "--no-gpg-sign",
                    "-m",
                    "fixture",
                ],
            );

            let path = std::env::join_paths(std::iter::once(tools.path().to_path_buf()).chain(
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
            ))
            .unwrap();
            Self {
                cargo: tools.path().join("cargo"),
                log_path: log.path().to_path_buf(),
                _directory: directory,
                _tools: tools,
                _log: log,
                root,
                path,
            }
        }

        fn run(&self, task: &str, arguments: &[&str]) -> std::process::Output {
            self.command().arg(task).args(arguments).output().unwrap()
        }

        fn command(&self) -> Command {
            let mut command = xtask();
            command
                .current_dir(&self.root)
                .env("CARGO", &self.cargo)
                .env("PATH", &self.path)
                .env("XTASK_FAKE_LOG", &self.log_path)
                .env_remove("WSI_RS_UPDATE_PUBLIC_API")
                .env_remove("WSI_RS_PARITY_ALIASES")
                .env_remove("WSI_RS_RC_OPENSLIDE_CAPTURE")
                .env_remove("WSI_RS_RC_PREVIOUS_CAPTURE")
                .env_remove("WSI_RS_RC_CURRENT_CAPTURE");
            command
        }
    }

    #[test]
    fn paired_capture_interleaves_optional_baseline_and_keeps_outputs_separate() {
        let fixture = FakeRepository::new();
        let target = fixture.root.join("target");
        let results = fixture.root.join("results");
        let manifest = fixture.root.join("slides.toml");
        fs::write(&manifest, "[[slide]]\nalias='fixture'\nformat='aperio'\npath='tests/fixtures/jp2k/rgb_nomct.j2k'\nmust_decode=['cpu']\n").unwrap();
        fs::create_dir_all(target.join("release")).unwrap();
        for name in ["current", "openslide", "previous"] {
            fs::write(fixture.root.join(name), name).unwrap();
        }
        let worker_log = fixture.root.join("workers.log");
        let script = r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
    case "$1" in
        --engine) engine=$2;;
        --library) library=$2;;
        --slide) slide=$2;;
        --repeat-index) repeat=$2;;
        --workers) workers=$2;;
        --compare-library) comparison=$2;;
    esac
    shift 2
done
if [ -n "$comparison" ]; then
    printf '%s\n' '{"reference_version":"4.0.1","workloads":[]}'
    exit 0
fi
printf '%s %s %s\n' "$repeat" "$workers" "${library##*/}" >> "$XTASK_WORKER_LOG"
cat <<EOF
{"schema_version":SCHEMA,"kind":"wsi-rs-perf-worker","engine":"$engine",
"library_path":"$library","library_sha256":"DIGEST","library_version":"test",
"slide_path":"$slide","slide_sha256":"DIGEST","repeat_index":$repeat,
"cache_bytes":268435456,"worker_count":$workers,
"level0_bounds":{"x":0,"y":0,"width":8,"height":8},
"levels":[{"width":8,"height":8,"downsample":1.0}],
"workloads":[{"name":"pan_trace_l0","n":1,"samples_us":[1],
"p50_us":1,"p95_us":1,"p99_us":1,"mean_us":1,"bytes_read":4,
"workers":$workers,"effective_elapsed_us":1,"throughput_bytes_per_second":4000000,
"checksum_sha256":"DIGEST"}]}
EOF
"#
        .replace("SCHEMA", &wsi_rs_perf::WORKER_SCHEMA_VERSION.to_string())
        .replace("DIGEST", &"a".repeat(64));
        write_executable(&target.join("release/wsi-rs-perf"), &script);

        for with_previous in [false, true] {
            fs::write(&worker_log, "").unwrap();
            let label = if with_previous { "triple" } else { "pair" };
            let mut command = fixture.command();
            command
                .args(["perf-capture-pair", label, "fixture"])
                .env("CARGO_TARGET_DIR", &target)
                .env("WSI_RS_PERF_MANIFEST", &manifest)
                .env("WSI_RS_PERF_RESULTS_DIR", &results)
                .env("WSI_RS_PERF_WORKERS", "1,2")
                .env("WSI_RS_PERF_REPEATS", "5")
                .env("WSI_RS_PERF_ONLY", "pan_trace_l0")
                .env("WSI_RS_PERF_CACHE_BYTES", "268435456")
                .env("WSI_RS_BENCH_WSI_RS_LIBRARY", fixture.root.join("current"))
                .env("WSI_RS_OPENSLIDE_LIBRARY", fixture.root.join("openslide"))
                .env("XTASK_WORKER_LOG", &worker_log)
                .env_remove("WSI_RS_BENCH_PREVIOUS_LIBRARY");
            if with_previous {
                command.env(
                    "WSI_RS_BENCH_PREVIOUS_LIBRARY",
                    fixture.root.join("previous"),
                );
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let mut expected = Vec::new();
            for repeat in 0..5 {
                let mut order = vec!["current", "openslide"];
                if with_previous {
                    order.push("previous");
                }
                if repeat % 2 != 0 {
                    order.reverse();
                }
                for workers in [1, 2] {
                    expected.extend(
                        order
                            .iter()
                            .map(|name| format!("{repeat} {workers} {name}")),
                    );
                }
            }
            assert_eq!(
                fs::read_to_string(&worker_log)
                    .unwrap()
                    .lines()
                    .collect::<Vec<_>>(),
                expected
            );
            for (suffix, library, engine) in [
                ("wsi_rs", "current", "wsi_rs"),
                ("openslide", "openslide", "openslide"),
                ("previous", "previous", "wsi_rs_previous"),
            ] {
                let path = results.join(format!("{label}-{suffix}.json"));
                if suffix == "previous" && !with_previous {
                    assert!(!path.exists());
                    continue;
                }
                let capture: serde_json::Value =
                    serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
                let runs = capture["runs"].as_array().unwrap();
                assert_eq!(runs.len(), 10);
                assert!(
                    runs.iter()
                        .all(|run| Path::new(run["library_path"].as_str().unwrap())
                            .ends_with(library))
                );
                assert_eq!(
                    runs.iter()
                        .filter(|run| run.get("pixel_comparison").is_some())
                        .count(),
                    usize::from(suffix == "wsi_rs")
                );
                for run in runs {
                    let mut order = vec!["wsi_rs", "openslide"];
                    if with_previous {
                        order.push("wsi_rs_previous");
                    }
                    if run["repeat_index"].as_u64().unwrap() % 2 != 0 {
                        order.reverse();
                    }
                    assert_eq!(run["engine_order"], serde_json::json!(order));
                    assert_eq!(
                        run["engine_position"],
                        serde_json::json!(order.iter().position(|name| *name == engine).unwrap())
                    );
                }
                let metadata = &capture["metadata"];
                if suffix == "previous" {
                    assert!(metadata.get("git").is_none());
                    assert!(metadata["benchmark"]
                        .get("rust_codec_dependencies")
                        .is_none());
                    assert!(Path::new(
                        metadata["previous_release"]["library_path"]
                            .as_str()
                            .unwrap()
                    )
                    .ends_with("previous"));
                } else {
                    assert!(metadata["git"].is_object());
                }
            }
        }
    }

    #[test]
    fn explicit_suites_reject_missing_tests_and_invalid_arguments() {
        let fixture = FakeRepository::new();
        let output = fixture.run("conformance-test", &["czi"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("matched no tests"));
        let log = fs::read_to_string(&fixture.log_path).unwrap();
        assert!(log.contains("--ignored --list"));
        assert!(!log.contains("--exact"));

        for (task, arguments, diagnostic) in [
            ("conformance-test", vec![], "usage:"),
            (
                "conformance-test",
                vec!["unknown"],
                "unknown conformance suite",
            ),
            ("perf-experiment", vec![], "usage:"),
            (
                "perf-experiment",
                vec!["unknown"],
                "unknown performance experiment",
            ),
        ] {
            fs::write(&fixture.log_path, "").unwrap();
            let output = fixture.run(task, &arguments);
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic));
            assert!(fs::read_to_string(&fixture.log_path).unwrap().is_empty());
        }
    }

    #[test]
    fn conformance_suites_select_exact_tests_and_required_features() {
        enum Pick {
            Prefix(&'static str),
            Exact(&'static str),
            All,
        }
        let suites = [
            (
                "czi",
                vec![
                    ("--lib", Pick::Prefix("uncompressed_sentinel_")),
                    ("--test zeiss_czi", Pick::Prefix("real_jpegxr_czi_")),
                ],
                None,
            ),
            (
                "vendor",
                vec![(
                    "--test vendor_reference",
                    Pick::Prefix("vendor_native_pixels_"),
                )],
                None,
            ),
            ("zvi-variants", vec![("--test zeiss_zvi", Pick::All)], None),
            (
                "vmu",
                vec![("--test hamamatsu_vmu", Pick::Prefix("vmu_"))],
                Some("parity-openslide"),
            ),
            (
                "openslide",
                vec![
                    (
                        "--test openslide_compare",
                        Pick::Prefix("compare_against_openslide_"),
                    ),
                    (
                        "--test openslide_compare",
                        Pick::Prefix("aperio_jpeg_rgb_pyramid_"),
                    ),
                ],
                None,
            ),
            (
                "metal-color",
                vec![("--lib", Pick::Prefix("all_ycbcr8_values_"))],
                Some("metal"),
            ),
            (
                "metal-edges",
                vec![(
                    "--test metal_edge_conformance",
                    Pick::Prefix("configured_wsi_edges_"),
                )],
                Some("metal"),
            ),
            (
                "local-htj2k",
                vec![("--lib", Pick::Exact("local_htj2k_device_pixels_match_cpu"))],
                Some("metal"),
            ),
            (
                "legacy-slides",
                [
                    "opens_wrapped_first_ifd_ndpi_when_corpus_is_available",
                    "opens_legacy_wrapped_offset_ndpi_when_corpus_is_available",
                    "opens_dissimilar_leica_scenes_when_corpus_is_available",
                    "opens_fluorescence_leica_channels_when_corpus_is_available",
                    "opens_3dhistech_split_sparse_level_when_corpus_is_available",
                ]
                .into_iter()
                .map(|name| ("--lib", Pick::Exact(name)))
                .chain([("--test real_wsi_behavior", Pick::Prefix("hamamatsu1_"))])
                .collect(),
                None,
            ),
            (
                "ome-tiff",
                vec![(
                    "--lib",
                    Pick::Exact("opens_ome_tiff_sub_ifd_pyramid_when_corpus_is_available"),
                )],
                None,
            ),
        ];
        for (suite, selections, features) in suites {
            let fixture = FakeRepository::new();
            let mut listed = vec!["unrelated::test".to_string()];
            for (_, pick) in &selections {
                match pick {
                    Pick::Prefix(prefix) => listed.push(format!("fixture::{prefix}probe")),
                    Pick::Exact(name) => {
                        listed.push(format!("fixture::{name}"));
                        listed.push(format!("fixture::{name}_variant"));
                    }
                    Pick::All => listed.push("fixture::any_probe".to_string()),
                }
            }
            let listing = listed
                .iter()
                .map(|name| format!("'{name}: test'"))
                .collect::<Vec<_>>()
                .join(" ");
            let script = format!(
                "{}\ncase \"$*\" in *\"--list\"*) printf '%s\\n' {listing};; esac\n\
                 [ -z \"$WSI_RS_VMU_SHIM_LIBRARY\" ] || printf 'shim %s\\n' \"$WSI_RS_VMU_SHIM_LIBRARY\" >> \"$XTASK_FAKE_LOG\"\n",
                fs::read_to_string(&fixture.cargo).unwrap()
            );
            write_executable(&fixture.cargo, &script);
            let target_dir = fixture.root.join("target");
            let output = fixture
                .command()
                .env("CARGO_TARGET_DIR", &target_dir)
                .env_remove("WSI_RS_VMU_SHIM_LIBRARY")
                .env_remove("WSI_RS_PERF_GPU_FEATURE")
                .args(["conformance-test", suite])
                .output()
                .unwrap();
            let log = fs::read_to_string(&fixture.log_path).unwrap();
            if features == Some("metal") && !cfg!(target_os = "macos") {
                assert!(!output.status.success(), "{suite}");
                assert!(String::from_utf8_lossy(&output.stderr)
                    .contains("requires a macOS Metal runtime"));
                assert!(log.is_empty());
                continue;
            }
            assert!(
                output.status.success(),
                "{suite}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            // One build line, then the shim path on both the list and run invocations.
            let shim_lines = if suite == "vmu" {
                let library = if cfg!(target_os = "macos") {
                    "libwsi_rs_openslide_shim.dylib"
                } else {
                    "libwsi_rs_openslide_shim.so"
                };
                let shim = target_dir.join("release").join(library);
                assert!(
                    log.starts_with(&format!(
                        "{} build --locked --release -p wsi-rs-openslide-shim --features route-telemetry\n",
                        fixture.cargo.display()
                    )),
                    "{suite}: {log}"
                );
                assert_eq!(
                    log.matches(&format!("shim {}\n", shim.display())).count(),
                    2,
                    "{suite}: {log}"
                );
                3
            } else {
                0
            };
            let features = features.map_or(String::new(), |value| format!(" --features {value}"));
            let mut expected_lines = shim_lines;
            for (target, pick) in &selections {
                assert!(
                    log.contains(&format!(
                        "test --locked {target}{features} -- --ignored --list\n"
                    )),
                    "{suite}: {log}"
                );
                let runs = match pick {
                    Pick::Prefix(prefix) => vec![format!("fixture::{prefix}probe")],
                    Pick::Exact(name) => vec![format!("fixture::{name}")],
                    Pick::All => listed.clone(),
                };
                expected_lines += 1 + runs.len();
                for name in runs {
                    assert!(
                        log.contains(&format!(
                            "test --locked {target}{features} -- {name} --exact --ignored --test-threads=1\n"
                        )),
                        "{suite}: {log}"
                    );
                }
            }
            assert_eq!(log.lines().count(), expected_lines, "{suite}: {log}");
            assert!(!log.contains("_variant --exact"), "{suite}: {log}");
        }
    }

    #[test]
    fn performance_experiments_use_release_mode_and_explicit_targets() {
        let device_features = if cfg!(target_os = "macos") {
            "metal,route-telemetry"
        } else {
            "route-telemetry"
        };
        for (name, target, features, mac_only) in [
            (
                "metal_window_performance",
                "--lib",
                "metal,route-telemetry",
                true,
            ),
            (
                "metal_cooperative_performance",
                "--lib",
                "metal,route-telemetry",
                true,
            ),
            (
                "ycbcr_selected_u32_stays_within_five_percent_of_reference",
                "--lib",
                "metal,route-telemetry",
                true,
            ),
            (
                "local_htj2k_dicom_level_preparation_meets_interactive_budget",
                "--lib",
                "metal,route-telemetry",
                true,
            ),
            (
                "pooled_cpu_scheduling_performance",
                "--lib",
                "route-telemetry",
                false,
            ),
            ("composition_performance", "--lib", "route-telemetry", false),
            (
                "native_decode_matrix",
                "--test decode_performance",
                device_features,
                false,
            ),
            (
                "native_decode_revisits",
                "--test decode_performance",
                device_features,
                false,
            ),
            (
                "native_decode_fresh_readers",
                "--test decode_performance",
                device_features,
                false,
            ),
            (
                "panning_matrix",
                "--test panning_performance",
                device_features,
                false,
            ),
            (
                "warm_region_revisits",
                "--test panning_performance",
                device_features,
                false,
            ),
            (
                "czi_reader_workloads",
                "--test czi_performance",
                "route-telemetry",
                false,
            ),
        ] {
            let fixture = FakeRepository::new();
            let script = format!(
                "{}\ncase \"$*\" in *\"--list\"*) printf '%s\\n' 'fixture::{name}: test' 'unrelated::test: test';; esac\n",
                fs::read_to_string(&fixture.cargo).unwrap()
            );
            write_executable(&fixture.cargo, &script);
            let output = fixture.run("perf-experiment", &[name]);
            let log = fs::read_to_string(&fixture.log_path).unwrap();
            if mac_only && !cfg!(target_os = "macos") {
                assert!(!output.status.success(), "{name}");
                assert!(String::from_utf8_lossy(&output.stderr)
                    .contains("requires a macOS Metal runtime"));
                assert!(log.is_empty());
                continue;
            }
            assert!(
                output.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(log.lines().count(), 2, "{name}: {log}");
            assert!(
                log.contains(&format!(
                    "test --locked {target} --features {features} --release -- --ignored --list\n"
                )),
                "{name}: {log}"
            );
            assert!(log.contains(&format!("test --locked {target} --features {features} --release -- fixture::{name} --exact --ignored --test-threads=1\n")), "{name}: {log}");
        }
    }

    #[test]
    fn test_runners_cover_reader_features_and_shared_support_once() {
        for (task, runner) in [("test", "test"), ("nextest", "nextest run")] {
            let fixture = FakeRepository::new();
            let output = fixture.run(task, &[]);
            assert!(
                output.status.success(),
                "{task}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let log = fs::read_to_string(&fixture.log_path).unwrap();
            let invocations = log
                .lines()
                .map(|line| {
                    line.strip_prefix(&format!("{} ", fixture.cargo.display()))
                        .unwrap()
                })
                .collect::<Vec<_>>();
            let mut expected = vec![
                format!("{runner} --locked --lib --tests -p wsi-rs -p wsi-rs-test-support"),
                format!("{runner} --locked -p wsi-rs --test support_unit --features parity-openslide openslide_oracle_"),
            ];
            if cfg!(target_os = "macos") {
                expected.push(format!(
                    "{runner} --locked -p wsi-rs --lib --test metal_surface_smoke --features parity-metal"
                ));
            }
            assert_eq!(invocations, expected, "{task}");
        }
        let fixture = FakeRepository::new();
        let output = fixture.run("validate", &[]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = fs::read_to_string(&fixture.log_path).unwrap();
        assert!(
            !log.contains("build --locked --release"),
            "quick validation built release binaries: {log}"
        );
        let output = fixture.run("bench-check", &[]);
        assert!(output.status.success());
        let log = fs::read_to_string(&fixture.log_path).unwrap();
        assert!(log.contains("build --locked --release -p wsi-rs-perf -p wsi-rs-openslide-shim"));
    }

    #[test]
    fn engineering_commands_execute_their_complete_orchestration_contracts() {
        let fixture = FakeRepository::new();
        let script = fs::read_to_string(&fixture.cargo).unwrap();
        write_executable(&fixture.cargo, &format!("{script}{CORPUS_LISTING}"));
        for (task, arguments) in [
            ("ci", vec![]),
            ("test", vec![]),
            ("parity-corpus-test", vec![]),
            ("release-test", vec![]),
            ("typos", vec![]),
            ("coverage", vec![]),
        ] {
            let output = fixture.run(task, &arguments);
            assert!(
                output.status.success(),
                "{task} failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        fs::write(
            fixture.root.join("src/lib.rs"),
            "#[cfg(feature = \"fuzzing\")]\nfn fuzz_only() {}\nmod candidate;\npub use candidate::is_candidate;\n",
        )
        .unwrap();
        let output = fixture.run(
            "coverage-changed",
            &["--base", "HEAD", "--lcov", "lcov.info"],
        );
        assert!(
            output.status.success(),
            "coverage-changed failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let output = fixture.run("rc-preflight", &[]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("WSI_RS_RC_OPENSLIDE_CAPTURE"));
        let log = fs::read_to_string(&fixture.log_path).unwrap();
        for expected in [
            "public-api -p wsi-rs",
            "cargo-machete",
            "fuzz check open_zvi_bytes",
            "fuzz run --sanitizer address open_vsi_bundle_bytes",
            "hack check --locked --workspace",
            "nextest run --locked",
            "package --locked",
            "publish --dry-run --locked",
            "test --locked --test openslide_parity",
            "test --locked --test color_regression -- public_brightfield_color_sanity_svs_ndpi_dicom --exact --ignored",
            "test --locked --test color_regression --features parity-openslide -- svs_and_ndpi_overview_color_matches_openslide --exact --ignored",
            "test --locked --lib --tests --release",
            "typos",
            "llvm-cov --locked --workspace",
        ] {
            assert!(log.contains(expected), "missing `{expected}` in:\n{log}");
        }
    }

    #[test]
    fn github_only_package_verifies_the_source_build_without_registry_publication() {
        let fixture = FakeRepository::new();
        fs::write(
            fixture.root.join("Cargo.toml"),
            "[package]\nname = \"wsi-rs\"\nversion = \"0.8.1\"\npublish = false\n",
        )
        .unwrap();
        git(&fixture.root, &["add", "Cargo.toml"]);
        git(
            &fixture.root,
            &[
                "-c",
                "user.name=xtask-test",
                "-c",
                "user.email=xtask@example.invalid",
                "commit",
                "--quiet",
                "--no-gpg-sign",
                "-m",
                "GitHub-only release",
            ],
        );
        let output = fixture.run("package", &[]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = fs::read_to_string(&fixture.log_path).unwrap();
        assert!(log.contains("build --locked --lib -p wsi-rs"), "{log}");
        assert!(
            !log.contains("publish") && !log.contains("package"),
            "{log}"
        );
    }

    #[test]
    fn release_fuzz_takes_the_ci_time_budget() {
        let fixture = FakeRepository::new();
        let output = fixture.run("release-fuzz", &["--seconds", "15", "--timeout", "5"]);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = fs::read_to_string(&fixture.log_path).unwrap();
        assert_eq!(log.lines().count(), 9, "{log}");
        assert!(
            log.contains(
                "fuzz run --sanitizer address open_wsi_bytes fuzz/corpus/open_wsi_bytes -- \
                 -max_total_time=15 -timeout=5 -rss_limit_mb=2048\n"
            ),
            "{log}"
        );

        fs::write(&fixture.log_path, "").unwrap();
        let output = fixture.run("release-fuzz", &["--minutes", "5"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("usage: cargo xtask release-fuzz"));
        assert!(fs::read_to_string(&fixture.log_path).unwrap().is_empty());
    }

    #[test]
    fn corpus_coverage_instruments_every_parity_corpus_run() {
        let fixture = FakeRepository::new();
        let script = fs::read_to_string(&fixture.cargo).unwrap();
        write_executable(&fixture.cargo, &format!("{script}{CORPUS_LISTING}"));
        let aliases =
            "argos-001,huron-uncompressed-001,svs-001,svs-jp2k-001,dicom-jp2k-001,olympus-vsi-001";
        let runs = |task: &str, runner: &str, aliases: &str| {
            fs::write(&fixture.log_path, "").unwrap();
            let output = fixture
                .command()
                .arg(task)
                .env("WSI_RS_PARITY_ALIASES", aliases)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{task}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            fs::read_to_string(&fixture.log_path)
                .unwrap()
                .lines()
                .filter_map(|line| line.split_once(runner).map(|(_, run)| run.to_string()))
                .collect::<Vec<_>>()
        };

        let parity = runs("parity-corpus-test", " test --locked ", aliases);
        let coverage = runs(
            "coverage",
            " llvm-cov --no-clean --lcov --output-path target/coverage-corpus-step.lcov --locked ",
            aliases,
        );

        assert_eq!(parity, coverage);
        for expected in [
            "--test argos_huron -- public_argos_",
            "--test argos_huron -- public_huron_",
            "--test argos_huron -- local_huron_",
            "--test openslide_parity --features parity-openslide -- preflight --exact --ignored",
            "--test dicom_parity -- dicom_public_corpus_decodes_with_wsi_rs --exact --ignored",
            "--test dicom_parity --features parity-openslide -- dicom_public_corpus_matches_",
            "--test real_wsi_behavior -- --ignored --list",
            "--test real_wsi_behavior -- aperio_jpeg_probe --exact --ignored --test-threads=1",
            "--test real_wsi_behavior -- aperio_jpeg_other_probe --exact --ignored --test-threads=1",
            "--test real_wsi_behavior -- aperio_jp2k_probe --exact --ignored --test-threads=1",
            "--lib -- fixture::opens_public_dicom_folder_and_member_with_matching_levels_when_available --exact --ignored --test-threads=1",
            "--lib -- fixture::opens_olympus_vsi_when_corpus_is_available --exact",
            "--test vendor_reference -- vendor_native_pixels_match_independent_reference --exact",
        ] {
            assert!(
                coverage.iter().any(|run| run.starts_with(expected)),
                "missing `{expected}` in {coverage:#?}"
            );
        }

        let raw_codestream = runs(
            "parity-corpus-test",
            " test --locked ",
            "raw-jp2k-rgb-nomct",
        );
        assert_eq!(
            raw_codestream,
            [
                "--test openslide_parity --features parity-openslide -- --ignored --list",
                "--test openslide_parity --features parity-openslide -- preflight --exact --ignored --test-threads=1",
                "--test j2k_parity -- --ignored --list",
                "--test j2k_parity -- j2k_cpu_vs_reference_within_tolerance --exact --ignored --test-threads=1",
            ]
        );
    }

    fn write_executable(path: &Path, contents: &str) {
        fs::write(path, contents).unwrap();
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }

    fn git(root: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .args(arguments)
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success(), "git {} failed", arguments.join(" "));
    }

    fn complete_lcov() -> String {
        let roots = [
            "src/core.rs",
            "src/decode.rs",
            "src/formats/dicom.rs",
            "src/formats/hamamatsu_vms.rs",
            "src/formats/mirax.rs",
            "src/formats/olympus_vsi.rs",
            "src/formats/raw_jp2k.rs",
            "src/formats/svcache.rs",
            "src/formats/tiff_family.rs",
            "src/formats/tiff_family/layout/generic.rs",
            "src/formats/tiff_family/layout/aperio.rs",
            "src/formats/tiff_family/layout/argos.rs",
            "src/formats/tiff_family/layout/huron.rs",
            "src/formats/tiff_family/layout/ndpi.rs",
            "src/formats/tiff_family/layout/leica.rs",
            "src/formats/tiff_family/layout/philips.rs",
            "src/formats/tiff_family/layout/trestle.rs",
            "src/formats/tiff_family/layout/ventana.rs",
            "src/formats/zeiss.rs",
            "src/formats/zeiss_zvi.rs",
            "wsi-rs-openslide-shim/src/lib.rs",
            "xtask/src/lib.rs",
            "perf-runner/src/lib.rs",
        ];
        roots
            .iter()
            .enumerate()
            .map(|(index, path)| {
                format!(
                    "SF:{path}\nFN:1,function_{index}\nFNDA:1,function_{index}\nDA:1,1\nend_of_record\n"
                )
            })
            .collect()
    }
}
