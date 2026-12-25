use super::*;
use crate::formats::tiff_family::container::TiffContainer;
use crate::formats::tiff_family::test_support::{
    build_bigtiff, build_tiff, build_tiff_tree, SyntheticIfd, SyntheticTag,
};
use std::io::Write;
use tempfile::NamedTempFile;

fn clone_tempfile(src: &NamedTempFile) -> NamedTempFile {
    let bytes = std::fs::read(src.path()).unwrap();
    let mut file = NamedTempFile::new().unwrap();
    file.write_all(&bytes).unwrap();
    file.flush().unwrap();
    file
}

#[test]
fn detect_tiled_tiff() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 768),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    assert!(interp.detect(&container));
}

#[test]
fn reject_non_tiled_tiff() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 768),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    assert!(!interp.detect(&container));
}

#[test]
fn reject_ndpi() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 768),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::long(tags::NDPI_MARKER, 1),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    assert!(!interp.detect(&container));
}

#[test]
fn interpret_single_level() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 768),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::short(tags::COMPRESSION, 7), // JPEG
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout = interp.interpret(&container).unwrap();

    assert_eq!(layout.dataset.scenes.len(), 1);
    let series = &layout.dataset.scenes[0].series[0];
    assert_eq!(series.levels.len(), 1);
    assert_eq!(series.levels[0].dimensions, (1024, 768));
    assert!((series.levels[0].downsample - 1.0).abs() < 0.001);

    match &series.levels[0].tile_layout {
        TileLayout::Regular {
            tile_width,
            tile_height,
            tiles_across,
            tiles_down,
        } => {
            assert_eq!(*tile_width, 256);
            assert_eq!(*tile_height, 256);
            assert_eq!(*tiles_across, 4);
            assert_eq!(*tiles_down, 3);
        }
        other => panic!("expected Regular tile layout, got: {:?}", other),
    }

    let key = TileSourceKey {
        scene: 0usize,
        series: 0usize,
        level: 0u32,
        z: 0,
        c: 0,
        t: 0,
    };
    assert!(layout.tile_sources.contains_key(&key));
    match layout.tile_sources.get(&key).unwrap() {
        TileSource::TiledIfd { compression, .. } => {
            assert_eq!(*compression, Compression::Jpeg);
        }
        other => panic!("expected TiledIfd, got: {:?}", other),
    }

    assert_eq!(layout.dataset.properties.vendor(), Some("generic-tiff"),);
    assert!(layout.dataset.properties.quickhash1().is_some());
}

#[test]
fn dataset_identity_is_path_independent_for_same_contents() {
    let file_a = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
        SyntheticTag::long(tags::IMAGE_LENGTH, 768),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
        SyntheticTag::short(tags::COMPRESSION, 7),
    ]]);
    let file_b = clone_tempfile(&file_a);

    let container_a = TiffContainer::open(file_a.path()).unwrap();
    let container_b = TiffContainer::open(file_b.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout_a = interp.interpret(&container_a).unwrap();
    let layout_b = interp.interpret(&container_b).unwrap();

    assert_eq!(layout_a.dataset.id, layout_b.dataset.id);
    assert_eq!(
        layout_a.dataset.properties.quickhash1(),
        layout_b.dataset.properties.quickhash1()
    );
}

#[test]
fn interpret_multi_level_sorted() {
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 512),
            SyntheticTag::long(tags::IMAGE_LENGTH, 384),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 2048),
            SyntheticTag::long(tags::IMAGE_LENGTH, 1536),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
        ],
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout = interp.interpret(&container).unwrap();

    let series = &layout.dataset.scenes[0].series[0];
    assert_eq!(series.levels.len(), 2);

    assert_eq!(series.levels[0].dimensions, (2048, 1536));
    assert!((series.levels[0].downsample - 1.0).abs() < 0.001);

    assert_eq!(series.levels[1].dimensions, (512, 384));
    assert!(series.levels[1].downsample > 1.0);
    assert!((series.levels[1].downsample - 4.0).abs() < 0.01);
}

#[test]
fn interpret_sorts_levels_whose_area_overflows_u64() {
    let level = |side: u64| {
        vec![
            SyntheticTag::long8(tags::IMAGE_WIDTH, side),
            SyntheticTag::long8(tags::IMAGE_LENGTH, side),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
        ]
    };
    let file = build_bigtiff(&[level(1 << 31), level(1 << 32)]);

    let container = TiffContainer::open(file.path()).unwrap();
    let layout = GenericTiffInterpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels[0].dimensions, (1 << 32, 1 << 32));
    assert_eq!(levels[1].dimensions, (1 << 31, 1 << 31));
    assert!((levels[1].downsample - 2.0).abs() < 0.001);
}

#[test]
fn jpeg_tables_are_read_per_level_with_level0_fallback() {
    let level0_tables = [0xFF, 0xD8, 0x00, 0x00];
    let level1_tables = [0xFF, 0xD8, 0x11, 0x11];
    let level = |side: u32| {
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, side),
            SyntheticTag::long(tags::IMAGE_LENGTH, side),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
            SyntheticTag::short(tags::COMPRESSION, 7),
        ]
    };
    let with_tables = |mut ifd: Vec<_>, tables: [u8; 4]| {
        ifd.push(SyntheticTag::bytes(tags::JPEG_TABLES, tables.to_vec()));
        ifd
    };
    let file = build_tiff(&[
        with_tables(level(2048), level0_tables),
        with_tables(level(1024), level1_tables),
        level(512),
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let layout = GenericTiffInterpreter.interpret(&container).unwrap();

    for (level, expected) in [(0, level0_tables), (1, level1_tables), (2, level0_tables)] {
        let key = TileSourceKey {
            scene: 0,
            series: 0,
            level,
            z: 0,
            c: 0,
            t: 0,
        };
        match &layout.tile_sources[&key] {
            TileSource::TiledIfd { jpeg_tables, .. } => {
                assert_eq!(jpeg_tables.as_deref(), Some(&expected[..]), "level {level}");
            }
            other => panic!("expected TiledIfd, got: {:?}", other),
        }
    }
}

#[test]
fn interpret_stripped_as_associated() {
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 768),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 400),
            SyntheticTag::long(tags::IMAGE_LENGTH, 300),
            SyntheticTag::short(tags::COMPRESSION, 7),
            SyntheticTag::long(tags::STRIP_OFFSETS, 100),
            SyntheticTag::long(tags::STRIP_BYTE_COUNTS, 500),
            SyntheticTag::bytes(tags::JPEG_TABLES, vec![0xFF, 0xD8, 0xFF, 0xD9]),
        ],
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout = interp.interpret(&container).unwrap();

    assert_eq!(layout.dataset.scenes[0].series[0].levels.len(), 1);

    assert!(layout.dataset.associated_images.contains_key("image_0"));
    let ai = &layout.dataset.associated_images["image_0"];
    assert_eq!(ai.dimensions, (400, 300));

    assert!(layout.associated_sources.contains_key("image_0"));
    match layout.associated_sources.get("image_0").unwrap() {
        TileSource::Stripped {
            jpeg_tables,
            strip_offsets,
            strip_byte_counts,
            ..
        } => {
            assert_eq!(jpeg_tables.as_deref(), Some(&[0xFF, 0xD8, 0xFF, 0xD9][..]));
            assert_eq!(strip_offsets.as_slice(), &[100]);
            assert_eq!(strip_byte_counts.as_slice(), &[500]);
        }
        other => panic!("expected Stripped, got: {:?}", other),
    }
}

#[test]
fn interpret_ignores_associated_only_icc_for_main_series() {
    let file = build_tiff(&[
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1024),
            SyntheticTag::long(tags::IMAGE_LENGTH, 768),
            SyntheticTag::long(tags::TILE_WIDTH, 256),
            SyntheticTag::long(tags::TILE_LENGTH, 256),
        ],
        vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 400),
            SyntheticTag::long(tags::IMAGE_LENGTH, 300),
            SyntheticTag::long(tags::STRIP_OFFSETS, 100),
            SyntheticTag::long(tags::STRIP_BYTE_COUNTS, 500),
            SyntheticTag::bytes(tags::ICC_PROFILE, vec![1, 2, 3, 4]),
        ],
    ]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout = interp.interpret(&container).unwrap();

    assert!(layout.dataset.source_icc_profiles.is_empty());
    assert!(layout.dataset.icc_profiles.is_empty());
    assert!(layout.dataset.associated_images.contains_key("image_0"));
}

#[test]
fn interpret_no_tiled_ifds_returns_error() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 400),
        SyntheticTag::long(tags::IMAGE_LENGTH, 300),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let result = interp.interpret(&container);
    assert!(result.is_err());
    let msg = result.unwrap_err().to_string();
    assert!(
        msg.contains("No tiled IFDs"),
        "expected 'No tiled IFDs', got: {}",
        msg,
    );
}

#[test]
fn interpret_axes_default() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 512),
        SyntheticTag::long(tags::IMAGE_LENGTH, 512),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout = interp.interpret(&container).unwrap();

    let axes = layout.dataset.scenes[0].series[0].axes;
    assert_eq!(axes, AxesShape { z: 1, c: 1, t: 1 });
}

#[test]
fn interpret_tile_count_ceil() {
    let file = build_tiff(&[vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 1000),
        SyntheticTag::long(tags::IMAGE_LENGTH, 500),
        SyntheticTag::long(tags::TILE_WIDTH, 256),
        SyntheticTag::long(tags::TILE_LENGTH, 256),
    ]]);

    let container = TiffContainer::open(file.path()).unwrap();
    let interp = GenericTiffInterpreter;
    let layout = interp.interpret(&container).unwrap();

    match &layout.dataset.scenes[0].series[0].levels[0].tile_layout {
        TileLayout::Regular {
            tiles_across,
            tiles_down,
            ..
        } => {
            assert_eq!(*tiles_across, 4);
            assert_eq!(*tiles_down, 2);
        }
        other => panic!("expected Regular, got: {:?}", other),
    }
}

/// A 2x2 image of one tile, without its offsets. `bits` holds one value per sample.
fn tiled_image_tags(compression: u16, bits: &[u32], format: u32) -> Vec<SyntheticTag> {
    vec![
        SyntheticTag::long(tags::IMAGE_WIDTH, 2),
        SyntheticTag::long(tags::IMAGE_LENGTH, 2),
        SyntheticTag::long(tags::TILE_WIDTH, 2),
        SyntheticTag::long(tags::TILE_LENGTH, 2),
        SyntheticTag::short(tags::COMPRESSION, compression),
        SyntheticTag::short(tags::PHOTOMETRIC, if bits.len() == 3 { 2 } else { 1 }),
        SyntheticTag::short(tags::SAMPLES_PER_PIXEL, bits.len() as u16),
        SyntheticTag::long_array(tags::BITS_PER_SAMPLE, bits),
        SyntheticTag::long_array(tags::SAMPLE_FORMAT, &vec![format; bits.len()]),
    ]
}

fn interpreted_sample_type(ifd_tags: Vec<SyntheticTag>) -> Result<SampleType, TiffParseError> {
    let file = build_tiff(&[ifd_tags]);
    let container = TiffContainer::open(file.path()).unwrap();
    let layout = GenericTiffInterpreter.interpret(&container)?;
    Ok(layout.dataset.scenes[0].series[0].sample_type)
}

#[test]
fn tiled_sample_type_covers_only_combinations_the_reader_decodes() {
    use SampleType::{Float32, Uint16, Uint8};

    let plain = (tags::PREDICTOR, 1);
    // Compression, BitsPerSample, SampleFormat, one more tag, expected type.
    let cases = [
        (1, vec![16; 3], 1, plain, Uint16),
        (8, vec![16], 1, (tags::PREDICTOR, 2), Uint16),
        (1, vec![32], 3, plain, Float32),
        (1, vec![8; 3], 1, plain, Uint8),
        // JPEG, JPEG 2000 and JPEG XR decode to 8 bits whatever their sample tags say.
        (7, vec![16; 3], 1, plain, Uint8),
        (7, vec![8, 16, 8], 1, plain, Uint8),
        (33004, vec![16; 3], 1, plain, Uint8),
        (22610, vec![16; 3], 1, plain, Uint8),
        // The reader rejects the rest.
        (1, vec![16; 3], 2, plain, Uint8),
        (1, vec![32; 3], 3, plain, Uint8),
        (8, vec![32], 3, (tags::PREDICTOR, 2), Uint8),
        (8, vec![32], 3, (tags::PREDICTOR, 3), Uint8),
        (1, vec![16; 3], 1, (tags::PLANAR_CONFIGURATION, 2), Uint8),
    ];
    for (compression, bits, format, (tag, value), expected) in cases {
        let mut ifd_tags = tiled_image_tags(compression, &bits, format);
        ifd_tags.push(SyntheticTag::short(tag, value));
        assert_eq!(
            interpreted_sample_type(ifd_tags).unwrap(),
            expected,
            "compression={compression} bits={bits:?} format={format} tag {tag}={value}"
        );
    }

    let mixed = tiled_image_tags(1, &[8, 16, 8], 1);
    assert!(matches!(
        interpreted_sample_type(mixed),
        Err(TiffParseError::InvalidTag { .. })
    ));
}

#[test]
fn tiled_slides_report_the_sample_type_their_tiles_decode_to() {
    let rgb16: Vec<u16> = (0..12).map(|index| index * 5000).collect();
    let gray32 = [0.25f32, -1.5, 3.0, 1024.0];
    let open_and_read = |mut ifd_tags: Vec<SyntheticTag>, tile: Vec<u8>| {
        ifd_tags.push(SyntheticTag::long(
            tags::TILE_BYTE_COUNTS,
            tile.len() as u32,
        ));
        ifd_tags.push(SyntheticTag::blob_offsets(tags::TILE_OFFSETS, vec![tile]));
        let file = build_tiff_tree(&[SyntheticIfd {
            tags: ifd_tags,
            sub_ifds: Vec::new(),
        }]);
        let slide = crate::Slide::open(file.path()).unwrap();
        let tile = slide
            .read_tile(&TileRequest::new(0usize, 0usize, 0u32, 0, 0))
            .unwrap();
        (slide.dataset().scenes[0].series[0].sample_type, tile)
    };

    let (sample_type, tile) = open_and_read(
        tiled_image_tags(1, &[16; 3], 1),
        rgb16.iter().copied().flat_map(u16::to_le_bytes).collect(),
    );
    assert_eq!(sample_type, SampleType::Uint16);
    assert_eq!(tile.data.as_u16(), Some(rgb16.as_slice()));

    let (sample_type, tile) = open_and_read(
        tiled_image_tags(1, &[32], 3),
        gray32.into_iter().flat_map(f32::to_le_bytes).collect(),
    );
    assert_eq!(sample_type, SampleType::Float32);
    assert_eq!(tile.data.sample_type(), sample_type);
}

/// A strip-only image whose strip entries all point at one placeholder byte.
#[derive(Clone, Copy)]
struct StripImage {
    width: u32,
    height: u32,
    rows_per_strip: Option<u32>,
    samples: u16,
    bits: u16,
    compression: u16,
    photometric: u16,
    predictor: u16,
    planar: u16,
    orientation: u16,
}

impl StripImage {
    const RGB: Self = Self {
        width: 300,
        height: 200,
        rows_per_strip: Some(16),
        samples: 3,
        bits: 8,
        compression: 1,
        photometric: 2,
        predictor: 1,
        planar: 1,
        orientation: 1,
    };
    const GRAY: Self = Self {
        samples: 1,
        photometric: 1,
        ..Self::RGB
    };

    fn size(self, width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            ..self
        }
    }
    fn rows_per_strip(self, rows_per_strip: Option<u32>) -> Self {
        Self {
            rows_per_strip,
            ..self
        }
    }
    fn samples(self, samples: u16) -> Self {
        Self { samples, ..self }
    }
    fn bits(self, bits: u16) -> Self {
        Self { bits, ..self }
    }
    fn compression(self, compression: u16) -> Self {
        Self {
            compression,
            ..self
        }
    }
    fn photometric(self, photometric: u16) -> Self {
        Self {
            photometric,
            ..self
        }
    }
    fn predictor(self, predictor: u16) -> Self {
        Self { predictor, ..self }
    }
    fn planar(self, planar: u16) -> Self {
        Self { planar, ..self }
    }
    fn orientation(self, orientation: u16) -> Self {
        Self {
            orientation,
            ..self
        }
    }

    fn expected_strips(self) -> usize {
        let rows = self.rows_per_strip.unwrap_or(self.height).min(self.height);
        let planes = if self.planar == 2 && self.samples == 3 {
            3
        } else {
            1
        };
        self.height.div_ceil(rows.max(1)) as usize * planes
    }

    fn tags(self) -> Vec<SyntheticTag> {
        self.tags_with_strips(self.expected_strips())
    }

    fn tags_with_strips(self, strips: usize) -> Vec<SyntheticTag> {
        let mut tags = vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, self.width),
            SyntheticTag::long(tags::IMAGE_LENGTH, self.height),
            SyntheticTag::long_array(
                tags::BITS_PER_SAMPLE,
                &vec![u32::from(self.bits); usize::from(self.samples)],
            ),
            SyntheticTag::short(tags::COMPRESSION, self.compression),
            SyntheticTag::short(tags::PHOTOMETRIC, self.photometric),
            SyntheticTag::short(tags::ORIENTATION, self.orientation),
            SyntheticTag::short(tags::SAMPLES_PER_PIXEL, self.samples),
            SyntheticTag::short(tags::PLANAR_CONFIGURATION, self.planar),
            SyntheticTag::short(tags::PREDICTOR, self.predictor),
            SyntheticTag::long_array(tags::STRIP_OFFSETS, &vec![8; strips]),
            SyntheticTag::long_array(tags::STRIP_BYTE_COUNTS, &vec![1; strips]),
        ];
        if let Some(rows) = self.rows_per_strip {
            tags.push(SyntheticTag::long(tags::ROWS_PER_STRIP, rows));
        }
        tags
    }
}

fn detects(ifds: &[Vec<SyntheticTag>]) -> bool {
    let file = build_tiff(ifds);
    GenericTiffInterpreter.detect(&TiffContainer::open(file.path()).unwrap())
}

#[test]
fn detects_strip_only_images_the_stripped_reader_decodes() {
    let rgb = StripImage::RGB;
    let gray = StripImage::GRAY;
    let cases = [
        ("uncompressed RGB", rgb),
        ("uncompressed planar RGB", rgb.planar(2)),
        ("LZW RGB with predictor", rgb.compression(5).predictor(2)),
        ("Deflate grayscale", gray.compression(8)),
        ("Adobe Deflate grayscale", gray.compression(32946)),
        ("Zstd RGB", rgb.compression(50000)),
        ("PackBits grayscale", gray.compression(32773)),
        ("MinIsWhite LZW", gray.compression(5).photometric(0)),
        ("JPEG YCbCr", rgb.compression(7).photometric(6)),
        ("JPEG RGB", rgb.compression(7)),
        ("JPEG grayscale", gray.compression(7)),
        ("planar tag on one sample", gray.compression(5).planar(2)),
        // Uncompressed tiles read only their own rows, so one strip may hold
        // more than the decoded-image limit.
        (
            "uncompressed single strip over the decoded-image limit",
            rgb.size(40_000, 40_000).rows_per_strip(None),
        ),
        (
            "RowsPerStrip beyond the image height",
            rgb.compression(5).rows_per_strip(Some(u32::MAX)),
        ),
    ];
    for (name, image) in cases {
        assert!(detects(&[image.tags()]), "{name} should be detected");
    }
}

#[test]
fn declines_strip_only_images_the_stripped_reader_cannot_decode() {
    let rgb = StripImage::RGB;
    let gray = StripImage::GRAY;
    let cases = [
        ("16-bit grayscale", gray.bits(16)),
        ("palette", gray.photometric(3)),
        ("RGBA", rgb.samples(4)),
        ("CMYK", rgb.samples(4).photometric(5)),
        ("uncompressed YCbCr", rgb.photometric(6)),
        ("MinIsWhite JPEG", gray.compression(7).photometric(0)),
        ("predictor without compression", rgb.predictor(2)),
        ("floating-point predictor", rgb.compression(5).predictor(3)),
        ("old-style JPEG", rgb.compression(6).photometric(6)),
        ("unknown compression", rgb.compression(34712)),
        ("planar LZW", rgb.compression(5).planar(2)),
        ("rotated", rgb.orientation(3)),
        ("zero RowsPerStrip", rgb.rows_per_strip(Some(0))),
        (
            "JPEG wider than one frame",
            rgb.compression(7).photometric(6).size(70_000, 200),
        ),
        (
            "compressed strip over the decoded-image limit",
            rgb.compression(5).size(40_000, 40_000).rows_per_strip(None),
        ),
    ];
    for (name, image) in cases {
        assert!(!detects(&[image.tags()]), "{name} should be declined");
    }

    let short_table = rgb.tags_with_strips(rgb.expected_strips() - 1);
    assert!(
        !detects(&[short_table]),
        "short strip table should be declined"
    );

    let mut text_rows = rgb.rows_per_strip(None).tags();
    text_rows.push(SyntheticTag::ascii(tags::ROWS_PER_STRIP, "16"));
    assert!(
        !detects(&[text_rows]),
        "unreadable RowsPerStrip should be declined"
    );
}

#[test]
fn strip_only_tiff_opens_its_largest_image_as_the_level() {
    let thumbnail = StripImage::RGB.size(64, 48);
    let main = StripImage::RGB.compression(5);
    let same_size_page = StripImage::RGB.compression(8);
    let file = build_tiff(&[thumbnail.tags(), main.tags(), same_size_page.tags()]);
    let container = TiffContainer::open(file.path()).unwrap();
    assert!(GenericTiffInterpreter.detect(&container));

    let layout = GenericTiffInterpreter.interpret(&container).unwrap();

    let levels = &layout.dataset.scenes[0].series[0].levels;
    assert_eq!(levels.len(), 1);
    assert_eq!(levels[0].dimensions, (300, 200));
    match &layout.tile_sources[&TileSourceKey::plane0(0)] {
        TileSource::StrippedLevel {
            ifd_id,
            compression,
            ..
        } => {
            assert_eq!(*ifd_id, container.top_ifds()[1]);
            assert_eq!(*compression, Compression::Lzw);
        }
        other => panic!("expected StrippedLevel, got: {other:?}"),
    }
    let mut associated: Vec<_> = layout.dataset.associated_images.keys().collect();
    associated.sort();
    assert_eq!(associated, ["image_0", "image_2"]);
}

#[test]
fn strip_only_tiff_with_unsupported_largest_image_is_declined() {
    // Opening the supported thumbnail would pass it off as the slide.
    let thumbnail = StripImage::RGB.size(64, 48);
    let main = StripImage::GRAY.bits(16);
    let file = build_tiff(&[thumbnail.tags(), main.tags()]);
    let container = TiffContainer::open(file.path()).unwrap();

    assert!(!GenericTiffInterpreter.detect(&container));
    let err = GenericTiffInterpreter.interpret(&container).unwrap_err();
    assert!(err.to_string().contains("No tiled IFDs"), "{err}");
}

#[test]
fn stripped_level_records_clamped_rows_per_strip_and_jpeg_tables() {
    let tables = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x02, 0xFF, 0xD9];
    let mut jpeg = StripImage::RGB
        .compression(7)
        .photometric(6)
        .rows_per_strip(Some(u32::MAX))
        .tags();
    jpeg.push(SyntheticTag::bytes(tags::JPEG_TABLES, tables.clone()));
    let without_rows = StripImage::GRAY.rows_per_strip(None).tags();

    for (ifd, expected_tables) in [(jpeg, Some(tables)), (without_rows, None)] {
        let file = build_tiff(&[ifd]);
        let container = TiffContainer::open(file.path()).unwrap();
        let layout = GenericTiffInterpreter.interpret(&container).unwrap();
        match &layout.tile_sources[&TileSourceKey::plane0(0)] {
            TileSource::StrippedLevel {
                rows_per_strip,
                jpeg_tables,
                ..
            } => {
                assert_eq!(*rows_per_strip, 200);
                assert_eq!(jpeg_tables, &expected_tables);
            }
            other => panic!("expected StrippedLevel, got: {other:?}"),
        }
    }
}

#[test]
fn strip_only_olympus_vsi_is_declined() {
    let source = build_tiff(&[StripImage::RGB.tags()]);
    let dir = tempfile::tempdir().unwrap();
    for (name, detected) in [
        ("slide.tif", true),
        ("slide.vsi", false),
        ("slide.VSI", false),
    ] {
        let path = dir.path().join(name);
        std::fs::copy(source.path(), &path).unwrap();
        let container = TiffContainer::open(&path).unwrap();
        assert_eq!(
            GenericTiffInterpreter.detect(&container),
            detected,
            "{name}"
        );
    }
}
