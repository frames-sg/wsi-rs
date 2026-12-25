mod support;

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};

use support::compare::{compare_rgba, Tolerance};
use wsi_rs::{PlaneSelection, Slide};
use wsi_rs_test_support::openslide::OpenSlide;

const JPEG_TOLERANCE: Tolerance = Tolerance {
    max_abs: 12,
    mean_abs: 2.0,
};

const JP2K_TOLERANCE: Tolerance = Tolerance {
    max_abs: 50,
    mean_abs: 16.0,
};

#[derive(Clone, Copy)]
struct RegionCase {
    label: &'static str,
    x: i64,
    y: i64,
    w: u32,
    h: u32,
}

#[test]
#[ignore = "requires WSI_RS_OPENSLIDE_COMPARE_PATHS and libopenslide"]
fn compare_against_openslide_for_env_paths() {
    let raw_paths = env::var_os("WSI_RS_OPENSLIDE_COMPARE_PATHS")
        .expect("WSI_RS_OPENSLIDE_COMPARE_PATHS is required for OpenSlide comparison");

    let paths: Vec<PathBuf> = env::split_paths(&raw_paths)
        .map(resolve_compare_path)
        .collect();
    assert!(
        !paths.is_empty(),
        "WSI_RS_OPENSLIDE_COMPARE_PATHS was set but contained no valid paths"
    );

    for path in paths {
        compare_slide(&path);
    }
}

#[test]
#[ignore = "requires WSI_RS_APERIO_JPEG_RGB_PATH and libopenslide"]
fn aperio_jpeg_rgb_pyramid_levels_match_openslide() {
    let path = aperio_jpeg_rgb_regression_path()
        .expect("WSI_RS_APERIO_JPEG_RGB_PATH is required for the Aperio RGB regression");
    let handle = Slide::open(&path).expect("open Aperio RGB regression slide with wsi_rs");
    let openslide = OpenSlide::open(&path)
        .unwrap_or_else(|err| panic!("open Aperio RGB regression with OpenSlide: {err}"));
    let level_count = handle.dataset().scenes[0].series[0].levels.len();
    let max_level = level_count.saturating_sub(1).min(3);

    for level in 1..=max_level {
        let req = support::region_request(
            0,
            0,
            level as u32,
            PlaneSelection::default(),
            0,
            0,
            240,
            240,
        );
        let ours = handle
            .read_region_rgba(&req)
            .unwrap_or_else(|err| panic!("wsi_rs read level {level} failed: {err}"))
            .into_raw();
        let theirs = openslide
            .read_region(0, 0, level as u32, 240, 240)
            .unwrap_or_else(|err| panic!("OpenSlide read level {level} failed: {err}"));
        assert_rgba(
            &path,
            RegionCase {
                label: "aperio_jpeg_rgb_top_left",
                x: 0,
                y: 0,
                w: 240,
                h: 240,
            },
            &ours,
            &theirs,
            JPEG_TOLERANCE,
        );
    }
}

fn aperio_jpeg_rgb_regression_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("WSI_RS_APERIO_JPEG_RGB_PATH") {
        return Some(resolve_compare_path(PathBuf::from(path)));
    }

    None
}

fn resolve_compare_path(path: PathBuf) -> PathBuf {
    let resolved = if path.is_absolute() || path.is_file() {
        path
    } else {
        support::corpus::local_testdata_candidates(&path)
            .into_iter()
            .find(|candidate| candidate.is_file())
            .unwrap_or(path)
    };
    std::fs::canonicalize(&resolved).unwrap_or(resolved)
}

#[test]
fn pixel_tolerance_uses_jpeg_limits_for_public_generic_tiff() {
    let path = Path::new("downloads/openslide-testdata/Generic-TIFF/CMU-1.tiff");
    let props = BTreeMap::from([("openslide.vendor".to_string(), "generic-tiff".to_string())]);

    assert_eq!(pixel_tolerance(path, &props), JPEG_TOLERANCE);
}

#[test]
fn pixel_tolerance_keeps_jp2k_separate_from_jpeg_tiff_rules() {
    let path = Path::new("downloads/openslide-testdata/Aperio/JP2K-33003-1.svs");
    let props = BTreeMap::from([(
        "openslide.comment".to_string(),
        "Aperio Image Library v12.0.11 JPEG2000/RGB".to_string(),
    )]);

    assert_eq!(pixel_tolerance(path, &props), JP2K_TOLERANCE);
}

#[test]
fn pixel_tolerance_uses_jpeg_limits_for_mirax() {
    let path = Path::new("downloads/openslide-testdata/Mirax/Mirax2.2-1.mrxs");
    let props = BTreeMap::from([("openslide.vendor".to_string(), "mirax".to_string())]);

    assert_eq!(pixel_tolerance(path, &props), JPEG_TOLERANCE);
}

#[test]
fn pixel_tolerance_is_exact_for_unclassified_tiff() {
    let path = Path::new("custom-slide.tiff");
    let props = BTreeMap::new();

    assert_eq!(pixel_tolerance(path, &props), Tolerance::EXACT);
}

fn compare_slide(path: &Path) {
    let handle = Slide::open(path).expect("open slide with wsi_rs");
    let openslide = OpenSlide::open(path).expect("open slide with OpenSlide");
    let openslide_props = openslide
        .properties()
        .unwrap_or_else(|err| panic!("read OpenSlide properties for {}: {err}", path.display()));
    let ours = handle.dataset();
    let series = &ours.scenes[0].series[0];

    compare_exact_property(
        path,
        &openslide_props,
        ours.properties.vendor(),
        "openslide.vendor",
    );
    compare_exact_property(
        path,
        &openslide_props,
        ours.properties.quickhash1(),
        "openslide.quickhash-1",
    );
    compare_float_property(
        path,
        &openslide_props,
        ours.properties.get("openslide.mpp-x"),
        "openslide.mpp-x",
    );
    compare_float_property(
        path,
        &openslide_props,
        ours.properties.get("openslide.mpp-y"),
        "openslide.mpp-y",
    );
    compare_float_property(
        path,
        &openslide_props,
        ours.properties.get("openslide.objective-power"),
        "openslide.objective-power",
    );

    if let Some(level_count) = openslide_props.get("openslide.level-count") {
        let theirs = level_count
            .parse::<usize>()
            .expect("parse openslide.level-count");
        assert_eq!(
            series.levels.len(),
            theirs,
            "level-count mismatch for {}",
            path.display()
        );
    }

    for (idx, level) in series.levels.iter().enumerate() {
        let width_key = format!("openslide.level[{idx}].width");
        let height_key = format!("openslide.level[{idx}].height");
        if let Some(width) = openslide_props.get(&width_key) {
            assert_eq!(
                level.dimensions.0.to_string(),
                *width,
                "width mismatch for {} key {}",
                path.display(),
                width_key
            );
        }
        if let Some(height) = openslide_props.get(&height_key) {
            assert_eq!(
                level.dimensions.1.to_string(),
                *height,
                "height mismatch for {} key {}",
                path.display(),
                height_key
            );
        }
    }

    compare_associated_images(path, &handle, &openslide);
    compare_level0_regions(path, &handle, &openslide, &openslide_props);
}

fn compare_associated_images(path: &Path, handle: &Slide, openslide: &OpenSlide) {
    let ours = handle
        .dataset()
        .associated_images
        .iter()
        .map(|(name, image)| (name.clone(), image.dimensions))
        .collect::<BTreeMap<_, _>>();
    let theirs = openslide
        .associated_names()
        .into_iter()
        .map(|name| {
            let dims = openslide
                .associated_dimensions(&name)
                .unwrap_or_else(|err| {
                    panic!(
                        "associated dimension read failed for {}: {err}",
                        path.display()
                    )
                });
            (name, dims)
        })
        .collect::<BTreeMap<_, _>>();

    assert_eq!(
        ours,
        theirs,
        "associated image metadata mismatch for {}",
        path.display()
    );
}

fn compare_level0_regions(
    path: &Path,
    handle: &Slide,
    openslide: &OpenSlide,
    openslide_props: &BTreeMap<String, String>,
) {
    let level0 = &handle.dataset().scenes[0].series[0].levels[0];
    let tolerance = pixel_tolerance(path, openslide_props);
    for region in representative_regions(level0.dimensions) {
        let req = support::region_request(
            0,
            0,
            0,
            PlaneSelection::default(),
            region.x,
            region.y,
            region.w,
            region.h,
        );
        let ours = handle
            .read_region_rgba(&req)
            .unwrap_or_else(|err| {
                panic!(
                    "wsi_rs read_region_rgba failed for {} {}: {err}",
                    path.display(),
                    region.label
                )
            })
            .into_raw();
        let theirs = openslide
            .read_region(region.x, region.y, 0, region.w, region.h)
            .unwrap_or_else(|err| {
                panic!(
                    "OpenSlide read_region failed for {} {}: {err}",
                    path.display(),
                    region.label
                )
            });

        assert_rgba(path, region, &ours, &theirs, tolerance);
    }
}

fn pixel_tolerance(path: &Path, openslide_props: &BTreeMap<String, String>) -> Tolerance {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if is_jp2k_slide(openslide_props) {
        return JP2K_TOLERANCE;
    }
    if openslide_props
        .get("openslide.vendor")
        .is_some_and(|vendor| vendor == "dicom")
    {
        return match openslide_props
            .get("dicom.TransferSyntaxUID")
            .map(String::as_str)
        {
            Some("1.2.840.10008.1.2.4.50") => JPEG_TOLERANCE,
            Some("1.2.840.10008.1.2.4.90" | "1.2.840.10008.1.2.4.91") => JP2K_TOLERANCE,
            _ => Tolerance::EXACT,
        };
    }
    if matches!(
        extension.as_str(),
        "ndpi" | "vms" | "mrxs" | "svs" | "scn" | "bif"
    ) {
        return JPEG_TOLERANCE;
    }

    if (extension == "tif" || extension == "tiff")
        && openslide_props
            .get("openslide.vendor")
            .is_some_and(|vendor| matches!(vendor.as_str(), "generic-tiff" | "philips" | "trestle"))
    {
        return JPEG_TOLERANCE;
    }

    Tolerance::EXACT
}

fn is_jp2k_slide(openslide_props: &BTreeMap<String, String>) -> bool {
    let descriptor = openslide_props
        .get("openslide.comment")
        .or_else(|| openslide_props.get("tiff.ImageDescription"));
    descriptor.is_some_and(|value| value.contains("J2K/") || value.contains("JPEG2000"))
}

fn representative_regions(dimensions: (u64, u64)) -> Vec<RegionCase> {
    let width = dimensions.0.min(u64::from(u32::MAX)) as u32;
    let height = dimensions.1.min(u64::from(u32::MAX)) as u32;
    let span = width.min(height).clamp(1, 128);

    let candidates = [
        RegionCase {
            label: "top_left",
            x: 0,
            y: 0,
            w: span,
            h: span,
        },
        RegionCase {
            label: "center",
            x: i64::from(width.saturating_sub(span) / 2),
            y: i64::from(height.saturating_sub(span) / 2),
            w: span,
            h: span,
        },
        RegionCase {
            label: "bottom_right",
            x: i64::from(width.saturating_sub(span)),
            y: i64::from(height.saturating_sub(span)),
            w: span,
            h: span,
        },
    ];

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for region in candidates {
        if seen.insert((region.x, region.y, region.w, region.h)) {
            out.push(region);
        }
    }
    out
}

fn assert_rgba(path: &Path, region: RegionCase, ours: &[u8], theirs: &[u8], tolerance: Tolerance) {
    let report = compare_rgba(ours, theirs, tolerance);
    assert!(
        report.passed,
        "pixel mismatch for {} region {} at ({}, {}) {}x{} with {tolerance:?}: {report:?}",
        path.display(),
        region.label,
        region.x,
        region.y,
        region.w,
        region.h
    );
}

fn compare_exact_property(
    path: &Path,
    openslide_props: &BTreeMap<String, String>,
    ours: Option<&str>,
    key: &str,
) {
    let Some(theirs) = openslide_props.get(key) else {
        return;
    };
    assert_eq!(
        ours,
        Some(theirs.as_str()),
        "property mismatch for {} key {}",
        path.display(),
        key
    );
}

fn compare_float_property(
    path: &Path,
    openslide_props: &BTreeMap<String, String>,
    ours: Option<&str>,
    key: &str,
) {
    let Some(theirs) = openslide_props.get(key) else {
        return;
    };
    let Some(ours) = ours else {
        panic!("missing property for {} key {}", path.display(), key);
    };

    let ours = ours.parse::<f64>().expect("parse wsi_rs float property");
    let theirs = theirs
        .parse::<f64>()
        .expect("parse openslide float property");
    assert!(
        (ours - theirs).abs() <= 1e-6,
        "float property mismatch for {} key {}: ours={} theirs={}",
        path.display(),
        key,
        ours,
        theirs
    );
}

#[test]
fn region_parity_rejects_coverage_mismatch_even_when_rgb_matches() {
    let path = Path::new("coverage-probe.svs");
    let region = RegionCase {
        label: "coverage",
        x: 0,
        y: 0,
        w: 1,
        h: 1,
    };
    let opaque = [10, 20, 30, 255];
    let transparent = [10, 20, 30, 0];
    for tolerance in [Tolerance::EXACT, Tolerance::TOLERANT] {
        assert!(std::panic::catch_unwind(|| {
            assert_rgba(path, region, &opaque, &transparent, tolerance);
        })
        .is_err());
    }
}
