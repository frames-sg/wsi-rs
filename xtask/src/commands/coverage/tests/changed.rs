use super::*;
use crate::commands::process::git_in;

#[test]
fn summarize_changed_coverage_reports_missing_files() {
    let coverage = HashMap::from([(
        PathBuf::from("src/lib.rs"),
        FileCoverage {
            lines: BTreeMap::from([(1, 1), (2, 1), (3, 0)]),
            ..FileCoverage::default()
        },
    )]);
    let summary = summarize_changed_coverage(
        &coverage,
        &HashMap::from([
            (PathBuf::from("src/lib.rs"), BTreeSet::from([1, 3])),
            (PathBuf::from("src/missing.rs"), BTreeSet::from([1])),
        ]),
    );

    assert_eq!(summary.found, 2);
    assert_eq!(summary.hit, 1);
    assert_eq!(summary.percent(), 50.0);
    assert_eq!(summary.missing_files, vec![PathBuf::from("src/missing.rs")]);
    assert_eq!(
        summary.files,
        BTreeMap::from([(PathBuf::from("src/lib.rs"), (1, 2))])
    );
}

#[test]
fn changed_coverage_rejects_missing_or_uninstrumented_source() {
    let missing = ChangedCoverageSummary {
        missing_files: vec![PathBuf::from("src/missing.rs")],
        ..ChangedCoverageSummary::default()
    };
    assert!(validate_changed_coverage(&missing, 80.0)
        .unwrap_err()
        .contains("absent from LCOV"));

    let empty = ChangedCoverageSummary::default();
    assert!(validate_changed_coverage(&empty, 80.0)
        .unwrap_err()
        .contains("no instrumented lines"));
}

#[test]
fn changed_coverage_enforces_threshold_after_fail_closed_checks() {
    let below = ChangedCoverageSummary {
        found: 10,
        hit: 7,
        ..ChangedCoverageSummary::default()
    };
    assert!(validate_changed_coverage(&below, 80.0).is_err());

    let passing = ChangedCoverageSummary {
        found: 10,
        hit: 8,
        ..ChangedCoverageSummary::default()
    };
    assert!(validate_changed_coverage(&passing, 80.0).is_ok());
}

#[test]
fn parse_diff_added_lines_keeps_reused_production_lines() {
    let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,0 +11,3 @@
+let moved = true;
+let new_line = true;
+}
";
    let mut lines = HashMap::new();
    parse_diff_added_lines(&mut lines, diff);

    assert_eq!(
        lines,
        HashMap::from([(PathBuf::from("src/lib.rs"), BTreeSet::from([11, 12, 13]))])
    );
}

#[test]
fn declaration_only_sources_have_no_changed_coverage_candidates() {
    assert!(!source_has_function_definition(
        "mod batch;\npub use batch::decode;\npub type Sessions<'a> = Option<&'a ()>;\n"
    ));
    assert!(!source_has_function_definition(
        "#[derive(Debug)]\npub enum Error { Invalid }\n"
    ));
    assert!(source_has_function_definition(
        "pub(crate) fn decode() {}\n"
    ));
    assert!(source_has_function_definition(
        "macro_rules! method { () => { fn generated() {} } }\n"
    ));
}

#[test]
fn module_wiring_changes_are_declaration_only_even_when_the_file_has_functions() {
    let source = "//! Public docs.\n#[cfg(feature = \"gpu\")]\n#[doc(hidden)]\npub use candidate::{\n    DeviceTile,\n    DeviceContext,\n};\nmod candidate;\nfn fuzz_only() {}\n";

    assert!(changed_lines_are_declaration_only(
        source,
        &BTreeSet::from([1, 2, 3, 4, 5, 6, 7, 8]),
    ));
    assert!(!changed_lines_are_declaration_only(
        source,
        &BTreeSet::from([9]),
    ));
}

#[test]
fn a_doctest_marker_has_no_runtime_lines_but_its_neighbors_still_count() {
    let source = "#[cfg(doctest)]\nstruct ReadmeDoctests;\nfn decode() {}\n";
    assert!(changed_lines_are_declaration_only(
        source,
        &BTreeSet::from([1, 2]),
    ));
    assert!(!changed_lines_are_declaration_only(
        source,
        &BTreeSet::from([2, 3]),
    ));
}

#[test]
fn portable_changed_coverage_candidates_match_the_lcov_surface() {
    for path in [
        "src/decode/jp2k/metal_batch.rs",
        "src/output/metal/session.rs",
        "src/formats/dicom/reader/device.rs",
    ] {
        assert!(
            !is_production_coverage_path(Path::new(path)),
            "device-only module: {path}"
        );
    }

    assert!(is_production_coverage_path(Path::new(
        "src/decode/jp2k/cpu.rs"
    )));
    assert!(!is_production_coverage_path(Path::new(
        "test-support/src/corpus.rs"
    )));
    assert!(!is_production_coverage_path(Path::new(
        "src/decode/jp2k/device.rs"
    )));
    assert!(!is_production_coverage_path(Path::new(
        "src/decode/jp2k/cuda.rs"
    )));
    assert!(!is_production_coverage_path(Path::new(
        "src/decode/jp2k/metal.rs"
    )));
}

#[test]
fn repository_relative_changed_files_are_read_from_the_git_root() {
    let root = tempfile::tempdir().unwrap();
    let relative = PathBuf::from("src/lib.rs");
    std::fs::create_dir_all(root.path().join("src")).unwrap();
    std::fs::write(root.path().join(&relative), "fn covered() {\n}\n").unwrap();
    let mut lines = HashMap::new();

    add_repo_file_lines(&mut lines, root.path(), &relative).unwrap();

    assert_eq!(lines[&relative], BTreeSet::from([1, 2]));
}

#[test]
fn coverage_candidates_skip_test_harness_paths() {
    for path in [
        "src/lib.rs",
        "wsi-dicom-core/src/lib.rs",
        "wsi-rs-openslide-shim/src/lib.rs",
        "xtask/src/commands/perf.rs",
        "perf-runner/src/main.rs",
    ] {
        assert!(is_production_coverage_path(Path::new(path)), "{path}");
    }
    for path in [
        "src/formats/foo/tests.rs",
        "src/formats/foo/tests/fixtures.rs",
        "src/core/registry/tests/cache.rs",
        "src/formats/tiff_family/test_support.rs",
        "tests/integration.rs",
        "benches/read_paths.rs",
        "fuzz/fuzz_targets/open_wsi_bytes.rs",
    ] {
        assert!(!is_production_coverage_path(Path::new(path)), "{path}");
    }
}

#[test]
fn options_parse_overrides_defaults() {
    let options = ChangedCoverageOptions::parse(
        vec![
            "--base".into(),
            "origin/dev".into(),
            "--lcov".into(),
            "coverage/lcov.info".into(),
            "--threshold".into(),
            "85.5".into(),
        ],
        Some("70".into()),
    )
    .unwrap();

    assert_eq!(
        options,
        ChangedCoverageOptions {
            base: "origin/dev".into(),
            lcov_path: PathBuf::from("coverage/lcov.info"),
            threshold: 85.5,
        }
    );
}

#[test]
fn options_reject_missing_unknown_and_out_of_range_values() {
    for (arguments, expected) in [
        (vec!["--base"], "--base requires"),
        (vec!["--lcov"], "--lcov requires"),
        (vec!["--threshold"], "--threshold requires"),
        (vec!["--threshold", "invalid"], "invalid --threshold"),
        (vec!["--threshold", "101"], "between 0 and 100"),
        (vec!["--help"], "usage: cargo xtask coverage-changed"),
        (vec!["unknown"], "unknown coverage-changed argument"),
    ] {
        let arguments = arguments.into_iter().map(str::to_string).collect();
        let error = ChangedCoverageOptions::parse(arguments, None).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn threshold_environment_override_is_validated_like_the_flag() {
    let options = ChangedCoverageOptions::parse(Vec::new(), Some("85.5".into())).unwrap();
    assert_eq!(options.threshold, 85.5);

    for (value, expected) in [
        ("invalid", "invalid WSI_RS_COVERAGE_THRESHOLD"),
        ("101", "between 0 and 100"),
    ] {
        let error = ChangedCoverageOptions::parse(Vec::new(), Some(value.into())).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn device_only_coverage_exclusions_name_existing_modules() {
    let root = git_repo_root().unwrap();
    for module in DEVICE_ONLY_MODULES {
        let module = root.join(module);
        assert!(
            module.is_dir() || module.with_extension("rs").is_file(),
            "{} names no module",
            module.display()
        );
    }
}

#[test]
fn repository_collection_helpers_report_real_and_invalid_git_inputs() {
    let root = git_repo_root().unwrap();
    assert!(root.join("Cargo.toml").is_file());

    let changed = changed_rust_lines("HEAD").unwrap();
    assert!(changed.keys().all(|p| is_production_coverage_path(p)));
    assert!(changed_rust_lines("definitely-not-a-git-revision").is_err());

    let missing_root = root.join("definitely-missing-directory");
    let mut changed = HashMap::new();
    assert!(collect_git_diff_lines(&mut changed, &missing_root, &[]).is_err());
    assert!(untracked_rust_paths(&missing_root).is_err());
    assert!(add_repo_file_lines(&mut changed, root.as_path(), Path::new("missing.rs")).is_err());
}

#[test]
fn changed_lines_are_collected_when_git_config_drops_diff_prefixes() {
    let repository = tempfile::tempdir().unwrap();
    let root = repository.path();
    git_in(root, &["init", "--quiet"]).unwrap();
    // An explicit file keeps an inherited GIT_DIR from redirecting this write.
    let config = root.join(".git").join("config");
    let config = config.to_str().unwrap();
    for (name, value) in [
        ("diff.noprefix", "true"),
        ("diff.external", "missing-diff-tool"),
        ("color.ui", "always"),
    ] {
        git_in(root, &["config", "--file", config, name, value]).unwrap();
    }
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "fn covered() {}\n").unwrap();
    git_in(root, &["add", "src/lib.rs"]).unwrap();
    assert!(git_in(root, &["diff", "--cached", "--no-ext-diff"])
        .unwrap()
        .contains("+++ src/lib.rs"));

    let mut lines = HashMap::new();
    collect_git_diff_lines(&mut lines, root, &["--cached"]).unwrap();

    assert_eq!(
        lines,
        HashMap::from([(PathBuf::from("src/lib.rs"), BTreeSet::from([1]))])
    );
}
