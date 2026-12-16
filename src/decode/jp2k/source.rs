//! One immutable raw codestream shared by its pyramid levels and viewport reads.
use std::sync::Arc;

use j2k::{
    BatchColor, BatchDecodeOptions, BatchItemError, BatchLayout, CpuBatchDecoder, CpuBatchSamples,
    EncodedImage, J2kReferenceGrid, PreparedImage, PreparedImageOperation, Rect,
};

use super::cpu::{decode_jp2k_region_to_sample_buffer, decoded_region_dimensions};
use super::{codec_error, Jp2kColorSpace};
use crate::core::types::{ColorSpace, CpuTile};
use crate::WsiError;

pub(crate) struct CodestreamSource {
    bytes: Arc<[u8]>,
    pub(super) grid: J2kReferenceGrid,
    pub(super) prepared: Option<PreparedImage>,
}

/// Options for the codec's batch decoders, shared by CPU region reads and
/// Metal batches.
pub(super) fn options() -> BatchDecodeOptions {
    let mut options = BatchDecodeOptions::default();
    options.layout = BatchLayout::Nhwc;
    // Unset, the codec sizes itself from the machine's cores instead of the
    // pool this process was given.
    options.workers = std::num::NonZeroUsize::new(crate::core::batch::cpu_worker_count());
    options
}

impl CodestreamSource {
    pub(crate) fn new(bytes: Vec<u8>, grid: J2kReferenceGrid) -> Result<Self, WsiError> {
        let bytes: Arc<[u8]> = bytes.into();
        let batch = j2k::prepare_batch(
            vec![EncodedImage::operation_source(bytes.clone())],
            options(),
        )
        .map_err(codec_error)?;
        let prepared = match batch.errors().first() {
            // Some valid RGB8 sources (e.g. mixed wavelet transforms) cannot
            // be described by a homogeneous codec batch. Keep strict RGB8 decoding.
            Some(error)
                if matches!(
                    error.source,
                    BatchItemError::NonRepresentableBatchOutput { .. }
                ) =>
            {
                None
            }
            Some(error) => return Err(codec_error(error)),
            None => Some(
                batch
                    .groups()
                    .first()
                    .and_then(|group| group.images().first())
                    .ok_or_else(|| codec_error("codec returned no prepared source"))?
                    .clone(),
            ),
        };
        Ok(Self {
            bytes,
            grid,
            prepared,
        })
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn bytes_owner(&self) -> Arc<[u8]> {
        self.bytes.clone()
    }

    fn operations<'a>(
        &self,
        image: &'a PreparedImage,
        regions: &[(Rect, u8)],
    ) -> Result<Vec<PreparedImageOperation<'a>>, WsiError> {
        regions
            .iter()
            .map(|&(rect, reduction)| {
                decoded_region_dimensions(&self.grid, rect, reduction)?;
                Ok(PreparedImageOperation::new(image, rect, reduction))
            })
            .collect()
    }

    pub(crate) fn read_cpu(&self, regions: &[(Rect, u8)]) -> Result<Vec<CpuTile>, WsiError> {
        if regions.is_empty() {
            return Ok(Vec::new());
        }
        let Some(image) = &self.prepared else {
            return regions
                .iter()
                .map(|&(roi, scale)| {
                    decode_jp2k_region_to_sample_buffer(
                        &self.bytes,
                        roi,
                        scale,
                        j2k::CpuDecodeParallelism::Auto,
                        Jp2kColorSpace::Rgb,
                    )
                })
                .collect();
        };
        let operations = self.operations(image, regions)?;
        let mut decoder = CpuBatchDecoder::new(options());
        let decoded = decoder
            .decode_operations(&operations)
            .map_err(codec_error)?;
        let (groups, errors) = decoded.into_parts();
        if let Some(error) = errors.first() {
            return Err(codec_error(error));
        }
        let mut output = vec![None; regions.len()];
        for group in groups {
            let (info, indices, _, _, samples) = group.into_parts();
            let (w, h) = info.dimensions;
            let CpuBatchSamples::U8(mut bytes) = samples else {
                return Err(codec_error("expected unsigned RGB8 codec output"));
            };
            let count = info
                .samples_per_image()
                .ok_or_else(|| codec_error("codec output size overflow"))?;
            if info.color != BatchColor::Rgb
                || info.layout != BatchLayout::Nhwc
                || count == 0
                || count.checked_mul(indices.len()) != Some(bytes.len())
            {
                return Err(codec_error("unexpected codec output layout"));
            }
            let single = indices.len() == 1;
            for (index, slot) in indices.into_iter().enumerate() {
                let tile = if single {
                    std::mem::take(&mut bytes)
                } else {
                    bytes[index * count..(index + 1) * count].to_vec()
                };
                output[slot] = Some(CpuTile::from_u8_interleaved(
                    w,
                    h,
                    3,
                    ColorSpace::Rgb,
                    tile,
                )?);
            }
        }
        output
            .into_iter()
            .map(|slot| slot.ok_or_else(|| codec_error("codec omitted a requested tile")))
            .collect()
    }
}
