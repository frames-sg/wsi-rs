use j2k_core::PixelFormat as J2kPixelFormat;

use super::device::{DeviceWindow, DEVICE_WINDOW_TARGET_BYTES};
use super::prepare::PreparedJp2kJob;
use super::{codec_error, Jp2kColorSpace};
use crate::error::WsiError;

type TileResult = Result<crate::output::cuda::CudaDeviceTile, WsiError>;

pub(super) fn decode_prepared_jobs(
    jobs: Vec<Result<PreparedJp2kJob<'_>, WsiError>>,
    sessions: &crate::output::cuda::CudaBackendSessions,
) -> Vec<TileResult> {
    crate::core::execution_telemetry::record(
        crate::core::execution_telemetry::Event::CudaDecodeJobs,
        jobs.iter()
            .flatten()
            .filter(|job| job.output_colorspace == Jp2kColorSpace::Rgb)
            .count(),
    );
    let mut output = Vec::with_capacity(jobs.len());
    let mut jobs = jobs.into_iter().peekable();
    while let Some(job) = jobs.next() {
        let first = match job {
            Ok(job) => job,
            Err(error) => {
                output.push(Err(error));
                continue;
            }
        };
        if first.output_colorspace == Jp2kColorSpace::YCbCr {
            output.push(decode_prepared_jp2k_cuda(&first, sessions));
            continue;
        }
        // Use the same window as Metal. The codec plans encoded inputs in parallel and
        // reuses pinned uploads and output pools.
        let mut window = DeviceWindow::new(DEVICE_WINDOW_TARGET_BYTES);
        window.admit(first.decoded_width, first.decoded_height);
        let mut group = vec![first];
        while let Some(Ok(next)) = jobs.peek() {
            if next.output_colorspace != Jp2kColorSpace::Rgb
                || !window.admit(next.decoded_width, next.decoded_height)
            {
                break;
            }
            group.push(*next);
            jobs.next();
        }
        output.extend(decode_group(&group, sessions));
    }
    output
}

fn decode_group(
    jobs: &[PreparedJp2kJob<'_>],
    sessions: &crate::output::cuda::CudaBackendSessions,
) -> Vec<TileResult> {
    if jobs.len() == 1 {
        return vec![decode_prepared_jp2k_cuda(&jobs[0], sessions)];
    }
    let inputs = jobs.iter().map(|job| job.input).collect::<Vec<_>>();
    let result = sessions.with_j2k(|session| {
        Ok(j2k_cuda::J2kDecoder::decode_batch_to_device_with_session(
            &inputs,
            J2kPixelFormat::Rgb8,
            session,
        ))
    });
    let error = match result {
        Ok(Ok(surfaces)) if surfaces.len() == jobs.len() => {
            return surfaces
                .into_iter()
                .zip(jobs)
                .map(|(surface, job)| {
                    crate::output::cuda::CudaDeviceTile::from_j2k(
                        surface,
                        job.expected_width,
                        job.expected_height,
                    )
                })
                .collect();
        }
        Ok(Ok(_)) => "CUDA batch did not return every requested image".to_owned(),
        Ok(Err(error)) if !error.session_is_unusable() => {
            // Retry tiles individually so one bad tile does not suppress its neighbors.
            return jobs
                .iter()
                .map(|job| decode_prepared_jp2k_cuda(job, sessions))
                .collect();
        }
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    jobs.iter()
        .map(|_| {
            Err(WsiError::Unsupported {
                reason: format!("strict JP2K CUDA batch decode failed: {error}"),
            })
        })
        .collect()
}

pub(super) fn decode_prepared_jp2k_cuda(
    job: &PreparedJp2kJob<'_>,
    sessions: &crate::output::cuda::CudaBackendSessions,
) -> Result<crate::output::cuda::CudaDeviceTile, WsiError> {
    // No CUDA color conversion exists, so reject before spending a GPU decode.
    if job.output_colorspace == Jp2kColorSpace::YCbCr {
        return Err(WsiError::Unsupported {
            reason: "strict JP2K CUDA YCbCr output requires a resident CUDA RGB conversion".into(),
        });
    }
    let surface = sessions.with_j2k(|session| {
        let mut decoder = j2k_cuda::J2kDecoder::new(job.input).map_err(codec_error)?;
        decoder
            .decode_to_device_with_session(J2kPixelFormat::Rgb8, session)
            .map_err(cuda_jp2k_decode_error)
    })?;
    crate::output::cuda::CudaDeviceTile::from_j2k(surface, job.expected_width, job.expected_height)
}

fn cuda_jp2k_decode_error(err: j2k_cuda::Error) -> WsiError {
    WsiError::Unsupported {
        reason: format!("strict JP2K CUDA device decode failed: {err}"),
    }
}
