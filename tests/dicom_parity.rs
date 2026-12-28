mod support;

use support::corpus::{load_public, resolve_present, selected_aliases};
use support::oracles::{read_probe, top_left_probe, J2kOracle, Oracle};

#[test]
fn core_writer_matches_frozen_bytes_and_round_trips_nested_values() {
    use std::io::{BufReader, Cursor};
    use wsi_dicom_core::{
        read_dataset, read_file_meta, tags, uids, write_dataset, write_file_meta, Dataset, Element,
        Encoding, Preamble, ReadLimits, Sequence, Vr,
    };

    let instance = "2.25.1234";
    let class = uids::VL_WHOLE_SLIDE_MICROSCOPY_IMAGE_STORAGE;
    let mut bytes = Vec::new();
    write_file_meta(
        &mut bytes,
        class,
        instance,
        uids::EXPLICIT_VR_LITTLE_ENDIAN,
        "2.25.5678",
    )
    .unwrap();
    let path =
        Dataset::from_element_iter([Element::new(tags::OPTICAL_PATH_IDENTIFIER, Vr::SH, "Grün")]);
    let dataset = Dataset::from_element_iter([
        Element::new(tags::SPECIFIC_CHARACTER_SET, Vr::CS, "ISO_IR 192"),
        Element::new(tags::SOP_INSTANCE_UID, Vr::UI, instance),
        Element::new(
            tags::OPTICAL_PATH_SEQUENCE,
            Vr::SQ,
            Sequence::from(vec![path]),
        ),
        Element::new(tags::PIXEL_DATA, Vr::OB, vec![1u8, 2, 3]),
    ]);
    write_dataset(&mut bytes, &dataset).unwrap();

    // WHY: the readback below shares the writer's data model.
    assert_eq!(
        bytes.as_slice(),
        include_bytes!("fixtures/dicom_core_writer.dcm")
    );

    let mut cursor = Cursor::new(bytes);
    let meta = read_file_meta(&mut cursor, Preamble::Required).unwrap();
    assert_eq!(meta.media_storage_sop_class_uid, class);
    assert_eq!(meta.media_storage_sop_instance_uid, instance);
    let encoding = Encoding::from_transfer_syntax(&meta.transfer_syntax_uid).unwrap();
    let file = read_dataset(
        BufReader::new(cursor),
        encoding,
        None,
        ReadLimits::default(),
    )
    .unwrap();
    assert_eq!(
        file.element(tags::SOP_INSTANCE_UID)
            .unwrap()
            .to_str()
            .unwrap(),
        instance
    );
    let items = file
        .element(tags::OPTICAL_PATH_SEQUENCE)
        .unwrap()
        .items()
        .unwrap();
    assert_eq!(
        items[0]
            .element(tags::OPTICAL_PATH_IDENTIFIER)
            .unwrap()
            .to_str()
            .unwrap(),
        "Grün"
    );
    assert_eq!(
        file.element(tags::PIXEL_DATA)
            .unwrap()
            .to_bytes()
            .unwrap()
            .as_ref(),
        &[1, 2, 3, 0]
    );
}

#[test]
fn public_dicom_frames_match_independent_decoder_pixels() {
    use support::compare::{compare_rgba, tolerance_failure, Tolerance};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/public_dicom");
    for (name, container, tolerance) in [
        ("progressive-sof2", "dcm", Tolerance::JPEG_DECODER_COMPAT),
        ("ybr-rct", "dcm", Tolerance::EXACT),
        ("ybr-ict", "dcm", Tolerance::TOLERANT),
        ("ybr-rct", "svcache", Tolerance::EXACT),
    ] {
        let expected = image::open(root.join(format!("{name}.ppm")))
            .expect("independent reference pixels")
            .to_rgba8();
        let slide = wsi_rs::Slide::open(root.join(format!("{name}.{container}")))
            .expect("public frame container");
        let actual = slide
            .read_region_rgba(&wsi_rs::RegionRequest::new(
                0,
                0,
                0,
                (0, 0),
                expected.dimensions(),
            ))
            .expect("decode public frame through its container reader");
        assert_eq!(actual.dimensions(), expected.dimensions());
        let report = compare_rgba(actual.as_raw(), expected.as_raw(), tolerance);
        assert!(
            report.passed,
            "{}",
            tolerance_failure(name, &report).unwrap()
        );
    }
}

#[test]
#[ignore = "requires public parity corpus; run after scripts/parity-corpus-fetch.sh"]
fn dicom_public_corpus_decodes_with_wsi_rs() {
    let manifest = load_public()
        .unwrap_or_else(|err| panic!("[dicom-parity] public manifest unavailable: {err}"));
    let entries = manifest
        .slides
        .iter()
        .filter(|entry| entry.format == "dicom")
        .collect::<Vec<_>>();
    // Aliases that match no public slide at all still fail below.
    if entries.is_empty() && !manifest.slides.is_empty() && selected_aliases().is_some() {
        eprintln!("[dicom-parity] the selected aliases include no DICOM slides");
        return;
    }

    let mut checked = 0u32;
    let mut missing_slides = 0u32;
    let mut failures = Vec::new();
    for entry in entries {
        let Some(path) = resolve_present(entry, &mut failures) else {
            missing_slides += 1;
            continue;
        };
        let slide = match J2kOracle.open(&path) {
            Ok(slide) => slide,
            Err(err) => {
                failures.push(format!("{}: open wsi_rs DICOM: {err}", entry.alias));
                continue;
            }
        };
        if entry
            .codecs
            .iter()
            .any(|codec| matches!(codec.as_str(), "j2k" | "htj2k"))
            && !entry.openslide_required
            && entry.oracle_divergences.is_empty()
        {
            failures.push(format!(
                "{}: missing intentional OpenSlide color-divergence record",
                entry.alias
            ));
        }
        let required_levels = match entry.required_level_indices(slide.level_count) {
            Ok(levels) => levels,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        for level in required_levels {
            let Some(probe) = top_left_probe(&slide, level) else {
                failures.push(format!("{} level={level}: no readable probe", entry.alias));
                continue;
            };
            match read_probe(&slide, probe) {
                Ok(tile) => {
                    checked += 1;
                    eprintln!(
                        "[dicom-parity] {} level={level}: decoded {}x{}",
                        entry.alias, tile.width, tile.height
                    );
                }
                Err(err) => failures.push(format!("{} level={level}: decode: {err}", entry.alias)),
            }
        }
    }

    if missing_slides == 0 && checked == 0 {
        failures.push("DICOM parity decoded zero corpus tiles".to_string());
    }
    eprintln!(
        "[dicom-parity] checked={checked} missing_slides={missing_slides} failures={}",
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[cfg(feature = "parity-openslide")]
#[test]
#[ignore = "requires public parity corpus and libopenslide"]
fn dicom_public_corpus_matches_openslide_within_tolerance() {
    use support::compare::{compare_rgba, tolerance_failure};
    use support::oracles::OpenSlideOracle;

    let lib = support::openslide_shim::LoadedOpenSlide::discover().unwrap_or_else(|error| {
        panic!("libopenslide is required for DICOM OpenSlide parity: {error}")
    });
    let openslide = OpenSlideOracle { lib };
    let manifest = load_public().expect("load public manifest");
    let required_entries = manifest
        .slides
        .iter()
        .filter(|entry| {
            entry.format == "dicom" && entry.openslide_required && !entry.must_decode.is_empty()
        })
        .collect::<Vec<_>>();
    if required_entries.is_empty() {
        eprintln!("[dicom-parity] no public DICOM entries require an OpenSlide oracle");
        return;
    }
    let mut checked = 0u32;
    let mut failures = Vec::new();

    for entry in required_entries {
        let Some(path) = resolve_present(entry, &mut failures) else {
            continue;
        };
        let ours = match J2kOracle.open(&path) {
            Ok(slide) => slide,
            Err(err) => {
                failures.push(format!("{}: open wsi_rs DICOM: {err}", entry.alias));
                continue;
            }
        };
        let theirs = match openslide.open(&path) {
            Ok(slide) => slide,
            Err(err) => {
                failures.push(format!("{}: open OpenSlide: {err}", entry.alias));
                continue;
            }
        };
        if ours.level_count != theirs.level_count
            || ours.level_dimensions != theirs.level_dimensions
        {
            failures.push(format!(
                "{}: exact geometry mismatch wsi_rs={:?} OpenSlide={:?}",
                entry.alias, ours.level_dimensions, theirs.level_dimensions
            ));
            continue;
        }
        let required_levels = match entry.required_level_indices(ours.level_count) {
            Ok(levels) => levels,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        for level in required_levels {
            let Some(probe) = top_left_probe(&ours, level) else {
                failures.push(format!("{} level={level}: no readable probe", entry.alias));
                continue;
            };
            let ours_buf = match read_probe(&ours, probe) {
                Ok(buf) => buf,
                Err(err) => {
                    failures.push(format!("{} level={level}: read wsi_rs: {err}", entry.alias));
                    continue;
                }
            };
            let theirs_buf = match read_probe(&theirs, probe) {
                Ok(buf) => buf,
                Err(err) => {
                    failures.push(format!(
                        "{} level={level}: read OpenSlide: {err}",
                        entry.alias
                    ));
                    continue;
                }
            };
            if (ours_buf.width, ours_buf.height) != (theirs_buf.width, theirs_buf.height) {
                failures.push(format!(
                    "{} level={level}: exact probe geometry mismatch wsi_rs={}x{} OpenSlide={}x{}",
                    entry.alias,
                    ours_buf.width,
                    ours_buf.height,
                    theirs_buf.width,
                    theirs_buf.height
                ));
                continue;
            }
            let report = compare_rgba(
                &ours_buf.pixels_rgba,
                &theirs_buf.pixels_rgba,
                entry.pixel_tolerance(),
            );
            eprintln!(
                "[dicom-parity] {} level={level}: max_abs={} mean_abs={:.4} passed={}",
                entry.alias, report.max_abs, report.mean_abs, report.passed
            );
            failures.extend(tolerance_failure(
                &format!("{} level={level}: wsi_rs vs OpenSlide", entry.alias),
                &report,
            ));
            checked += 1;
        }
    }

    if checked == 0 {
        failures.push("DICOM OpenSlide parity checked zero tiles".to_string());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
