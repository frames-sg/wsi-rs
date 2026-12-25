use super::*;
pub(super) fn test_dicom_image_with_transfer_syntax(
    sop_instance_uid: &str,
    grid: DicomGrid,
    transfer_syntax_uid: &str,
) -> Arc<DicomImage> {
    Arc::new(DicomImage {
        sop_instance_uid: sop_instance_uid.into(),
        transfer_syntax_uid: transfer_syntax_uid.into(),
        transfer_syntax: DicomTransferSyntax::from_uid(transfer_syntax_uid)
            .expect("supported test transfer syntax"),
        photometric_interpretation: "RGB".into(),
        samples_per_pixel: 3,
        planar_configuration: Some(0),
        bit_depth: DicomBitDepth::Eight,
        width: 4096,
        height: 4096,
        tile_width: 512,
        tile_height: 512,
        tiles_across: 8,
        tiles_down: 8,
        number_of_frames: 1,
        grid,
        pixel_spacing: None,
        objective_lens_power: None,
        icc_profile: Vec::new(),
        frame_store: DicomFrameStore {
            path: Arc::from(Path::new(&format!("{sop_instance_uid}.dcm"))),
            // Any existing file: tests that read or locate frames set their own source.
            source_identity: FileIdentity::from_path(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
            )
            .expect("crate manifest identity"),
            source_len: 0,
            location_file: std::sync::OnceLock::new(),
            encoded_unit_bytes: crate::SlideLimits::default().encoded_unit_bytes(),
            native_pixel_data: None,
            encapsulated_frames: Mutex::new(None),
            compressed_frame_cache: Mutex::new(test_private_cache()),
        },
        decoded_frame_cache: Mutex::new(test_private_cache()),
    })
}

fn test_private_cache<K: std::hash::Hash + Eq, V>() -> PrivateCache<K, V> {
    let mut budget = CacheConfig::deterministic()
        .with_shared_tile_bytes(4 * 1024)
        .private_cache_budget(1);
    PrivateCache::new(budget.allocate_share())
}

pub(super) fn frame_index_built(image: &DicomImage) -> bool {
    image
        .frame_store
        .encapsulated_frames
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .is_some()
}

pub(super) fn dataset_for_levels(levels: &[DicomLevel]) -> Dataset {
    let base_width = levels.first().map_or(1, |level| level.width);
    Dataset::new(
        DatasetId::new(1),
        vec![Scene::new(
            "scene_0",
            vec![Series::new(
                "series_0",
                AxesShape::default(),
                levels
                    .iter()
                    .map(|level| {
                        Level::new(
                            (u64::from(level.width), u64::from(level.height)),
                            f64::from(base_width) / f64::from(level.width),
                            TileLayout::Regular {
                                tile_width: level.tile_width,
                                tile_height: level.tile_height,
                                tiles_across: u64::from(level.tiles_across),
                                tiles_down: u64::from(level.tiles_down),
                            },
                        )
                    })
                    .collect(),
                SampleType::Uint8,
                Vec::new(),
            )],
        )],
    )
}

pub(super) fn reader_for_levels(levels: Vec<DicomLevel>) -> DicomReader {
    DicomReader {
        slide: Arc::new(DicomSlide {
            encoded_unit_bytes: SlideLimits::default().encoded_unit_bytes(),
            dataset: dataset_for_levels(&levels),
            levels,
            associated: HashMap::new(),
        }),
    }
}

/// Counts reads, and can cancel a token once data at an offset has been read.
pub(super) struct ObservedCursor {
    inner: std::io::Cursor<Vec<u8>>,
    pub(super) read_calls: usize,
    pub(super) bytes_read: usize,
    cancel: Option<(u64, crate::ReadCancellationToken)>,
}

impl ObservedCursor {
    pub(super) fn new(bytes: Vec<u8>) -> Self {
        Self {
            inner: std::io::Cursor::new(bytes),
            read_calls: 0,
            bytes_read: 0,
            cancel: None,
        }
    }

    /// Cancels `token` after a nonempty read that starts at or past `offset`.
    pub(super) fn cancelling_from(
        bytes: Vec<u8>,
        offset: u64,
        token: crate::ReadCancellationToken,
    ) -> Self {
        Self {
            cancel: Some((offset, token)),
            ..Self::new(bytes)
        }
    }
}

impl Read for ObservedCursor {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.read_calls += 1;
        let start = self.inner.position();
        let read = self.inner.read(buffer)?;
        self.bytes_read += read;
        match &self.cancel {
            Some((offset, token)) if read > 0 && start >= *offset => token.cancel(),
            _ => {}
        }
        Ok(read)
    }
}

impl Seek for ObservedCursor {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(position)
    }
}

pub(super) fn tile_request(col: i64, row: i64) -> TileRequest {
    TileRequest {
        scene: 0usize.into(),
        series: 0usize.into(),
        level: 0u32.into(),
        plane: PlaneSelection::default().into(),
        col,
        row,
    }
}

pub(super) fn reader_and_first_image(path: &Path) -> (DicomReader, Arc<DicomImage>) {
    reader_and_first_image_with_cache_config(path, CacheConfig::deterministic())
}

pub(super) fn reader_and_first_image_with_cache_config(
    path: &Path,
    cache_config: CacheConfig,
) -> (DicomReader, Arc<DicomImage>) {
    let slide = Arc::new(
        DicomSlide::parse_with_cache_config(path, cache_config)
            .expect("parse generated DICOM slide"),
    );
    let image = slide.levels[0].parts[0].clone();
    (DicomReader { slide }, image)
}
