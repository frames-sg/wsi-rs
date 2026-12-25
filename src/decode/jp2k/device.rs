use super::prepare::prepare_jp2k_job;
use super::Jp2kDecodeJob;
use crate::error::WsiError;

#[cfg(feature = "metal")]
pub(crate) fn decode_batch_jp2k_metal(
    jobs: &[Jp2kDecodeJob<'_>],
    sessions: &crate::output::metal::MetalBackendSessions,
) -> Vec<Result<crate::output::metal::MetalDeviceTile, WsiError>> {
    if jobs.is_empty() {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    if jobs.len() > 1 {
        return super::metal_batch::decode_jobs_bounded(jobs, sessions, DEVICE_WINDOW_TARGET_BYTES);
    }
    jobs.iter()
        .map(|job| {
            prepare_jp2k_job(job)
                .and_then(|job| super::metal_backend::decode_prepared_jp2k_metal(&job, sessions))
        })
        .collect()
}

/// `regions` pairs full-resolution rectangles with reduction levels.
#[cfg(feature = "metal")]
pub(crate) fn decode_region_batch_jp2k_metal(
    source: &super::CodestreamSource,
    regions: &[(j2k_core::Rect, u8)],
    sessions: &crate::output::metal::MetalBackendSessions,
) -> Vec<Result<crate::output::metal::MetalDeviceTile, WsiError>> {
    let jobs = regions
        .iter()
        .map(|&(region, reduction)| {
            super::prepare::prepare_jp2k_region_job(
                source.bytes(),
                &source.grid,
                region,
                reduction,
                j2k_core::BackendRequest::Metal,
            )
        })
        .collect::<Vec<_>>();
    #[cfg(target_os = "macos")]
    if !jobs.is_empty() && (source.prepared.is_some() || jobs.len() > 1) {
        return super::metal_batch::decode_prepared_bounded(
            jobs,
            source.prepared.as_ref().map(|image| (image, regions)),
            sessions,
            DEVICE_WINDOW_TARGET_BYTES,
        );
    }
    jobs.into_iter()
        .map(|job| {
            job.and_then(|job| super::metal_backend::decode_prepared_jp2k_metal(&job, sessions))
        })
        .collect()
}

#[cfg(feature = "cuda")]
pub(crate) fn decode_batch_jp2k_cuda(
    jobs: &[Jp2kDecodeJob<'_>],
    sessions: &crate::output::cuda::CudaBackendSessions,
) -> Vec<Result<crate::output::cuda::CudaDeviceTile, WsiError>> {
    super::cuda::decode_prepared_jobs(jobs.iter().map(prepare_jp2k_job).collect(), sessions)
}

/// A byte limit alone admits many small images and retains too much native
/// workspace. An image over the window target still runs alone if admitted.
pub(crate) const DEVICE_WINDOW_MAX_IMAGES: usize = 16;
pub(crate) const DEVICE_WINDOW_TARGET_BYTES: u64 = 4 * 1024 * 1024;

/// Counts 4 bytes per pixel on every backend so Metal and CUDA windows match.
pub(crate) fn device_window_bytes(width: u32, height: u32) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4)
}

#[cfg(any(feature = "cuda", all(feature = "metal", target_os = "macos")))]
pub(super) struct DeviceWindow {
    images: usize,
    bytes: u64,
    target: u64,
}

#[cfg(any(feature = "cuda", all(feature = "metal", target_os = "macos")))]
impl DeviceWindow {
    pub(super) fn new(target: u64) -> Self {
        Self {
            images: 0,
            bytes: 0,
            target,
        }
    }

    /// Always admits the first image, however large.
    pub(super) fn admit(&mut self, width: u32, height: u32) -> bool {
        let next = device_window_bytes(width, height);
        if self.images == DEVICE_WINDOW_MAX_IMAGES
            || (self.images > 0 && self.bytes.saturating_add(next) > self.target)
        {
            return false;
        }
        self.images += 1;
        self.bytes = self.bytes.saturating_add(next);
        true
    }
}
