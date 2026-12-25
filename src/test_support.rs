pub(crate) mod locations;

use crate::{
    AxesShape, ChannelInfo, CpuTile, Dataset, DatasetId, Level, LevelIdx, PlaneIdx, PlaneSelection,
    RegionRequest, SampleType, Scene, SceneId, Series, SeriesId, TileLayout, WsiError,
};

/// `Result::expect_err` for success types without `Debug`.
#[track_caller]
pub(crate) fn expect_error<T>(result: Result<T, WsiError>, context: &str) -> WsiError {
    match result {
        Ok(_) => panic!("{context}"),
        Err(error) => error,
    }
}

#[track_caller]
pub(crate) fn invalid_slide_message(error: WsiError) -> String {
    match error {
        WsiError::InvalidSlide { message, .. } => message,
        other => panic!("expected InvalidSlide, got {other:?}"),
    }
}

/// Removes the JFIF segment so tests can assign untransformed RGB semantics to the samples.
pub(crate) fn jpeg_without_jfif(jpeg: &[u8]) -> Vec<u8> {
    assert_eq!(&jpeg[..4], &[0xff, 0xd8, 0xff, 0xe0]);
    assert_eq!(&jpeg[6..11], b"JFIF\0");
    let end = 4 + usize::from(u16::from_be_bytes([jpeg[4], jpeg[5]]));
    let mut output = jpeg[..2].to_vec();
    output.extend_from_slice(&jpeg[end..]);
    output
}

pub(crate) struct JpegTestSegment<'a> {
    pub(crate) marker: u8,
    /// Offset of the marker's `0xFF` prefix.
    pub(crate) start: usize,
    /// Offset of the byte after the segment.
    pub(crate) end: usize,
    pub(crate) payload: &'a [u8],
}

/// Excludes SOI and stops after the first SOS, or after EOI when there is no scan.
pub(crate) fn jpeg_segments_through_first_scan(jpeg: &[u8]) -> Vec<JpegTestSegment<'_>> {
    let mut segments = Vec::new();
    for segment in j2k_jpeg::iter_segments(jpeg) {
        let segment = segment.expect("test JPEG marker segments are well formed");
        if segment.marker == 0xD8 {
            continue;
        }
        segments.push(JpegTestSegment {
            marker: segment.marker,
            start: segment.marker_offset,
            end: segment.payload_offset + segment.payload.len(),
            payload: segment.payload,
        });
        if segment.marker == 0xDA {
            break;
        }
    }
    segments
}

pub(crate) struct RegularLevelForTest {
    pub(crate) dimensions: (u64, u64),
    pub(crate) tile_width: u32,
    pub(crate) tile_height: u32,
    pub(crate) tiles_across: u64,
    pub(crate) tiles_down: u64,
}

pub(crate) fn rgb_channels_for_test() -> Vec<ChannelInfo> {
    ["R", "G", "B"]
        .into_iter()
        .map(|name| ChannelInfo {
            name: Some(name.into()),
            color: None,
            excitation_nm: None,
            emission_nm: None,
        })
        .collect()
}

pub(crate) fn regular_rgb_dataset_for_test(
    dataset_id: DatasetId,
    scene_id: &str,
    series_id: &str,
    level: RegularLevelForTest,
) -> Dataset {
    Dataset::new(
        dataset_id,
        vec![Scene {
            id: scene_id.into(),
            name: None,
            series: vec![Series::new(
                series_id,
                AxesShape::default(),
                vec![Level::new(
                    level.dimensions,
                    1.0,
                    TileLayout::Regular {
                        tile_width: level.tile_width,
                        tile_height: level.tile_height,
                        tiles_across: level.tiles_across,
                        tiles_down: level.tiles_down,
                    },
                )],
                SampleType::Uint8,
                rgb_channels_for_test(),
            )],
        }],
    )
}

pub(crate) fn load_fixture_rgb(ppm_bytes: &[u8]) -> image::RgbImage {
    image::load_from_memory_with_format(ppm_bytes, image::ImageFormat::Pnm)
        .expect("load reference PPM")
        .into_rgb8()
}

pub(crate) fn assert_cpu_tile_matches_rgb_fixture_with_tolerance(
    image: &CpuTile,
    expected_rgb: &image::RgbImage,
    max_channel_delta: u8,
    max_avg_channel_delta_x100: u64,
    label: &str,
) {
    assert_eq!(image.width, expected_rgb.width());
    assert_eq!(image.height, expected_rgb.height());
    let actual = image.data.as_u8().unwrap();
    let expected = expected_rgb.as_raw();
    assert_eq!(actual.len(), expected.len());

    let mut total_delta = 0u64;
    let mut max_delta = 0u8;
    for (actual, expected) in actual.iter().zip(expected.iter()) {
        let delta = actual.abs_diff(*expected);
        total_delta += u64::from(delta);
        max_delta = max_delta.max(delta);
    }

    let avg_delta_x100 = if actual.is_empty() {
        0
    } else {
        (total_delta * 100) / actual.len() as u64
    };

    assert!(
        max_delta <= max_channel_delta,
        "{label} drift too large: max channel delta {max_delta} > {max_channel_delta}",
    );
    assert!(
        avg_delta_x100 <= max_avg_channel_delta_x100,
        "{label} drift too large: average channel delta {:.2} > {:.2}",
        avg_delta_x100 as f64 / 100.0,
        max_avg_channel_delta_x100 as f64 / 100.0,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn region_request(
    scene: usize,
    series: usize,
    level: u32,
    plane: PlaneSelection,
    x: i64,
    y: i64,
    w: u32,
    h: u32,
) -> RegionRequest {
    RegionRequest {
        scene: SceneId::new(scene),
        series: SeriesId::new(series),
        level: LevelIdx::new(level),
        plane: PlaneIdx::new(plane),
        origin_px: (x, y),
        size_px: (w, h),
    }
}

pub(crate) fn required_fixture_path(variable: &str) -> std::path::PathBuf {
    let path = std::env::var_os(variable)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| panic!("{variable} must name the required fixture"));
    assert!(
        path.exists(),
        "configured {variable} is missing: {}",
        path.display()
    );
    path
}

pub(crate) fn required_corpus_fixture(alias: &str) -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let entry =
        wsi_rs_test_support::corpus::public_entry(alias).unwrap_or_else(|error| panic!("{error}"));
    wsi_rs_test_support::corpus::resolve_entry_path(&entry, root)
        .unwrap_or_else(|| panic!("required corpus fixture {alias} is missing; run scripts/parity-corpus-fetch.sh {alias}"))
}

/// Replaces `path` with a byte-identical copy that identity checks see as a
/// different file. Returns the moved original, which open handles keep reading.
#[cfg(unix)]
pub(crate) fn replace_file_with_copy(path: &std::path::Path) -> std::path::PathBuf {
    let bytes = std::fs::read(path).expect("read the file to replace");
    let original = path.with_extension("open-inode");
    std::fs::rename(path, &original).expect("move the original file aside");
    std::fs::write(path, bytes).expect("write the replacement file");
    original
}
