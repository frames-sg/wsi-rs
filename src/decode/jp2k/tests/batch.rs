use super::*;

#[test]
fn j2k_cpu_batch_fast_path_decodes_in_submission_order() {
    let codestream = include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.j2k");
    let header = parse_codestream_header(codestream).unwrap();
    let expected = load_fixture_rgb(include_bytes!(
        "../../../../tests/fixtures/jp2k/rgb_nomct.ppm"
    ));
    let crop = image::imageops::crop_imm(
        &expected,
        0,
        0,
        header.image_width - 3,
        header.image_height - 2,
    )
    .to_image();
    let job = Jp2kDecodeJob {
        data: Cow::Borrowed(codestream),
        expected_width: header.image_width,
        expected_height: header.image_height,
        rgb_color_space: true,
        backend: J2kBackendRequest::Cpu,
    };
    let mut cropped = job.clone();
    cropped.expected_width = crop.width();
    cropped.expected_height = crop.height();
    let requests = [cropped.clone(), job, cropped];
    let decoded = try_decode_batch_jp2k_with_j2k(&requests)
        .expect("valid CPU JP2K jobs should take the j2k batch fast path");
    assert_eq!(decoded.len(), requests.len());
    for (actual, expected) in decoded.iter().zip([&crop, &expected, &crop]) {
        assert_sample_buffer_matches_rgb_fixture(actual, expected);
    }
}

#[test]
fn materialize_jp2k_batch_outputs_preserves_order_and_converts_ycbcr() {
    let prepared =
        [Jp2kColorSpace::YCbCr, Jp2kColorSpace::Rgb].map(|output_colorspace| PreparedJp2kJob {
            input: &[],
            decoded_width: 1,
            decoded_height: 1,
            expected_width: 1,
            expected_height: 1,
            output_colorspace,
            row_bytes: 3,
            output_len: 3,
            backend: J2kBackendRequest::Cpu,
            request: j2k::DecodeRequest::Full,
        });
    let outputs = vec![vec![128, 128, 128], vec![10, 20, 30]];
    let decoded = materialize_jp2k_batch_outputs(&prepared, outputs).unwrap();

    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].data.as_u8().unwrap(), &[128, 128, 128]);
    assert_eq!(decoded[1].data.as_u8().unwrap(), &[10, 20, 30]);
}

#[test]
fn decode_batch_jp2k_preserves_order_and_per_tile_results() {
    let first_codestream = include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.j2k");
    let first_header = parse_codestream_header(first_codestream).unwrap();
    let second_codestream = include_bytes!("../../../../tests/fixtures/jp2k/ycbcr_420.j2k");
    let second_header = parse_codestream_header(second_codestream).unwrap();
    let jobs = [
        Jp2kDecodeJob {
            data: Cow::Borrowed(first_codestream),
            expected_width: first_header.image_width,
            expected_height: first_header.image_height,
            rgb_color_space: true,
            backend: J2kBackendRequest::Cpu,
        },
        Jp2kDecodeJob {
            data: Cow::Borrowed(second_codestream),
            expected_width: second_header.image_width,
            expected_height: second_header.image_height,
            rgb_color_space: false,
            backend: J2kBackendRequest::Cpu,
        },
    ];

    let first_expected = load_fixture_rgb(include_bytes!(
        "../../../../tests/fixtures/jp2k/rgb_nomct.ppm"
    ));
    let second_expected = load_fixture_rgb(include_bytes!(
        "../../../../tests/fixtures/jp2k/ycbcr_420.ppm"
    ));
    assert_ne!(first_expected.as_raw(), second_expected.as_raw());
    for jobs in [
        jobs.to_vec(),
        vec![jobs[1].clone(), jobs[0].clone(), jobs[1].clone()],
    ] {
        let decoded = decode_batch_jp2k(&jobs);
        assert_eq!(decoded.len(), jobs.len());
        for (actual, job) in decoded.into_iter().zip(&jobs) {
            let expected = if job.rgb_color_space {
                &first_expected
            } else {
                &second_expected
            };
            assert_sample_buffer_matches_rgb_fixture(&actual.unwrap(), expected);
        }
    }
}

#[test]
fn decode_batch_jp2k_reports_malformed_tile_without_losing_good_tiles() {
    let codestream = include_bytes!("../../../../tests/fixtures/jp2k/rgb_nomct.j2k");
    let header = parse_codestream_header(codestream).unwrap();
    let jobs = [
        Jp2kDecodeJob {
            data: Cow::Borrowed(codestream),
            expected_width: header.image_width,
            expected_height: header.image_height,
            rgb_color_space: true,
            backend: J2kBackendRequest::Cpu,
        },
        Jp2kDecodeJob {
            data: Cow::Borrowed(b"not j2k"),
            expected_width: header.image_width,
            expected_height: header.image_height,
            rgb_color_space: true,
            backend: J2kBackendRequest::Cpu,
        },
    ];

    let decoded = decode_batch_jp2k(&jobs);

    assert_eq!(decoded.len(), 2);
    assert!(decoded[0].is_ok());
    assert!(decoded[1].is_err());
}

#[test]
fn decode_batch_jp2k_reports_tile_failures_as_j2k_codec_errors_at_every_batch_size() {
    let good = rgb_job(J2kBackendRequest::Cpu);
    let mut malformed = good.clone();
    malformed.data = Cow::Borrowed(b"not j2k");
    let mut device = good.clone();
    device.backend = J2kBackendRequest::Metal;

    // One, two and three jobs take the three CPU batch routes.
    for count in 1..=3 {
        for (failing, reason) in [(&malformed, None), (&device, Some("device backend"))] {
            let mut jobs = vec![good.clone(); count];
            jobs[count - 1] = failing.clone();
            let mut decoded = decode_batch_jp2k(&jobs);
            assert_eq!(decoded.len(), count);
            let Err(WsiError::Codec {
                codec: "j2k",
                source,
            }) = decoded.pop().unwrap()
            else {
                panic!("a failed tile of {count} must be a j2k codec error");
            };
            if let Some(reason) = reason {
                assert!(source.to_string().contains(reason), "{source}");
            }
            assert!(decoded.iter().all(Result::is_ok), "{count} jobs");
        }
    }
}
