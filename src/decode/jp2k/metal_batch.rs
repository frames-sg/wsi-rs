//! Operation-local native Metal grouping and ordered WSI materialization.
use std::collections::HashMap;
use std::sync::Arc;

use j2k::{BatchColor, BatchItemError, BatchLayout, EncodedImage, NativeSampleType};
use j2k_metal::MetalBatchDecoder;

use super::device::DeviceWindow;
use super::metal_backend::{cropped_metal_jp2k_tile, decode_prepared_jp2k_metal};
use super::prepare::{prepare_jp2k_job, PreparedJp2kJob};
use super::{codec_error, Jp2kColorSpace, Jp2kDecodeJob};
use crate::core::execution_telemetry::{record, Event};
use crate::output::metal::{MetalBackendSessions, MetalDeviceTile};
use crate::WsiError;

type TileResult = Result<MetalDeviceTile, WsiError>;

/// A prepared job with the index of its request, which is also its place in
/// the output.
type Slot<'a> = (usize, PreparedJp2kJob<'a>);

pub(super) fn decode_jobs_bounded(
    jobs: &[Jp2kDecodeJob<'_>],
    sessions: &MetalBackendSessions,
    output_target: u64,
) -> Vec<TileResult> {
    decode_prepared_bounded(
        jobs.iter().map(prepare_jp2k_job).collect(),
        None,
        sessions,
        output_target,
    )
}

/// Decodes prepared jobs in device windows of at most `output_target` decoded
/// bytes, keeping job order.
pub(super) fn decode_prepared_bounded(
    jobs: Vec<Result<PreparedJp2kJob<'_>, WsiError>>,
    source: Option<(&j2k::PreparedImage, &[(j2k_core::Rect, u8)])>,
    sessions: &MetalBackendSessions,
    output_target: u64,
) -> Vec<TileResult> {
    let mut output = Vec::with_capacity(jobs.len());
    let mut prepared = Vec::with_capacity(jobs.len());
    for (slot, job) in jobs.into_iter().enumerate() {
        match job {
            Ok(job) => {
                prepared.push((slot, job));
                output.push(None);
            }
            Err(error) => output.push(Some(Err(error))),
        }
    }
    // The borrow is valid for the entire read, so identical input slices can
    // share one immutable codec buffer across device windows.
    let mut owned = HashMap::new();
    let mut start = 0;
    while start < prepared.len() {
        let end = bounded_end(&prepared, start, output_target);
        let window = &prepared[start..end];
        let batch = match source {
            Some((image, regions)) if !sessions.cooperative_requested() => MetalInputs::Regions(
                window
                    .iter()
                    .map(|&(slot, _)| {
                        let (rect, reduction) = regions[slot];
                        j2k::PreparedImageOperation::new(image, rect, reduction)
                    })
                    .collect(),
            ),
            _ => MetalInputs::Tiles(
                window
                    .iter()
                    .map(|(_, job)| {
                        // Cooperative execution uses the codec's prepared-batch API.
                        let bytes = match source {
                            Some((image, _)) => image.bytes().clone(),
                            None => owned
                                .entry((job.input.as_ptr(), job.input.len()))
                                .or_insert_with(|| Arc::<[u8]>::from(job.input))
                                .clone(),
                        };
                        EncodedImage::new(bytes, job.request)
                    })
                    .collect(),
            ),
        };
        let result = decode_groups(batch, window, &mut output, sessions);
        if let Err(error) = result {
            let reason = error.to_string();
            for &(slot, _) in window {
                if output[slot].is_none() {
                    output[slot] = Some(Err(WsiError::Jp2k(reason.clone())));
                }
            }
        }
        start = end;
    }
    convert_outputs(&prepared, &mut output, sessions);
    output
        .into_iter()
        .map(|tile| {
            tile.unwrap_or_else(|| {
                Err(WsiError::Jp2k(
                    "Metal batch did not return the requested source index".into(),
                ))
            })
        })
        .map(|tile| tile.and_then(|tile| sessions.retain_readback_queue(tile)))
        .collect()
}

enum MetalInputs<'a> {
    Tiles(Vec<EncodedImage>),
    Regions(Vec<j2k::PreparedImageOperation<'a>>),
}

/// Decodes one window, `inputs[i]` being the input of `window[i]`, and writes
/// each tile's result to its slot of `output`.
fn decode_groups(
    inputs: MetalInputs<'_>,
    window: &[Slot<'_>],
    output: &mut [Option<TileResult>],
    sessions: &MetalBackendSessions,
) -> Result<(), WsiError> {
    let mut decoder = MetalBatchDecoder::with_backend_session_and_options(
        sessions.j2k().clone(),
        super::source::options(),
    );
    record(Event::MetalBatchSubmissions, 1);
    let result = match inputs {
        MetalInputs::Regions(operations) => {
            record(Event::MetalCompletionWaits, 1);
            decoder.decode_operations(&operations)
        }
        MetalInputs::Tiles(inputs) => {
            let prepared = decoder.prepare(inputs).map_err(codec_error)?;
            if let Some((workers, _slot)) = sessions.try_cooperative_decode() {
                record(Event::MetalCompletionWaits, 1);
                decoder.decode_prepared_cooperative(&prepared, workers)
            } else {
                let pending = decoder.submit_prepared(&prepared).map_err(codec_error)?;
                record(Event::MetalCompletionWaits, 1);
                pending.wait()
            }
        }
    }
    .map_err(codec_error)?;
    record(
        Event::MetalBatchGroups,
        decoder.submissions().map_err(codec_error)? as usize,
    );
    let (groups, errors, group_errors) = result.into_parts();
    apply_indexed_errors(&errors, window, output, sessions);
    for error in group_errors {
        let (indices, error) = error.into_parts();
        let capability_rejection = matches!(
            error,
            j2k_metal::Error::UnsupportedMetalRequest { .. }
                | j2k_metal::Error::MetalDirectFallback { .. }
        );
        for index in indices {
            let (slot, job) = &window[index];
            output[*slot] = Some(if capability_rejection {
                strict_single_without_conversion(job, sessions)
            } else {
                Err(codec_error(&error))
            });
        }
    }
    for group in groups {
        record(
            Event::MetalCpuTier1Images,
            group.dispatch_report().cpu_tier1_images,
        );
        let (info, indices, _, _, surfaces) = group.into_parts();
        if info.layout != BatchLayout::Nhwc
            || info.color != BatchColor::Rgb
            || info.sample_type != NativeSampleType::U8
            || info.precision != 8
            || info.signed
            || indices.len() != surfaces.len()
        {
            for index in indices {
                output[window[index].0] = Some(Err(WsiError::Jp2k(
                    "Metal batch violated unsigned NHWC RGB8 output contract".into(),
                )));
            }
            continue;
        }
        for (index, surface) in indices.into_iter().zip(surfaces) {
            let (slot, job) = &window[index];
            output[*slot] = Some(cropped_metal_jp2k_tile(surface, job));
        }
    }
    #[cfg(feature = "route-telemetry")]
    crate::core::execution_telemetry::record_metal_pools(sessions);
    Ok(())
}

/// The end of the device window that starts at `prepared[start]`.
fn bounded_end(prepared: &[Slot<'_>], start: usize, output_target: u64) -> usize {
    let mut window = DeviceWindow::new(output_target);
    let admitted = prepared[start..]
        .iter()
        .take_while(|(_, job)| window.admit(job.decoded_width, job.decoded_height))
        .count();
    start + admitted
}

fn apply_indexed_errors(
    errors: &[j2k::IndexedBatchError],
    window: &[Slot<'_>],
    output: &mut [Option<TileResult>],
    sessions: &MetalBackendSessions,
) {
    for error in errors {
        let (slot, job) = &window[error.index];
        output[*slot] = Some(
            if matches!(
                error.source,
                BatchItemError::NonRepresentableBatchOutput { .. }
            ) {
                // Only representability rejection may use the strict single-image
                // Metal path. Parse/decode failures retain their per-input error.
                strict_single_without_conversion(job, sessions)
            } else {
                Err(codec_error(error))
            },
        );
    }
}

fn strict_single_without_conversion(
    job: &PreparedJp2kJob<'_>,
    sessions: &MetalBackendSessions,
) -> TileResult {
    // Conversion is shared with the successful native groups after all crops.
    let mut raw = *job;
    raw.output_colorspace = Jp2kColorSpace::Rgb;
    decode_prepared_jp2k_metal(&raw, sessions)
}

/// Converts every decoded YCbCr tile to RGB in one Metal submission.
fn convert_outputs(
    prepared: &[Slot<'_>],
    output: &mut [Option<TileResult>],
    sessions: &MetalBackendSessions,
) {
    let mut indices = Vec::new();
    let mut tiles = Vec::new();
    for (slot, job) in prepared {
        if job.output_colorspace == Jp2kColorSpace::YCbCr {
            if let Some(Ok(tile)) = &output[*slot] {
                indices.push(*slot);
                tiles.push(tile.clone());
            }
        }
    }
    if tiles.is_empty() {
        return;
    }
    match sessions.ycbcr8_tiles_to_rgb8(&tiles) {
        Ok(converted) if converted.len() == indices.len() => {
            for (index, tile) in indices.into_iter().zip(converted) {
                output[index] = Some(Ok(tile));
            }
        }
        result => {
            let reason = result.err().map_or_else(
                || "Metal converter returned wrong tile count".into(),
                |error| error.to_string(),
            );
            for index in indices {
                output[index] = Some(Err(WsiError::Jp2k(reason.clone())));
            }
        }
    }
}
