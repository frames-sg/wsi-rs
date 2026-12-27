use super::*;
use crate::core::batch::cpu_worker_count;
use crate::core::limits::{OptionalWork, ReadExecutionContext};
use crate::core::registry::composition::{RegionReadPlan, RegionTileResolver};
use std::collections::HashMap;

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

#[derive(Default)]
struct RegionWindow<'a> {
    plans: Vec<(usize, u64, PlannedRegionRead<'a>)>,
    staging: u64,
    encoded: u64,
}

impl Slide {
    /// Reads level-coordinate regions in input order, with the same pixels as
    /// [`Self::read_region`]. Overlapping requests on the same plane share
    /// source tiles within each bounded batch. Returned images occupy memory
    /// for the entire call. An error discards all results.
    pub fn read_regions(&self, reqs: &[RegionRequest]) -> Result<Vec<CpuTile>, WsiError> {
        self.read_regions_admitted(reqs, None)
    }

    /// Like [`Self::read_regions`], with cooperative cancellation during
    /// admission, tile reads, and waits for another read's tiles. Cancelling
    /// a waiter leaves the producing read running.
    pub fn read_regions_controlled(
        &self,
        reqs: &[RegionRequest],
        control: &crate::ReadControl,
    ) -> Result<Vec<CpuTile>, WsiError> {
        let (control, diagnostics) = control.defer_diagnostics();
        let result = self.read_regions_admitted(reqs, Some(&control));
        diagnostics.flush();
        control.check_cancelled()?;
        result
    }

    fn read_regions_admitted(
        &self,
        reqs: &[RegionRequest],
        control: Option<&crate::ReadControl>,
    ) -> Result<Vec<CpuTile>, WsiError> {
        check_cancelled_opt(control)?;
        let mut order = Vec::with_capacity(reqs.len());
        for (i, req) in reqs.iter().enumerate() {
            check_cancelled_opt(control)?;
            let output = self.check_region_output(req)?;
            self.dataset()
                .level_at_plane(req.scene, req.series, req.level, req.plane)?;
            order.push((i, output));
        }
        let key = |&(i, _): &(usize, u64)| {
            let req = &reqs[i];
            let plane = req.plane.get();
            (
                req.scene.get(),
                req.series.get(),
                req.level.get(),
                plane.z,
                plane.c,
                plane.t,
            )
        };
        order.sort_by_key(key);
        let target = self.batch_target();
        let mut results = vec![None; reqs.len()];
        for group in order.chunk_by(|a, b| key(a) == key(b)) {
            let mut window = RegionWindow::default();
            for &(i, output) in group {
                check_cancelled_opt(control)?;
                let planned = self.plan_region_read(&reqs[i], None, output)?;
                let decoded = planned
                    .sizes
                    .iter()
                    .fold(0u64, |sum, &(n, _)| sum.saturating_add(n));
                // WHY: A shared batch retains its decoded tiles while composing outputs.
                // The codec can also use one decoded buffer per tile.
                let staging = output.saturating_add(output.max(decoded.saturating_mul(2)));
                let encoded = planned.encoded;
                let work = window
                    .staging
                    .saturating_add(staging)
                    .saturating_add(window.encoded.max(encoded));
                if work > target && !window.plans.is_empty() {
                    self.read_region_window(
                        reqs,
                        std::mem::take(&mut window),
                        control,
                        &mut results,
                    )?;
                }
                if planned.plan.hits.is_empty() || staging.saturating_add(encoded) > target {
                    results[i] =
                        Some(self.execute_region_plan(&reqs[i], output, planned, true, control)?);
                    continue;
                }
                window.staging = window.staging.saturating_add(staging);
                window.encoded = window.encoded.max(encoded);
                window.plans.push((i, output, planned));
            }
            if !window.plans.is_empty() {
                self.read_region_window(reqs, window, control, &mut results)?;
            }
        }
        Ok(results
            .into_iter()
            .map(|r| r.expect("every region was scheduled"))
            .collect())
    }

    fn read_region_window(
        &self,
        reqs: &[RegionRequest],
        window: RegionWindow<'_>,
        control: Option<&crate::ReadControl>,
        results: &mut [Option<CpuTile>],
    ) -> Result<(), WsiError> {
        let single = window.plans.len() == 1;
        if !single {
            let bytes = window.staging.saturating_add(window.encoded);
            self.with_admission(bytes, control, |execution| {
                let cache = self.shared_tile_cache();
                let mut ctx = SlideReadContext::new(Some(&cache), self.limits.region_pixels());
                let mut plans = Vec::with_capacity(window.plans.len());
                for (i, _, planned) in &window.plans {
                    check_cancelled_opt(control)?;
                    if let Some(result) = self.source.read_region_fastpath(&mut ctx, &reqs[*i]) {
                        let tile = result?;
                        self.validate_decoded_output(&tile, "decoded region")?;
                        results[*i] = Some(tile);
                    } else {
                        plans.push((*i, &planned.plan));
                    }
                }
                if let Some(&(first, _)) = plans.first() {
                    let Some(images) = self.compose_shared_regions(
                        &reqs[first],
                        &plans,
                        &cache,
                        execution,
                        window.encoded,
                    )?
                    else {
                        return Ok(());
                    };
                    for ((i, _), image) in plans.into_iter().zip(images) {
                        self.validate_decoded_output(&image, "decoded region")?;
                        results[i] = Some(image);
                    }
                }
                Ok(())
            })?;
        }
        // WHY: If the encoded inputs did not fit, release shared admission before
        // streaming the remaining regions. Their fast paths already declined.
        for (i, output, plan) in window.plans {
            if results[i].is_none() {
                check_cancelled_opt(control)?;
                results[i] =
                    Some(self.execute_region_plan(&reqs[i], output, plan, single, control)?);
            }
        }
        Ok(())
    }

    fn compose_shared_regions(
        &self,
        req: &RegionRequest,
        plans: &[(usize, &RegionReadPlan<'_>)],
        cache: &TileCache,
        execution: &ReadExecutionContext<'_>,
        reserved_encoded: u64,
    ) -> Result<Option<Vec<CpuTile>>, WsiError> {
        let control = execution.control;
        let mut slots = HashMap::new();
        let mut unique = Vec::new();
        for (_, plan) in plans {
            check_cancelled_opt(control)?;
            for hit in &plan.hits {
                slots.entry((hit.col, hit.row)).or_insert_with(|| {
                    unique.push(hit.clone());
                    unique.len() - 1
                });
            }
        }
        let keys = unique
            .iter()
            .map(|hit| CacheKey::from_region_tile(self.dataset().id, req, hit.col, hit.row));
        let tiles = if let Some(tiles) = cache.get_complete(keys) {
            tiles
        } else {
            let requests: Vec<_> = unique
                .iter()
                .map(|hit| req.tile_at(hit.col, hit.row))
                .collect();
            self.source
                .prepare_tile_encoded_bounds(&requests, control)?;
            let encoded = self.source.tile_batch_encoded_upper_bound(&requests)?;
            let _extra = if encoded > reserved_encoded {
                let Some(extra) = execution.try_extra(encoded - reserved_encoded)? else {
                    return Ok(None);
                };
                Some(extra)
            } else {
                None
            };
            let reader = AdmittedReader {
                source: self.source.as_ref(),
                execution,
            };
            RegionTileResolver::new(&reader, Some(cache), req, control).resolve(&unique)?
        };
        let compose = |scratch: &mut Vec<Arc<CpuTile>>,
                       (_, plan): &(usize, &RegionReadPlan<'_>)| {
            check_cancelled_opt(control)?;
            scratch.clear();
            scratch.extend(
                plan.hits
                    .iter()
                    .map(|hit| tiles[slots[&(hit.col, hit.row)]].clone()),
            );
            plan.compose(scratch)
        };
        let pixels_to_copy = plans
            .iter()
            .filter(|(_, plan)| plan.hits.len() > 1)
            .map(|(_, plan)| u64::from(plan.output_width) * u64::from(plan.output_height))
            .sum::<u64>();
        if plans.len() > 1 && pixels_to_copy >= 512 * 512 {
            use rayon::prelude::*;
            crate::core::batch::install_codec_cpu(|| {
                plans
                    .par_iter()
                    .map_init(Vec::new, compose)
                    .collect::<Result<Vec<_>, _>>()
            })
            .map(Some)
        } else {
            let mut scratch = Vec::new();
            plans
                .iter()
                .map(|plan| compose(&mut scratch, plan))
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        }
    }
}
