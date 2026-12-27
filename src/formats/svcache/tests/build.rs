use super::*;

fn aperio_rgb_tile(fill: u8, icc_profile: &[u8]) -> tempfile::NamedTempFile {
    use crate::formats::tiff_family::container::tags;
    use crate::formats::tiff_family::test_support::{build_tiff_tree, SyntheticIfd, SyntheticTag};

    let level = SyntheticIfd {
        tags: vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1),
            SyntheticTag::long(tags::IMAGE_LENGTH, 1),
            SyntheticTag::short(tags::BITS_PER_SAMPLE, 8),
            SyntheticTag::short(tags::COMPRESSION, 1),
            SyntheticTag::short(tags::PHOTOMETRIC, 2),
            SyntheticTag::ascii(
                tags::IMAGE_DESCRIPTION,
                "Aperio Image Library v12.0\n1x1 |ICC Profile = test",
            ),
            SyntheticTag::short(tags::SAMPLES_PER_PIXEL, 3),
            SyntheticTag::short(tags::PLANAR_CONFIGURATION, 1),
            SyntheticTag::long(tags::TILE_WIDTH, 1),
            SyntheticTag::long(tags::TILE_LENGTH, 1),
            SyntheticTag::blob_offsets(tags::TILE_OFFSETS, vec![vec![fill; 3]]),
            SyntheticTag::long_array(tags::TILE_BYTE_COUNTS, &[3]),
            SyntheticTag::bytes(tags::ICC_PROFILE, icc_profile.to_vec()),
        ],
        sub_ifds: Vec::new(),
    };
    let thumbnail = SyntheticIfd {
        tags: vec![
            SyntheticTag::long(tags::IMAGE_WIDTH, 1),
            SyntheticTag::long(tags::IMAGE_LENGTH, 1),
            SyntheticTag::short(tags::BITS_PER_SAMPLE, 8),
            SyntheticTag::short(tags::COMPRESSION, 1),
            SyntheticTag::short(tags::PHOTOMETRIC, 2),
            SyntheticTag::blob_offsets(tags::STRIP_OFFSETS, vec![vec![5; 3]]),
            SyntheticTag::short(tags::SAMPLES_PER_PIXEL, 3),
            SyntheticTag::long_array(tags::STRIP_BYTE_COUNTS, &[3]),
        ],
        sub_ifds: Vec::new(),
    };
    build_tiff_tree(&[level, thumbnail])
}

fn first_region_sample(slide: &Slide) -> u8 {
    let request = crate::RegionRequest::builder(0usize, 0usize, 0u32)
        .origin_px((0, 0))
        .size_px((1, 1))
        .build()
        .unwrap();
    slide.read_region(&request).unwrap().as_u8().unwrap()[0]
}

#[test]
fn public_cache_open_preserves_icc_and_rebuilt_cache_identity() {
    let icc_profile = [1, 2, 3, 4, 5];
    let source = aperio_rgb_tile(17, &icc_profile);
    let cache = default_svcache_path(source.path());
    let open = || {
        Slide::open_with_options(
            source.path(),
            crate::SlideOpenOptions::default().with_svcache_policy(SvcachePolicy::RequireFresh),
        )
        .unwrap()
    };

    build_svcache(source.path(), &cache).unwrap();
    let first = open();
    assert_eq!(
        first
            .dataset()
            .icc_profiles
            .values()
            .next()
            .map(Vec::as_slice),
        Some(icc_profile.as_slice())
    );
    let shared = std::sync::Arc::new(crate::TileCache::new(1024));
    first.replace_shared_tile_cache(shared.clone());
    assert_eq!(first_region_sample(&first), 17);
    // WHY: Windows requires the cache file to be closed before replacement.
    let first_id = first.dataset().id;
    drop(first);

    build_svcache(source.path(), &cache).unwrap();
    assert_eq!(first_id, open().dataset().id);

    let replacement = aperio_rgb_tile(93, &icc_profile);
    std::fs::copy(replacement.path(), source.path()).unwrap();
    build_svcache(source.path(), &cache).unwrap();
    let second = open();
    second.replace_shared_tile_cache(shared);

    assert_ne!(first_id, second.dataset().id);
    assert_eq!(first_region_sample(&second), 93);
}

#[test]
fn schema_five_without_color_metadata_is_stale_for_profiled_source() {
    let icc_profile = [1, 2, 3, 4, 5];
    let source = aperio_rgb_tile(17, &icc_profile);
    let cache = default_svcache_path(source.path());
    build_svcache(source.path(), &cache).unwrap();

    let (mut file, payload_start, mut metadata) = read_svcache(&cache).unwrap();
    let mut payload = tempfile::tempfile().unwrap();
    file.seek(SeekFrom::Start(payload_start)).unwrap();
    std::io::copy(&mut file, &mut payload).unwrap();
    drop(file);
    metadata.schema_version = PLANE_SCHEMA_VERSION;
    metadata.icc_profile_blobs.clear();
    metadata.icc_profiles.clear();
    metadata.source_icc_profiles.clear();
    for scene in &mut metadata.scenes {
        for series in &mut scene.series {
            for channel in &mut series.channels {
                channel.excitation_nm = None;
                channel.emission_nm = None;
            }
        }
    }
    for associated in &mut metadata.associated {
        associated.icc_profile_blob = None;
    }
    write_svcache_file(&cache, &metadata, payload).unwrap();

    let preferred = Slide::open_with_options(
        source.path(),
        crate::SlideOpenOptions::default().with_svcache_policy(SvcachePolicy::PreferFresh),
    )
    .unwrap();
    assert_eq!(
        preferred
            .dataset()
            .icc_profiles
            .values()
            .next()
            .map(Vec::as_slice),
        Some(icc_profile.as_slice())
    );
    assert_ne!(preferred.dataset().properties.vendor(), Some("svcache"));

    let required = Slide::open_with_options(
        source.path(),
        crate::SlideOpenOptions::default().with_svcache_policy(SvcachePolicy::RequireFresh),
    );
    assert!(matches!(required, Err(WsiError::UnsupportedFormat(_))));

    let selection = SvcacheTileSelection::new(0usize, 0usize, 0u32, 0, 0);
    assert_eq!(
        build_svcache_tiles(source.path(), &cache, &[selection]).unwrap(),
        0
    );
    let (_, _, merged) = read_svcache(&cache).unwrap();
    assert_eq!(merged.schema_version, SCHEMA_VERSION);
    assert_eq!(merged.icc_profile_blobs, [icc_profile]);
}

#[test]
fn metadata_shell_uses_the_cache_grid_of_each_tile_layout() {
    let level = |dimensions, tile_layout| Level {
        dimensions,
        downsample: 1.0,
        tile_layout,
    };
    let dataset = Dataset {
        id: DatasetId::new(42),
        scenes: vec![Scene {
            id: "scene-0".into(),
            name: None,
            series: vec![Series {
                id: "series-0".into(),
                axes: AxesShape::default(),
                levels: vec![
                    level(
                        (1_024, 768),
                        TileLayout::Regular {
                            tile_width: 128,
                            tile_height: 256,
                            tiles_across: 8,
                            tiles_down: 3,
                        },
                    ),
                    level(
                        (3_596, 2_912),
                        TileLayout::WholeLevel {
                            width: 3_596,
                            height: 2_912,
                            virtual_tile_width: 3_596,
                            virtual_tile_height: 2_912,
                        },
                    ),
                    level(
                        (513, 257),
                        TileLayout::Irregular {
                            tile_advance: (128.0, 128.0),
                            extra_tiles: (0, 0, 0, 0),
                            tiles: std::collections::HashMap::new(),
                        },
                    ),
                ],
                sample_type: SampleType::Uint8,
                channels: Vec::new(),
            }],
        }],
        associated_images: std::collections::HashMap::new(),
        properties: Properties::new(),
        icc_profiles: std::collections::HashMap::new(),
        source_icc_profiles: Vec::new(),
    };

    let scenes = metadata_shell(&dataset);
    let grids = scenes[0].series[0]
        .levels
        .iter()
        .map(|level| {
            (
                level.tile_width,
                level.tile_height,
                level.tiles_across,
                level.tiles_down,
            )
        })
        .collect::<Vec<_>>();

    assert_eq!(
        grids,
        [(128, 256, 8, 3), (256, 256, 15, 12), (256, 256, 3, 2)]
    );
    for level in &scenes[0].series[0].levels {
        assert!(level.tiles.is_empty());
        assert!(level.sparse_tiles.is_empty());
    }
}

#[test]
fn metadata_round_trip_preserves_color_and_channel_metadata_without_duplicate_blobs() {
    let profile = vec![1, 2, 3, 4, 5];
    let mut dataset = Dataset {
        id: DatasetId::new(42),
        scenes: vec![Scene {
            id: "scene-0".into(),
            name: Some("scene".into()),
            series: vec![Series {
                id: "series-0".into(),
                axes: AxesShape::default(),
                levels: vec![Level {
                    dimensions: (1, 1),
                    downsample: 1.0,
                    tile_layout: TileLayout::Regular {
                        tile_width: 1,
                        tile_height: 1,
                        tiles_across: 1,
                        tiles_down: 1,
                    },
                }],
                sample_type: SampleType::Uint8,
                channels: vec![ChannelInfo::new()
                    .with_name("DAPI")
                    .with_color([1, 2, 3])
                    .with_excitation_nm(405.0)
                    .with_emission_nm(450.0)],
            }],
        }],
        associated_images: std::collections::HashMap::from([(
            "label".into(),
            AssociatedImage::new((1, 1), SampleType::Uint8, 3).with_icc_profile(profile.clone()),
        )]),
        properties: Properties::new(),
        icc_profiles: std::collections::HashMap::from([(
            IccProfileKey::new(0usize.into(), 0usize.into()),
            profile.clone(),
        )]),
        source_icc_profiles: Vec::new(),
    };
    dataset.source_icc_profiles.push(SourceIccProfile::new(
        SourceIccProfileKey::new(0usize.into(), 0usize.into()),
        profile.clone(),
        IccProfileProvenance::TiffTag {
            ifd_id: 7,
            tag: 34_675,
        },
    ));

    let source = raw_jp2k_source();
    let mut metadata = partial_svcache_metadata(
        fingerprint_source(source.path()).unwrap(),
        Vec::new(),
        &dataset,
        metadata_shell(&dataset),
    );
    let mut payload = tempfile::tempfile().unwrap();
    let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1, 2, 3]).unwrap();
    let associated_profile = intern_icc_profile(&mut metadata.icc_profile_blobs, &profile);
    metadata.associated.push(AssociatedMeta {
        name: "label".into(),
        dimensions: (1, 1),
        tile: write_tile_payload(&mut payload, &tile).unwrap(),
        icc_profile_blob: Some(associated_profile),
    });

    assert_eq!(metadata.icc_profile_blobs, std::slice::from_ref(&profile));
    let restored = stored_dataset(source.path(), &metadata);
    let channel = &restored.scenes[0].series[0].channels[0];
    assert_eq!(channel.excitation_nm, Some(405.0));
    assert_eq!(channel.emission_nm, Some(450.0));
    assert_eq!(
        restored.associated_images["label"].icc_profile(),
        Some(profile.as_slice())
    );
    assert_eq!(
        restored
            .icc_profiles
            .get(&IccProfileKey::new(0usize.into(), 0usize.into())),
        Some(&profile)
    );
    assert_eq!(restored.source_icc_profiles, dataset.source_icc_profiles);
}

#[test]
fn dataset_identity_changes_when_cached_pixels_change() {
    let source = raw_jp2k_source();
    let mut first = single_level_svcache_metadata(source.path(), false, 1, 1, Vec::new());
    let mut payload = tempfile::tempfile().unwrap();
    let first_tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1, 2, 3]).unwrap();
    first.scenes[0].series[0].levels[0]
        .insert_tile_for_index(0, write_tile_payload(&mut payload, &first_tile).unwrap());
    let mut second = first.clone();
    let second_tile =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![4, 5, 6]).unwrap();
    second.scenes[0].series[0].levels[0].sparse_tiles.clear();
    second.scenes[0].series[0].levels[0]
        .insert_tile_for_index(0, write_tile_payload(&mut payload, &second_tile).unwrap());

    assert_ne!(
        stored_dataset(source.path(), &first).id,
        stored_dataset(source.path(), &second).id
    );
}

#[test]
fn dataset_identity_binds_identical_tile_bytes_to_their_slots() {
    let source = raw_jp2k_source();
    let mut payload = tempfile::tempfile().unwrap();
    let left = write_tile_payload(
        &mut payload,
        &CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1, 2, 3]).unwrap(),
    )
    .unwrap();
    let right = write_tile_payload(
        &mut payload,
        &CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![4, 5, 6]).unwrap(),
    )
    .unwrap();
    let first = single_level_svcache_metadata(
        source.path(),
        false,
        2,
        1,
        vec![Some(left.clone()), Some(right.clone())],
    );
    let second =
        single_level_svcache_metadata(source.path(), false, 2, 1, vec![Some(right), Some(left)]);

    assert_eq!(
        stored_dataset(source.path(), &first).id,
        stored_dataset(source.path(), &first.clone()).id
    );
    assert_ne!(
        stored_dataset(source.path(), &first).id,
        stored_dataset(source.path(), &second).id
    );
}

#[test]
fn sparse_svcache_merge_preserves_existing_tiles() {
    let mut existing_payload = tempfile::tempfile().unwrap();
    let tile =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1_u8, 2_u8, 3_u8]).unwrap();
    let existing_tile = write_tile_payload(&mut existing_payload, &tile).unwrap();
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("merge.svcache");
    let metadata =
        single_level_svcache_metadata(source.path(), false, 2, 1, vec![Some(existing_tile), None]);
    write_svcache_file(&out_path, &metadata, existing_payload).unwrap();

    let mut merged_payload = tempfile::tempfile().unwrap();
    let mut scenes = metadata.scenes.clone();
    scenes[0].series[0].levels[0].tiles.clear();

    copy_existing_svcache_tiles(&out_path, source.path(), &mut scenes, &mut merged_payload)
        .unwrap();

    let copied = scenes[0].series[0].levels[0]
        .populated_tiles()
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    assert_eq!(copied, [0]);
}

#[test]
fn merge_copies_nothing_from_a_level_whose_tile_grid_changed() {
    let mut existing_payload = tempfile::tempfile().unwrap();
    let tile =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1_u8, 2_u8, 3_u8]).unwrap();
    let first = write_tile_payload(&mut existing_payload, &tile).unwrap();
    let second = write_tile_payload(&mut existing_payload, &tile).unwrap();
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("regrid.svcache");
    let metadata =
        single_level_svcache_metadata(source.path(), false, 2, 1, vec![Some(first), Some(second)]);
    write_svcache_file(&out_path, &metadata, existing_payload).unwrap();

    for (tiles_across, tiles_down) in [(1, 2), (2, 2)] {
        let mut scenes =
            single_level_svcache_metadata(source.path(), false, tiles_across, tiles_down, vec![])
                .scenes;
        copy_existing_svcache_tiles(
            &out_path,
            source.path(),
            &mut scenes,
            &mut tempfile::tempfile().unwrap(),
        )
        .unwrap();

        assert_eq!(
            scenes[0].series[0].levels[0].populated_tiles().count(),
            0,
            "{tiles_across}x{tiles_down}"
        );
    }
}

fn z_stack_cache(
    source: &Path,
    out_path: &Path,
    planes: u32,
    schema_version: u32,
    indexes: &[u64],
) -> SvcacheMetadata {
    let mut payload = tempfile::tempfile().unwrap();
    let mut metadata = single_level_svcache_metadata(source, false, 2, 1, Vec::new());
    metadata.schema_version = schema_version;
    metadata.scenes[0].series[0].axes.z = planes;
    for &index in indexes {
        let sample = u8::try_from(index).unwrap();
        let tile = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![sample; 3]).unwrap();
        metadata.scenes[0].series[0].levels[0]
            .insert_tile_for_index(index, write_tile_payload(&mut payload, &tile).unwrap());
    }
    write_svcache_file(out_path, &metadata, payload).unwrap();
    metadata
}

fn empty_z_stack_scenes(metadata: &SvcacheMetadata, planes: u32) -> Vec<SceneMeta> {
    let mut scenes = metadata.scenes.clone();
    scenes[0].series[0].axes.z = planes;
    scenes[0].series[0].levels[0].sparse_tiles.clear();
    scenes
}

#[test]
fn merge_preserves_tiles_stored_for_every_plane() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("planes.svcache");
    // Index 2 is the first tile of plane z=1 on a 2x1 grid.
    let existing = z_stack_cache(source.path(), &out_path, 2, SCHEMA_VERSION, &[0, 2]);
    let mut scenes = empty_z_stack_scenes(&existing, 2);

    copy_existing_svcache_tiles(
        &out_path,
        source.path(),
        &mut scenes,
        &mut tempfile::tempfile().unwrap(),
    )
    .unwrap();

    let stored = |scenes: &[SceneMeta]| {
        scenes[0].series[0].levels[0]
            .populated_tiles()
            .map(|(index, tile)| (index, tile.sha256.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(stored(&scenes).len(), 2);
    assert_eq!(stored(&scenes), stored(&existing.scenes));
}

#[test]
fn merge_copies_nothing_when_the_plane_axes_changed() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    for (existing_planes, new_planes) in [(2, 1), (1, 2), (2, 3)] {
        let out_path = out_dir
            .path()
            .join(format!("axes-{existing_planes}-{new_planes}.svcache"));
        // Tile 1 is in range for one plane as for several.
        let existing = z_stack_cache(
            source.path(),
            &out_path,
            existing_planes,
            SCHEMA_VERSION,
            &[1],
        );
        let mut scenes = empty_z_stack_scenes(&existing, new_planes);

        copy_existing_svcache_tiles(
            &out_path,
            source.path(),
            &mut scenes,
            &mut tempfile::tempfile().unwrap(),
        )
        .unwrap();

        assert_eq!(
            scenes[0].series[0].levels[0].populated_tiles().count(),
            0,
            "{existing_planes} -> {new_planes} planes"
        );
    }
}

#[test]
fn merge_copies_nothing_from_a_legacy_cache_whose_tiles_name_no_plane() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    // Schema 4 stored whichever plane was requested under the plane-less index.
    let stacked_path = out_dir.path().join("legacy-stack.svcache");
    let stacked = z_stack_cache(source.path(), &stacked_path, 2, LEGACY_SCHEMA_VERSION, &[0]);
    let mut scenes = empty_z_stack_scenes(&stacked, 2);
    copy_existing_svcache_tiles(
        &stacked_path,
        source.path(),
        &mut scenes,
        &mut tempfile::tempfile().unwrap(),
    )
    .unwrap();
    assert_eq!(scenes[0].series[0].levels[0].populated_tiles().count(), 0);

    // A single-plane legacy cache has only one plane its tiles can name.
    let flat_path = out_dir.path().join("legacy-flat.svcache");
    let flat = z_stack_cache(source.path(), &flat_path, 1, LEGACY_SCHEMA_VERSION, &[0]);
    let mut scenes = empty_z_stack_scenes(&flat, 1);
    copy_existing_svcache_tiles(
        &flat_path,
        source.path(),
        &mut scenes,
        &mut tempfile::tempfile().unwrap(),
    )
    .unwrap();
    assert_eq!(scenes[0].series[0].levels[0].populated_tiles().count(), 1);
}

#[test]
fn source_with_an_empty_icc_profile_builds_a_cache_that_opens() {
    let source = aperio_rgb_tile(17, &[]);
    let cache = default_svcache_path(source.path());

    build_svcache(source.path(), &cache).unwrap();

    let cached = Slide::open(&cache).unwrap();
    assert!(cached.dataset().icc_profiles.is_empty());
    assert!(cached.dataset().source_icc_profiles.is_empty());
    assert_eq!(first_region_sample(&cached), 17);
    let fresh = Slide::open_with_options(
        source.path(),
        crate::SlideOpenOptions::default().with_svcache_policy(SvcachePolicy::RequireFresh),
    )
    .unwrap();
    assert_eq!(fresh.dataset().properties.vendor(), Some("svcache"));
    assert_eq!(first_region_sample(&fresh), 17);
}

#[test]
fn metadata_over_the_reader_limit_fails_the_build_and_keeps_the_old_cache() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("oversized.svcache");
    let readable = single_level_svcache_metadata(source.path(), false, 1, 1, Vec::new());
    write_svcache_file(&out_path, &readable, tempfile::tempfile().unwrap()).unwrap();
    let before = std::fs::read(&out_path).unwrap();

    // Each profile byte serializes as a JSON number and a comma.
    let mut oversized = readable.clone();
    oversized.icc_profile_blobs = vec![vec![7; 9 * 1024 * 1024]];
    let error =
        write_svcache_file(&out_path, &oversized, tempfile::tempfile().unwrap()).unwrap_err();

    assert!(
        matches!(
            error,
            WsiError::ResourceLimit {
                resource: "svcache metadata",
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&out_path).unwrap(), before);
    read_svcache(&out_path).unwrap();
}

#[test]
fn build_svcache_tiles_replace_rewrites_selected_tiles_when_cache_exists() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("viewport.svcache");
    let selections = [SvcacheTileSelection::new(
        SceneId::new(0),
        SeriesId::new(0),
        LevelIdx::new(0),
        0,
        0,
    )];

    let mut other_level = selections[0];
    other_level.level = LevelIdx::new(1);

    let first_written =
        build_svcache_tiles(source.path(), &out_path, &[selections[0], other_level]).unwrap();
    let merged_written = build_svcache_tiles(source.path(), &out_path, &selections).unwrap();
    let replaced_written =
        build_svcache_tiles_replace(source.path(), &out_path, &selections).unwrap();

    assert_eq!(first_written, 2);
    assert_eq!(merged_written, 0);
    assert_eq!(
        replaced_written, 1,
        "replace mode must not treat copied existing tiles as already populated"
    );

    let (_, _, metadata) = read_svcache(&out_path).unwrap();
    let level = &metadata.scenes[0].series[0].levels[0];
    assert!(
        level.tiles.is_empty(),
        "viewport caches must not serialize dense empty tile slots"
    );
    assert_eq!(level.sparse_tiles.len(), 1);
    assert_eq!(level.sparse_tiles[0].index, 0);
    let other_level = &metadata.scenes[0].series[0].levels[1];
    assert_eq!(
        other_level.populated_tiles().count(),
        0,
        "replace mode must not copy existing tiles"
    );

    let backend = SvcacheBackend;
    let reader = backend.open(&out_path).unwrap();
    reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();
}

#[test]
fn merging_a_window_into_a_complete_cache_keeps_the_file_and_associated_images() {
    let source = aperio_rgb_tile(17, &[1, 2, 3, 4, 5]);
    let cache = default_svcache_path(source.path());
    build_svcache(source.path(), &cache).unwrap();
    let before = std::fs::read(&cache).unwrap();
    let tile = |col| {
        SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), col, 0)
    };

    assert!(matches!(
        build_svcache_tiles(source.path(), &cache, &[tile(0), tile(1)]),
        Err(WsiError::TileRead { col: 1, .. })
    ));
    assert_eq!(
        build_svcache_tiles(source.path(), &cache, &[tile(0)]).unwrap(),
        0
    );

    assert!(
        std::fs::read(&cache).unwrap() == before,
        "a merge that adds no tiles must not rewrite a complete cache"
    );
    let cached = Slide::open_with_options(
        source.path(),
        crate::SlideOpenOptions::default().with_svcache_policy(SvcachePolicy::RequireFresh),
    )
    .unwrap();
    let thumbnail = cached.read_associated("thumbnail").unwrap();
    assert_eq!(thumbnail.data.as_u8().unwrap(), &[5, 5, 5]);
}

#[test]
fn merging_a_window_into_an_older_cache_that_is_still_fresh_keeps_the_file() {
    let source = raw_jp2k_source();
    let dir = tempfile::tempdir().unwrap();
    let current = dir.path().join("current.svcache");
    build_svcache(source.path(), &current).unwrap();
    let (mut file, payload_start, mut metadata) = read_svcache(&current).unwrap();
    let selection = SvcacheTileSelection::new(0usize, 0usize, 0u32, 0, 0);

    for schema_version in [PLANE_SCHEMA_VERSION, LEGACY_SCHEMA_VERSION] {
        let older = dir.path().join(format!("schema-{schema_version}.svcache"));
        let mut payload = tempfile::tempfile().unwrap();
        file.seek(SeekFrom::Start(payload_start)).unwrap();
        std::io::copy(&mut file, &mut payload).unwrap();
        metadata.schema_version = schema_version;
        write_svcache_file(&older, &metadata, payload).unwrap();
        assert!(svcache_matches_source(&older, source.path()).unwrap());
        let before = std::fs::read(&older).unwrap();

        assert_eq!(
            build_svcache_tiles(source.path(), &older, &[selection]).unwrap(),
            0
        );
        assert!(
            std::fs::read(&older).unwrap() == before,
            "schema {schema_version}"
        );
    }
}

#[test]
fn build_svcache_rejects_plane_variants_outside_source_axes() {
    let source = raw_jp2k_source();

    let z0 = SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), 0, 0)
        .with_plane(PlaneSelection::new(0, 0, 0));
    let z1 = SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), 0, 0)
        .with_plane(PlaneSelection::new(1, 0, 0));

    let out_dir = tempfile::tempdir().unwrap();
    let dense_path = out_dir.path().join("dense.svcache");
    assert!(matches!(
        build_svcache_tiles(source.path(), &dense_path, &[z1, z0]),
        Err(WsiError::PlaneOutOfRange { .. })
    ));

    let decoded_path = out_dir.path().join("decoded.svcache");
    let first =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1_u8, 2_u8, 3_u8]).unwrap();
    let second =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![4_u8, 5_u8, 6_u8]).unwrap();
    let error = build_svcache_tile_payloads_replace(
        source.path(),
        &decoded_path,
        &[(z1, second), (z0, first)],
    )
    .unwrap_err();
    assert!(matches!(error, WsiError::PlaneOutOfRange { .. }));
}

#[test]
fn build_svcache_tile_payloads_replace_writes_sparse_decoded_tiles() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let out_path = out_dir.path().join("decoded-tiles.svcache");
    let selection =
        SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), 0, 0);
    let tile =
        CpuTile::from_u8_interleaved(1, 1, 4, ColorSpace::Rgba, vec![11_u8, 22_u8, 33_u8, 44_u8])
            .unwrap();

    let written =
        build_svcache_tile_payloads_replace(source.path(), &out_path, &[(selection, tile)])
            .unwrap();

    assert_eq!(written, 1);
    let (_, _, metadata) = read_svcache(&out_path).unwrap();
    let level = &metadata.scenes[0].series[0].levels[0];
    assert!(level.tiles.is_empty());
    assert_eq!(level.sparse_tiles.len(), 1);

    let backend = SvcacheBackend;
    let reader = backend.open(&out_path).unwrap();
    let decoded = reader
        .read_tile_cpu(&TileRequest {
            scene: 0usize.into(),
            series: 0usize.into(),
            level: 0u32.into(),
            plane: PlaneSelection::default().into(),
            col: 0,
            row: 0,
        })
        .unwrap();
    assert_eq!(decoded.data.as_u8().unwrap(), &[11, 22, 33, 44]);
}

#[test]
fn svcache_complete_and_partial_builders_cover_merge_and_invalid_inputs() {
    let source = raw_jp2k_source();
    let out_dir = tempfile::tempdir().unwrap();
    let complete_path = out_dir.path().join("complete.svcache");
    build_svcache(source.path(), &complete_path).unwrap();
    let (_, _, complete) = read_svcache(&complete_path).unwrap();
    assert!(complete.complete);
    assert_eq!(complete.scenes.len(), 1);

    let selection =
        SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), 0, 0);
    let first = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![1, 2, 3]).unwrap();
    let second = CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![4, 5, 6]).unwrap();
    let merge_path = out_dir.path().join("merge-provided.svcache");
    assert_eq!(
        build_svcache_tile_payloads_merge(source.path(), &merge_path, &[(selection, first)])
            .unwrap(),
        1
    );
    assert_eq!(
        build_svcache_tile_payloads_merge(source.path(), &merge_path, &[(selection, second)])
            .unwrap(),
        0
    );

    for (name, invalid) in [
        (
            "negative",
            SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), -1, 0),
        ),
        (
            "coordinate",
            SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(0), 1, 0),
        ),
        (
            // The raw codestream exposes three resolution levels.
            "level",
            SvcacheTileSelection::new(SceneId::new(0), SeriesId::new(0), LevelIdx::new(3), 0, 0),
        ),
    ] {
        let path = out_dir.path().join(format!("invalid-{name}.svcache"));
        assert!(build_svcache_tiles(source.path(), &path, &[invalid]).is_err());
    }

    let out_of_range = |scene: usize, series: usize, level: u32| {
        let selection = SvcacheTileSelection::new(
            SceneId::new(scene),
            SeriesId::new(series),
            LevelIdx::new(level),
            0,
            0,
        );
        build_svcache_tiles(
            source.path(),
            &out_dir.path().join("out-of-range.svcache"),
            &[selection],
        )
        .unwrap_err()
    };
    assert!(matches!(
        out_of_range(1, 0, 0),
        WsiError::SceneOutOfRange { index: 1, count: 1 }
    ));
    assert!(matches!(
        out_of_range(0, 1, 0),
        WsiError::SeriesOutOfRange { index: 1, count: 1 }
    ));
    assert!(matches!(
        out_of_range(0, 0, 3),
        WsiError::LevelOutOfRange { level: 3, count: 3 }
    ));

    let u16_tile = CpuTile::new(
        1,
        1,
        1,
        ColorSpace::Grayscale,
        CpuTileLayout::Interleaved,
        CpuTileData::u16(vec![1]),
    )
    .unwrap();
    assert!(matches!(
        build_svcache_tile_payloads_replace(
            source.path(),
            &out_dir.path().join("u16.svcache"),
            &[(selection, u16_tile)]
        ),
        Err(WsiError::UnsupportedFormat(_))
    ));

    let unsupported_color =
        CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::YCbCr, vec![1, 2, 3]).unwrap();
    assert!(matches!(
        build_svcache_tile_payloads_replace(
            source.path(),
            &out_dir.path().join("ycbcr.svcache"),
            &[(selection, unsupported_color)]
        ),
        Err(WsiError::UnsupportedFormat(_))
    ));
}
