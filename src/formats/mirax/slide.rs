use super::helpers::*;
use super::*;
use crate::core::execution_telemetry::{self, Event};
use crate::core::file_identity::FileIdentity;
use std::sync::Weak;

mod parse;

/// Indexes held by open MIRAX handles. Entries are few and `SlideLimits` is
/// not `Hash`, so lookup is linear.
static SHARED_INDEXES: Mutex<Vec<(MiraxShareKey, Weak<MiraxShared>)>> = Mutex::new(Vec::new());

/// The files a MIRAX index was parsed from and the limits it was validated
/// under. Keying on the complete limits means an index parsed under looser
/// limits never serves a stricter open.
#[derive(PartialEq, Eq)]
struct MiraxShareKey {
    limits: crate::SlideLimits,
    /// Data file paths as Slidedat.ini resolved them, which records retain.
    datafile_paths: Vec<PathBuf>,
    /// Slidedat.ini, the index and every data file.
    identities: Vec<FileIdentity>,
}

impl MiraxShareKey {
    /// `None` when Slidedat.ini or the index cannot be identified. That open
    /// parses without sharing and reports any error the parse itself meets.
    fn new(
        slidedat: &Path,
        index: &Path,
        datafiles: &[PathBuf],
        datafile_identities: &HashMap<PathBuf, FileIdentity>,
        limits: crate::SlideLimits,
    ) -> Option<Self> {
        let identities = [slidedat, index]
            .into_iter()
            .map(|path| FileIdentity::from_path(path).ok())
            .chain(
                datafiles
                    .iter()
                    .map(|path| datafile_identities.get(path).cloned()),
            )
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            limits,
            datafile_paths: datafiles.to_vec(),
            identities,
        })
    }
}

fn shared_index(key: &MiraxShareKey) -> Option<Arc<MiraxShared>> {
    SHARED_INDEXES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .find(|(entry, _)| entry == key)
        .and_then(|(_, shared)| shared.upgrade())
}

/// Registers a freshly parsed index. When a concurrent open registered the
/// same key first, returns that one so only one copy stays alive.
fn register_shared_index(key: MiraxShareKey, shared: MiraxShared) -> Arc<MiraxShared> {
    let mut registry = SHARED_INDEXES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    registry.retain(|(_, shared)| shared.strong_count() > 0);
    if let Some(existing) = registry
        .iter()
        .find(|(entry, _)| *entry == key)
        .and_then(|(_, shared)| shared.upgrade())
    {
        return existing;
    }
    let shared = Arc::new(shared);
    registry.push((key, Arc::downgrade(&shared)));
    shared
}

impl MiraxSlide {
    pub(super) fn decode_image(&self, image: &Arc<MiraxImage>) -> Result<Arc<CpuTile>, WsiError> {
        self.resolve_image_claim(image, self.claim_image(image))
    }

    pub(super) fn claim_image(&self, image: &MiraxImage) -> crate::core::cache::TileClaim<'_, u32> {
        self.decoded_images.claim(&image.id, &self.probe)
    }

    pub(super) fn resolve_image_claim(
        &self,
        image: &MiraxImage,
        claim: crate::core::cache::TileClaim<'_, u32>,
    ) -> Result<Arc<CpuTile>, WsiError> {
        let claim = match claim.settle() {
            Ok(decoded) => return Ok(decoded),
            Err(claim) => claim,
        };
        self.probe.record_decode();
        let decoded = self.decode_record_to_sample_buffer(
            &image.record,
            image.format,
            Some((image.expected_width, image.expected_height)),
        )?;
        Ok(self.decoded_images.publish(image.id, decoded, claim))
    }

    pub(super) fn read_associated(&self, name: &str) -> Result<CpuTile, WsiError> {
        let record = self
            .shared
            .associated
            .get(name)
            .ok_or_else(|| WsiError::AssociatedImageNotFound(name.into()))?;
        if let Some(image) = self.associated_cache.get(name) {
            execution_telemetry::record(Event::MiraxAssociatedCacheHits, 1);
            return Ok(image);
        }
        let decoded = self.decode_record_to_sample_buffer(record, MiraxImageFormat::Jpeg, None)?;
        Ok(self.associated_cache.insert(name, decoded))
    }

    fn decode_record_to_sample_buffer(
        &self,
        record: &MiraxRecord,
        format: MiraxImageFormat,
        expected_dimensions: Option<(u32, u32)>,
    ) -> Result<CpuTile, WsiError> {
        let bytes = self.read_record_bytes(record)?;
        match format {
            MiraxImageFormat::Jpeg => {
                let (expected_width, expected_height) = expected_dimensions.unwrap_or((0, 0));
                crate::core::batch::exactly_one(
                    decode_batch_jpeg(&[JpegDecodeJob::with_expected(
                        &bytes,
                        expected_width,
                        expected_height,
                    )]),
                    "MIRAX JPEG decode",
                )?
            }
            MiraxImageFormat::Png | MiraxImageFormat::Bmp24 => {
                let image_format = match format {
                    MiraxImageFormat::Png => image::ImageFormat::Png,
                    MiraxImageFormat::Bmp24 => image::ImageFormat::Bmp,
                    MiraxImageFormat::Jpeg => unreachable!("JPEG uses the first-party codec"),
                };
                let image = image::load_from_memory_with_format(&bytes, image_format)
                    .map_err(|err| {
                        WsiError::DisplayConversion(format!("failed to decode MIRAX image: {err}"))
                    })?
                    .to_rgb8();
                if let Some((expected_width, expected_height)) = expected_dimensions {
                    if image.width() != expected_width || image.height() != expected_height {
                        return Err(WsiError::DisplayConversion(format!(
                            "MIRAX image dimensions mismatch: expected {}x{}, got {}x{}",
                            expected_width,
                            expected_height,
                            image.width(),
                            image.height()
                        )));
                    }
                }
                Ok(rgb_image_to_sample_buffer(image))
            }
        }
    }

    pub(super) fn read_record_bytes(&self, record: &MiraxRecord) -> Result<Vec<u8>, WsiError> {
        let file = self.open_file_handle(&record.path)?;
        let len = crate::core::limits::checked_product_to_usize(
            &[record.len],
            self.encoded_unit_bytes,
            "MIRAX record",
        )
        .map_err(|message| WsiError::invalid_slide(&record.path, message))?;
        let mut bytes = vec![0; len];
        file.read_exact_at(&mut bytes, record.offset)
            .map_err(|source| WsiError::io_with_path(&record.path, source))?;
        Ok(bytes)
    }

    fn open_file_handle(
        &self,
        path: &Path,
    ) -> Result<Arc<crate::core::positioned_file::PositionedFile>, WsiError> {
        if let Some(file) = self
            .open_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
        {
            return Ok(Arc::clone(file));
        }

        let identity = self.shared.datafile_identities.get(path).ok_or_else(|| {
            WsiError::invalid_slide(path, "MIRAX record names an unlisted data file")
        })?;
        let file = FileIdentity::open_verified(
            path,
            identity,
            "MIRAX data file changed after the slide was opened",
        )?;
        let file = Arc::new(crate::core::positioned_file::PositionedFile::new(file));
        Ok(Arc::clone(
            self.open_files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(path.to_path_buf())
                .or_insert(file),
        ))
    }
}
