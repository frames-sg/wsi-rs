use std::collections::HashMap;
use std::sync::Arc;

use crate::core::read_control::check_cancelled_opt;
use crate::core::types::{CpuTile, TileRequest};
use crate::decode::jp2k::decode_batch_jp2k;
use crate::error::WsiError;

use super::batch_plan::{
    attach_encapsulated_frame_bytes, request_key, DicomBatchPlanMode, DicomBatchPlanner,
    DicomFrameBytes, DicomResolvedBatchPlanEntry,
};
use super::DicomReader;
use crate::formats::dicom::decode::{crop_or_keep_sample_buffer_rgb, decode_dicom_jpeg_batch};
use crate::formats::dicom::metadata::DicomBitDepth;
use crate::formats::dicom::transfer_syntax::DicomTransferSyntax;

impl DicomReader {
    pub(super) fn read_tile_batch(
        &self,
        reqs: &[TileRequest],
        control: Option<&crate::ReadControl>,
    ) -> Result<Vec<CpuTile>, WsiError> {
        check_cancelled_opt(control)?;
        if reqs.is_empty() {
            return Ok(Vec::new());
        }

        let mut results = vec![None; reqs.len()];
        let mut jpeg_metas = Vec::new();
        let mut jp2k_metas = Vec::new();
        let mut rle_metas = Vec::new();
        let mut jpegls_metas = Vec::new();
        let mut first_frame_slots = HashMap::new();
        let mut duplicate_frame_slots = Vec::new();
        let deduplicate_frames = reqs.len() > 1;
        let planner = DicomBatchPlanner::new(&self.slide, control, DicomBatchPlanMode::Cpu);

        for (slot, req) in reqs.iter().enumerate() {
            match planner.resolve(slot, req, |_| true)? {
                DicomResolvedBatchPlanEntry::Black(slot, tile)
                | DicomResolvedBatchPlanEntry::CachedFrame(slot, tile) => {
                    results[slot] = Some(tile);
                }
                DicomResolvedBatchPlanEntry::Frame(meta) => {
                    if deduplicate_frames {
                        let key = request_key(req);
                        if let Some(&first_slot) = first_frame_slots.get(&key) {
                            duplicate_frame_slots.push((slot, first_slot));
                            continue;
                        }
                        first_frame_slots.insert(key, slot);
                    }
                    match meta.image.transfer_syntax {
                        DicomTransferSyntax::Jpeg(_) => jpeg_metas.push(meta),
                        DicomTransferSyntax::Jp2k { .. } => jp2k_metas.push(meta),
                        DicomTransferSyntax::Rle => rle_metas.push(meta),
                        DicomTransferSyntax::JpegLs { .. } => jpegls_metas.push(meta),
                        DicomTransferSyntax::Native { .. } => {
                            results[slot] = Some(meta.image.read_tile(
                                req,
                                meta.frame_index,
                                (meta.actual_width, meta.actual_height),
                            )?);
                        }
                    }
                }
                #[cfg(any(feature = "metal", feature = "cuda"))]
                DicomResolvedBatchPlanEntry::Skipped => {
                    unreachable!("CPU DICOM batch planning does not skip resolved requests")
                }
            }
        }

        let jpeg_jobs =
            attach_encapsulated_frame_bytes(jpeg_metas, control, DicomBatchPlanMode::Cpu)?;
        // Pyramid levels share one precision, so the whole batch has one output type.
        if let Some(bit_depth) = jpeg_jobs.first().map(|job| job.meta.image.bit_depth) {
            decode_jpeg_frames_into(bit_depth, jpeg_jobs, control, &mut results)?;
        }

        let jp2k_jobs =
            attach_encapsulated_frame_bytes(jp2k_metas, control, DicomBatchPlanMode::Cpu)?;
        check_cancelled_opt(control)?;
        let jp2k_decoded = if jp2k_jobs
            .first()
            .is_some_and(|job| matches!(job.meta.image.bit_depth, DicomBitDepth::Uint16 { .. }))
        {
            crate::core::batch::install_codec_cpu(|| {
                use rayon::prelude::*;
                jp2k_jobs
                    .par_iter()
                    .map(|DicomFrameBytes { meta, bytes, .. }| {
                        meta.image.decode_jp2k_u16_frame(
                            bytes.as_slice(),
                            j2k::CpuDecodeParallelism::Serial,
                        )
                    })
                    .collect::<Vec<_>>()
            })
        } else {
            let jp2k_decode_jobs = jp2k_jobs
                .iter()
                .map(|job| job.meta.image.jp2k_job(job.bytes.as_slice()))
                .collect::<Vec<_>>();
            decode_batch_jp2k(&jp2k_decode_jobs)
        };
        let jp2k_decoded = crate::core::batch::expect_exact_count(
            jp2k_decoded,
            jp2k_jobs.len(),
            "DICOM JP2K batch decode",
        )?;
        check_cancelled_opt(control)?;
        for (job, decoded) in jp2k_jobs.into_iter().zip(jp2k_decoded) {
            store_decoded(job, decoded, &mut results)?;
        }

        let rle_jobs =
            attach_encapsulated_frame_bytes(rle_metas, control, DicomBatchPlanMode::Cpu)?;
        for job in rle_jobs {
            check_cancelled_opt(control)?;
            let decoded = job.meta.image.decode_rle(job.bytes.as_slice());
            store_decoded(job, decoded, &mut results)?;
        }

        let jpegls_jobs =
            attach_encapsulated_frame_bytes(jpegls_metas, control, DicomBatchPlanMode::Cpu)?;
        check_cancelled_opt(control)?;
        // Skip the codec pool dispatch when no frame is JPEG-LS.
        let jpegls_decoded = if jpegls_jobs.is_empty() {
            Vec::new()
        } else {
            crate::core::batch::install_codec_cpu(|| {
                use rayon::prelude::*;
                jpegls_jobs
                    .par_iter()
                    .map(|job| job.meta.image.decode_jpegls(job.bytes.as_slice()))
                    .collect::<Vec<_>>()
            })
        };
        check_cancelled_opt(control)?;
        for (job, decoded) in jpegls_jobs.into_iter().zip(jpegls_decoded) {
            store_decoded(job, decoded, &mut results)?;
        }

        for (slot, first_slot) in duplicate_frame_slots {
            results[slot] = results[first_slot].clone();
        }

        check_cancelled_opt(control)?;
        results
            .into_iter()
            .zip(reqs.iter())
            .map(|(tile, req)| {
                tile.ok_or_else(|| {
                    WsiError::tile_read(req, "DICOM CPU batch result was not populated")
                })
            })
            .collect()
    }
}

/// All jobs must have precision `bit_depth`.
fn decode_jpeg_frames_into(
    bit_depth: DicomBitDepth,
    jpeg_jobs: Vec<DicomFrameBytes>,
    control: Option<&crate::ReadControl>,
    results: &mut [Option<CpuTile>],
) -> Result<(), WsiError> {
    let jpeg_decode_jobs = jpeg_jobs
        .iter()
        .map(|DicomFrameBytes { meta, bytes, .. }| {
            meta.image
                .jpeg_job(bytes.as_slice())
                .map_err(|err| WsiError::tile_read(&meta.req, err.to_string()))
        })
        .collect::<Result<Vec<_>, WsiError>>()?;
    check_cancelled_opt(control)?;
    let jpeg_decoded = crate::core::batch::expect_exact_count(
        decode_dicom_jpeg_batch(bit_depth, &jpeg_decode_jobs),
        jpeg_decode_jobs.len(),
        "DICOM JPEG batch decode",
    )?;
    check_cancelled_opt(control)?;
    for (job, decoded) in jpeg_jobs.into_iter().zip(jpeg_decoded) {
        store_decoded(job, decoded, results)?;
    }
    Ok(())
}

fn store_decoded(
    job: DicomFrameBytes,
    decoded: Result<CpuTile, WsiError>,
    results: &mut [Option<CpuTile>],
) -> Result<(), WsiError> {
    let meta = job.meta;
    let tile = decoded.map_err(|err| WsiError::tile_read(&meta.req, err.to_string()))?;
    if job.cache_decoded_frame {
        meta.image
            .cache_decoded_frame(meta.frame_index, Arc::new(tile.clone()));
    }
    results[meta.slot] = Some(crop_or_keep_sample_buffer_rgb(
        tile,
        meta.actual_width,
        meta.actual_height,
    )?);
    Ok(())
}
