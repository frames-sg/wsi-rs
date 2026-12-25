use super::*;
use crate::core::batch::cpu_worker_count;
use crate::core::limits::{OptionalWork, ReadExecutionContext};
use crate::core::registry::composition::RegionReadPlan;

pub(super) struct PlannedRegionRead<'a> {
    pub(super) plan: RegionReadPlan<'a>,
    pub(super) work_bytes: u64,
    sizes: Vec<(u64, u64)>,
    encoded: u64,
}

impl Slide {
    pub(super) fn plan_region_read<'a>(
        &'a self,
        req: &RegionRequest,
        origin: Option<(f64, f64)>,
        output_bytes: u64,
    ) -> Result<PlannedRegionRead<'a>, WsiError> {
        let plan = RegionReadPlan::new(self.dataset(), req, origin, self.limits.region_pixels())?;
        let encoded = self.source.region_fastpath_encoded_upper_bound(req)?;
        let sizes = plan
            .hits
            .iter()
            .map(|hit| {
                Ok((
                    self.estimate_tile_output_bytes(&req.tile_at(hit.col, hit.row))?,
                    0,
                ))
            })
            .collect::<Result<Vec<_>, WsiError>>()?;
        let largest = sizes.iter().map(|&(decoded, _)| decoded).max().unwrap_or(0);
        let work = self.region_work_bytes(encoded, output_bytes, largest, origin.is_some())?;
        Ok(PlannedRegionRead {
            plan,
            work_bytes: work,
            sizes,
            encoded,
        })
    }
}

impl PlannedRegionRead<'_> {
    /// Hold the returned optional work until composition completes because it
    /// reserves staging for parallel tile decoding.
    pub(super) fn batch_ends<'e>(
        &mut self,
        slide: &Slide,
        req: &RegionRequest,
        output_bytes: u64,
        cache: &TileCache,
        execution: &'e ReadExecutionContext<'_>,
    ) -> Result<(Vec<usize>, Option<OptionalWork<'e>>), WsiError> {
        // Tile bounds are queried here because a handled fast path never needs them.
        let tiles: Vec<_> = self
            .plan
            .hits
            .iter()
            .map(|hit| req.tile_at(hit.col, hit.row))
            .collect();
        // Some readers know stored tile sizes only after loading an index. Without it,
        // each tile reserves a whole encoded unit and tiles stream one at a time.
        // Fully cached regions need no index.
        if !composition::region_plan_is_cached(cache, slide.dataset().id, req, &self.plan) {
            slide
                .source
                .prepare_tile_encoded_bounds(&tiles, execution.control)?;
        }
        for ((_, encoded), tile) in self.sizes.iter_mut().zip(&tiles) {
            *encoded = slide.source.tile_encoded_upper_bound(tile)?;
        }
        let sizes = &self.sizes;
        let encoded = self.encoded;
        let largest = sizes.iter().map(|&(decoded, _)| decoded).max().unwrap_or(0);
        // Limit staging for concurrent reads of small regions, but always
        // allow one source tile. Complete batches use the full budgets below.
        let staging = (output_bytes / 2).min(1024 * 1024).max(largest);
        let (all_decoded, all_encoded) = sizes.iter().fold(
            (0_u64, 0_u64),
            |(decoded, encoded), &(next_decoded, next_encoded)| {
                (
                    decoded.saturating_add(next_decoded),
                    encoded.saturating_add(next_encoded),
                )
            },
        );
        // A complete batch can use both output-sized allowances because composition
        // has not started. Keep it even with one worker, since the codec limits
        // concurrency rather than batch size.
        if all_decoded <= output_bytes && all_encoded <= encoded {
            let ends = if sizes.is_empty() {
                Vec::new()
            } else {
                vec![sizes.len()]
            };
            return Ok((ends, None));
        }
        // A tile larger than the staging allowance otherwise streams alone. Optional
        // memory for decoded and codec staging lets idle cores decode several at once.
        let width = (1 + crate::core::batch::idle_cores()).min(sizes.len());
        // Each batched tile needs its decoded bytes twice: output and codec work.
        let extra = largest
            .saturating_mul(2 * width as u64)
            .saturating_sub(staging);
        let parallel = if width > 1 && extra > 0 {
            execution.try_extra(extra)?
        } else {
            None
        };
        let (staging, width) = match parallel {
            Some(_) => (staging.saturating_add(extra), Some(width)),
            None => (staging, None),
        };
        let mut workers = width;
        let mut batch_ends = Vec::new();
        let mut start = 0;
        while start < sizes.len() {
            let mut end = start + 1;
            let (mut decoded, mut inputs) = sizes[start];
            while end < sizes.len() {
                let next_decoded = decoded.saturating_add(sizes[end].0);
                let next_inputs = inputs.saturating_add(sizes[end].1);
                // The composed output already uses one allowance, so decoded tiles and codec
                // work share staging. Unused encoded capacity must not widen batches.
                if next_decoded.saturating_mul(2) > staging || next_inputs > encoded {
                    break;
                }
                // Singleton staging needs no worker count. Querying it starts
                // the codec pool, even for cached reads of ordinary JPEG tiles.
                if end - start >= *workers.get_or_insert_with(cpu_worker_count) {
                    break;
                }
                decoded = next_decoded;
                inputs = next_inputs;
                end += 1;
            }
            batch_ends.push(end);
            start = end;
        }
        Ok((batch_ends, parallel))
    }
}
