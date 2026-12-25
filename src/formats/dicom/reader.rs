use std::sync::Arc;

use crate::core::registry::SlideReader;
use crate::core::types::{
    CpuTile, Dataset, LevelIdx, RawCompressedTile, SceneId, Series, SeriesId, SourceEncoding,
    TileCodecKind, TileLocation, TileRequest,
};
use crate::error::WsiError;

use super::manifest::{DicomLevel, DicomSlide};

mod batch_plan;
mod cpu;
#[cfg(any(feature = "metal", feature = "cuda"))]
mod device;
mod managed;

pub(super) struct DicomReader {
    pub(super) slide: Arc<DicomSlide>,
}

pub(super) fn dicom_level_for_request<'a>(
    slide: &'a DicomSlide,
    req: &TileRequest,
) -> Result<&'a DicomLevel, WsiError> {
    let (series, level) = dicom_level_at(slide, req.scene, req.series, req.level)?;
    series.axes.validate_plane(req.plane.get())?;
    Ok(level)
}

fn dicom_level_at(
    slide: &DicomSlide,
    scene: SceneId,
    series: SeriesId,
    level: LevelIdx,
) -> Result<(&Series, &DicomLevel), WsiError> {
    let (_, series_ref, _) = slide.dataset.level(scene, series, level)?;
    let dicom_level = slide
        .levels
        .get(level.get() as usize)
        .ok_or(WsiError::LevelOutOfRange {
            level: level.get(),
            count: series_ref.levels.len() as u32,
        })?;
    Ok((series_ref, dicom_level))
}

impl SlideReader for DicomReader {
    fn dataset(&self) -> &Dataset {
        &self.slide.dataset
    }

    fn source_dependencies(&self) -> Vec<std::path::PathBuf> {
        let mut paths = self
            .slide
            .levels
            .iter()
            .flat_map(|level| level.parts.iter())
            .map(|image| image.frame_store.path.to_path_buf())
            .chain(
                self.slide
                    .associated
                    .values()
                    .map(|image| image.frame_store.path.to_path_buf()),
            )
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    }

    fn tile_codec_kind(&self, req: &TileRequest) -> TileCodecKind {
        dicom_level_for_request(&self.slide, req)
            .map_or(TileCodecKind::Other, |level| level.tile_codec_kind(req))
    }

    fn prepare_level_controlled(
        &self,
        scene: SceneId,
        series: SeriesId,
        level: LevelIdx,
        control: &crate::ReadControl,
    ) -> Result<(), WsiError> {
        control.check_cancelled()?;
        let (_, dicom_level) = dicom_level_at(&self.slide, scene, series, level)?;
        for image in &dicom_level.parts {
            control.check_cancelled()?;
            if image.transfer_syntax.is_encapsulated() {
                image.ensure_encapsulated_frames_controlled(Some(control))?;
            }
        }
        control.check_cancelled()
    }

    fn read_tiles_cpu(&self, reqs: &[TileRequest]) -> Result<Vec<CpuTile>, WsiError> {
        self.read_tile_batch(reqs, None)
    }

    fn read_tiles_cpu_controlled(
        &self,
        reqs: &[TileRequest],
        control: &crate::ReadControl,
    ) -> Result<Vec<CpuTile>, WsiError> {
        let result = self.read_tile_batch(reqs, Some(control));
        control.check_cancelled()?;
        result
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        dicom_level_for_request(&self.slide, req)?.read_tile(req)
    }

    #[cfg(feature = "metal")]
    fn read_tiles_metal(
        &self,
        reqs: &[TileRequest],
        sessions: &crate::output::metal::MetalBackendSessions,
    ) -> Result<Vec<crate::output::metal::MetalDeviceTile>, WsiError> {
        self.read_tiles_jp2k_metal(reqs, sessions)
    }

    #[cfg(feature = "cuda")]
    fn read_tiles_cuda(
        &self,
        reqs: &[TileRequest],
        sessions: &crate::output::cuda::CudaBackendSessions,
    ) -> Result<Vec<crate::output::cuda::CudaDeviceTile>, WsiError> {
        self.read_tiles_jp2k_cuda(reqs, sessions)
    }

    fn read_raw_compressed_tile(&self, req: &TileRequest) -> Result<RawCompressedTile, WsiError> {
        dicom_level_for_request(&self.slide, req)?.read_raw_compressed_tile(req)
    }

    fn tile_location(&self, req: &TileRequest) -> Result<TileLocation, WsiError> {
        dicom_level_for_request(&self.slide, req)?.tile_location(req)
    }

    fn read_associated(&self, name: &str) -> Result<CpuTile, WsiError> {
        let image = self
            .slide
            .associated
            .get(name)
            .ok_or_else(|| WsiError::AssociatedImageNotFound(name.into()))?;
        image.read_associated(name)
    }

    fn tile_is_present(&self, req: &TileRequest) -> Result<Option<bool>, WsiError> {
        let level = dicom_level_for_request(&self.slide, req)?;
        Ok(Some(level.tile_is_present(req)))
    }

    fn associated_encoding(&self, name: &str) -> Result<Option<SourceEncoding>, WsiError> {
        match self.slide.associated.get(name) {
            Some(image) => image.source_encoding().map(Some),
            None => Ok(None),
        }
    }

    /// `None` when parts differ in codec or lossiness. Sizes sum over parts.
    fn level_encoding(
        &self,
        scene: SceneId,
        series: SeriesId,
        level: LevelIdx,
    ) -> Result<Option<SourceEncoding>, WsiError> {
        let Ok((_, level)) = dicom_level_at(&self.slide, scene, series, level) else {
            return Ok(None);
        };
        let mut total: Option<SourceEncoding> = None;
        for part in &level.parts {
            let encoding = part.source_encoding()?;
            total = match total {
                None => Some(encoding),
                Some(total)
                    if (total.compression, total.lossy)
                        == (encoding.compression, encoding.lossy) =>
                {
                    let (Some(decoded), Some(encoded)) = (
                        add_sizes(total.decoded_bytes, encoding.decoded_bytes),
                        add_sizes(total.encoded_bytes, encoding.encoded_bytes),
                    ) else {
                        return Ok(None);
                    };
                    Some(total.with_sizes(decoded, encoded))
                }
                Some(_) => return Ok(None),
            };
        }
        Ok(total)
    }
}

fn add_sizes(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a?.checked_add(b?)
}
