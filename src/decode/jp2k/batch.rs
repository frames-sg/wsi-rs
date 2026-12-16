use std::num::NonZeroUsize;

use j2k::{
    decode_tiles_into as j2k_decode_jp2k_tiles_into, CpuDecodeParallelism,
    TileBatchOptions as J2kTileBatchOptions, TileDecodeJob as J2kJp2kTileDecodeJob,
};
use j2k_core::PixelFormat as J2kPixelFormat;

use super::cpu::{decode_one_jp2k_job_with_parallelism, decode_prepared_jp2k_job, is_cpu_backend};
use super::prepare::{prepare_jp2k_job, PreparedJp2kJob};
use super::Jp2kDecodeJob;
use crate::core::types::CpuTile;
use crate::error::WsiError;

/// A tile's CPU decode failure as batch callers receive it.
fn tile_error(error: WsiError) -> WsiError {
    WsiError::Codec {
        codec: "j2k",
        source: Box::new(error),
    }
}

pub(crate) fn decode_batch_jp2k(jobs: &[Jp2kDecodeJob<'_>]) -> Vec<Result<CpuTile, WsiError>> {
    if jobs.is_empty() {
        return Vec::new();
    }
    use crate::core::execution_telemetry::{record, Event};
    record(Event::CpuJp2kBatches, 1);
    record(Event::CpuJp2kTiles, jobs.len());
    if jobs.len() == 2 {
        // Two independent native decoders stay below j2k 0.10.0's four
        // worst-case generic claims. Reuse the invoking Rayon pool instead of
        // creating scoped codec threads, and consume each validated view once.
        // Larger batches retain the codec's aggregate admission and scheduler.
        // Singleton batches retain the established fallback: this specialization
        // regressed constrained-cache concurrent singleton reads by 5–6%.
        return crate::core::batch::install_codec_cpu(|| {
            use rayon::prelude::*;
            jobs.par_iter()
                .map(|job| {
                    decode_one_jp2k_job_with_parallelism(job, CpuDecodeParallelism::Serial)
                        .map_err(tile_error)
                })
                .collect()
        });
    }
    decode_prepared_jobs(jobs.iter().map(prepare_jp2k_job).collect())
}

fn decode_prepared_jobs(
    prepared: Vec<Result<PreparedJp2kJob<'_>, WsiError>>,
) -> Vec<Result<CpuTile, WsiError>> {
    if prepared.len() > 2 {
        let all_prepared = prepared
            .iter()
            .map(|job| job.as_ref().ok().copied())
            .collect::<Option<Vec<_>>>();
        if let Some(decoded) =
            all_prepared.and_then(|jobs| try_decode_prepared_batch_jp2k_with_j2k(&jobs))
        {
            return decoded.into_iter().map(Ok).collect();
        }
    }

    use rayon::prelude::*;
    prepared
        .into_par_iter()
        .map(|prepared| {
            prepared
                .and_then(|prepared| {
                    decode_prepared_jp2k_job(&prepared, CpuDecodeParallelism::Serial)
                })
                .map_err(tile_error)
        })
        .collect()
}

pub(super) fn try_decode_prepared_batch_jp2k_with_j2k(
    prepared: &[PreparedJp2kJob<'_>],
) -> Option<Vec<CpuTile>> {
    if prepared.len() <= 1 || !prepared.iter().all(|job| is_cpu_backend(job.backend)) {
        return None;
    }

    let mut outputs = prepared
        .iter()
        .map(|job| vec![0u8; job.output_len])
        .collect::<Vec<_>>();
    let mut batch_jobs = prepared
        .iter()
        .zip(outputs.iter_mut())
        .map(|(prepared, output)| J2kJp2kTileDecodeJob {
            input: prepared.input,
            out: output.as_mut_slice(),
            stride: prepared.row_bytes,
        })
        .collect::<Vec<_>>();

    j2k_decode_jp2k_tiles_into(
        &mut batch_jobs,
        J2kPixelFormat::Rgb8,
        J2kTileBatchOptions {
            workers: NonZeroUsize::new(rayon::current_num_threads()),
        },
    )
    .ok()?;
    drop(batch_jobs);

    materialize_jp2k_batch_outputs(prepared, outputs).ok()
}

/// Each job's CPU tile from its decoded output, in job order.
pub(super) fn materialize_jp2k_batch_outputs(
    prepared: &[PreparedJp2kJob<'_>],
    outputs: Vec<Vec<u8>>,
) -> Result<Vec<CpuTile>, WsiError> {
    use rayon::prelude::*;

    prepared
        .par_iter()
        .zip(outputs)
        .map(|(job, pixels)| job.cpu_tile(pixels))
        .collect()
}
