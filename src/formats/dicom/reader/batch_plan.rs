use std::hash::Hash;
use std::sync::Arc;

use crate::core::read_control::check_cancelled_opt;
use crate::core::types::{CpuTile, TileRequest};
use crate::error::WsiError;

use crate::formats::dicom::decode::{black_sample_buffer, crop_sample_buffer_rgb};
use crate::formats::dicom::image::DicomImage;
use crate::formats::dicom::manifest::DicomSlide;
use crate::formats::dicom::reader::dicom_level_for_request;

#[derive(Clone)]
pub(super) struct DicomResolvedBatchFrame {
    pub(super) slot: usize,
    pub(super) req: TileRequest,
    pub(super) image: Arc<DicomImage>,
    pub(super) frame_index: u32,
    pub(super) actual_width: u32,
    pub(super) actual_height: u32,
}

pub(super) enum DicomResolvedBatchPlanEntry {
    Black(usize, CpuTile),
    CachedFrame(usize, CpuTile),
    Frame(DicomResolvedBatchFrame),
    #[cfg(any(feature = "metal", feature = "cuda"))]
    Skipped,
}

#[derive(Clone, Copy)]
pub(super) enum DicomBatchPlanMode {
    Cpu,
    #[cfg(any(feature = "metal", feature = "cuda"))]
    Device,
}

pub(super) struct DicomFrameBytes {
    pub(super) meta: DicomResolvedBatchFrame,
    pub(super) bytes: Arc<Vec<u8>>,
    /// Based on the estimated decoded size of this image's batch.
    pub(super) cache_decoded_frame: bool,
}

pub(super) struct DicomBatchPlanner<'a> {
    slide: &'a DicomSlide,
    control: Option<&'a crate::ReadControl>,
    mode: DicomBatchPlanMode,
}

impl<'a> DicomBatchPlanner<'a> {
    pub(super) fn new(
        slide: &'a DicomSlide,
        control: Option<&'a crate::ReadControl>,
        mode: DicomBatchPlanMode,
    ) -> Self {
        Self {
            slide,
            control,
            mode,
        }
    }

    pub(super) fn resolve(
        &self,
        slot: usize,
        req: &TileRequest,
        _is_device_decodable: impl FnOnce(&DicomImage) -> bool,
    ) -> Result<DicomResolvedBatchPlanEntry, WsiError> {
        check_cancelled_opt(self.control)?;
        let level = dicom_level_for_request(self.slide, req)?;
        let (col, row) = level
            .tile_coordinates(req)
            .map_err(|error| match self.mode {
                DicomBatchPlanMode::Cpu => error,
                #[cfg(any(feature = "metal", feature = "cuda"))]
                DicomBatchPlanMode::Device => WsiError::Unsupported {
                    reason: format!(
                        "tile ({},{}) out of range for DICOM device decode",
                        req.col, req.row
                    ),
                },
            })?;
        let (actual_width, actual_height) = level.actual_tile_dimensions(col, row);
        let Some((image, frame_index)) = level.frame_for_tile(col, row) else {
            #[cfg(any(feature = "metal", feature = "cuda"))]
            if matches!(self.mode, DicomBatchPlanMode::Device) {
                return Err(WsiError::Unsupported {
                    reason:
                        "DICOM device batch cannot return CPU black tile for sparse missing tile"
                            .into(),
                });
            }
            return Ok(DicomResolvedBatchPlanEntry::Black(
                slot,
                black_sample_buffer(actual_width, actual_height, level.bit_depth())?,
            ));
        };

        #[cfg(any(feature = "metal", feature = "cuda"))]
        if matches!(self.mode, DicomBatchPlanMode::Device) && !_is_device_decodable(image.as_ref())
        {
            return Ok(DicomResolvedBatchPlanEntry::Skipped);
        }

        match self.mode {
            DicomBatchPlanMode::Cpu => {
                if image.transfer_syntax.is_encapsulated() {
                    if let Some(cached) = image.cached_decoded_frame(frame_index) {
                        return Ok(DicomResolvedBatchPlanEntry::CachedFrame(
                            slot,
                            crop_sample_buffer_rgb(cached.as_ref(), actual_width, actual_height)?,
                        ));
                    }
                }
            }
            #[cfg(any(feature = "metal", feature = "cuda"))]
            DicomBatchPlanMode::Device => {
                if image.samples_per_pixel != 3 {
                    return Ok(DicomResolvedBatchPlanEntry::Skipped);
                }
            }
        }

        Ok(DicomResolvedBatchPlanEntry::Frame(
            DicomResolvedBatchFrame {
                slot,
                req: req.clone(),
                image: image.clone(),
                frame_index,
                actual_width,
                actual_height,
            },
        ))
    }
}

/// Equal for repeated requests. Batch reads and admission must drop the same
/// duplicates.
pub(super) fn request_key(req: &TileRequest) -> impl Eq + Hash {
    (
        req.scene, req.series, req.level, req.plane, req.col, req.row,
    )
}

/// Groups in first-seen image order. Batch reads and admission must group
/// frames the same way.
pub(super) fn group_by_image<T>(
    items: impl IntoIterator<Item = (Arc<DicomImage>, T)>,
) -> Vec<(Arc<DicomImage>, Vec<T>)> {
    let mut groups: Vec<(Arc<DicomImage>, Vec<T>)> = Vec::new();
    for (image, item) in items {
        match groups
            .iter_mut()
            .find(|(known, _)| Arc::ptr_eq(known, &image))
        {
            Some((_, group)) => group.push(item),
            None => groups.push((image, vec![item])),
        }
    }
    groups
}

pub(super) fn attach_encapsulated_frame_bytes(
    metas: Vec<DicomResolvedBatchFrame>,
    control: Option<&crate::ReadControl>,
    mode: DicomBatchPlanMode,
) -> Result<Vec<DicomFrameBytes>, WsiError> {
    check_cancelled_opt(control)?;
    let cache_result = match mode {
        DicomBatchPlanMode::Cpu => false,
        #[cfg(any(feature = "metal", feature = "cuda"))]
        DicomBatchPlanMode::Device => true,
    };
    let groups = group_by_image(metas.into_iter().map(|meta| (meta.image.clone(), meta)));

    let mut jobs = Vec::new();
    for (image, metas) in groups {
        check_cancelled_opt(control)?;
        let cache_decoded_frame = image.should_cache_decoded_frames_for_batch(metas.len());
        let frame_indices = metas
            .iter()
            .map(|meta| meta.frame_index)
            .collect::<Vec<_>>();
        let first = &metas[0].req;
        let frames = image.extract_encapsulated_frames_controlled(
            &frame_indices,
            first.level.get(),
            first.col,
            first.row,
            cache_result,
            control,
        )?;
        for meta in metas {
            let frame_index = meta.frame_index;
            let bytes = frames.get(&frame_index).cloned().ok_or_else(|| {
                let req = &meta.req;
                WsiError::tile_read(
                    req,
                    match mode {
                        DicomBatchPlanMode::Cpu => {
                            format!("DICOM batch frame {frame_index} was not extracted")
                        }
                        #[cfg(any(feature = "metal", feature = "cuda"))]
                        DicomBatchPlanMode::Device => {
                            format!("DICOM device batch frame {frame_index} was not extracted")
                        }
                    },
                )
            })?;
            jobs.push(DicomFrameBytes {
                meta,
                bytes,
                cache_decoded_frame,
            });
        }
    }
    jobs.sort_by_key(|job| job.meta.slot);
    check_cancelled_opt(control)?;
    Ok(jobs)
}
