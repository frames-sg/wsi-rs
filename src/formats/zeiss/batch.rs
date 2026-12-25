//! Operation-local CZI source blocks shared by ordered logical tile outputs.
use super::locations::placement_in_tile;
use super::metadata::level_ratio;
use super::slide::checked_subblock;
use super::*;
use rayon::prelude::*;

pub(super) enum PreparedSubblock {
    Raw(RawSubBlock),
    Decoded(Arc<CpuTile>),
}
pub(super) type PreparedSubblocks = HashMap<u64, PreparedSubblock>;

impl ZeissReader {
    pub(super) fn read_cpu_batch(&self, reqs: &[TileRequest]) -> Result<Vec<CpuTile>, WsiError> {
        if reqs.len() <= 1 {
            return reqs.iter().map(|req| self.read_tile_cpu(req)).collect();
        }
        if let Some(tiles) = self.cached_batch(reqs) {
            return Ok(tiles);
        }
        let limits = self.slide.limits;
        let logical_bytes = reqs
            .iter()
            .filter_map(|req| self.batch_tile_geometry(req))
            .fold(0_u64, |sum, (bounds, _)| {
                sum.saturating_add(
                    u64::from(bounds.width)
                        .saturating_mul(u64::from(bounds.height))
                        .saturating_mul(4),
                )
            });
        // Stay within the configured limits and the enclosing reader's reservation of
        // one encoded unit plus two output buffers.
        let target = crate::formats::geometry::batch_decode_target(limits, logical_bytes);
        let workers = crate::core::batch::cpu_worker_count();
        let mut output = Vec::with_capacity(reqs.len());
        let mut start = 0;
        while start < reqs.len() {
            let mut sources = HashMap::new();
            let mut order = Vec::new();
            let mut cached = Vec::new();
            let mut work = 0_u64;
            let mut live_bytes = 0_u64;
            let mut largest_source = 0_u64;
            for req in &reqs[start..] {
                let Some((bounds, ratio)) = self.batch_tile_geometry(req) else {
                    break;
                };
                let tile = self
                    .slide
                    .tile_cache
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&(req.scene.get(), req.level.get() as usize, req.col, req.row))
                    .cloned();
                if let Some(tile) = tile {
                    cached.push(Some(tile));
                    continue;
                }
                let Some(infos) = self.batch_source_infos(req, &bounds, ratio)? else {
                    break;
                };
                let mut additions: Vec<DirectorySubBlockInfo> = Vec::new();
                let mut next_live = live_bytes;
                let mut next_largest = largest_source;
                let mut next_work =
                    work.saturating_add(u64::from(bounds.width) * u64::from(bounds.height) * 3);
                for info in infos {
                    if sources.contains_key(&info.file_position)
                        || additions
                            .iter()
                            .any(|prior| prior.file_position == info.file_position)
                    {
                        continue;
                    }
                    let encoded = self
                        .slide
                        .source_subblock_encoded_upper_bound(info.file_position)?;
                    let source_pixels = u64::from(info.stored_size.w)
                        .saturating_mul(u64::from(info.stored_size.h))
                        .saturating_mul(info.pixel_type.bytes_per_pixel() as u64);
                    let (retained, codec_work) =
                        if info.compression == CziCompressionMode::UnCompressed {
                            (encoded, 0)
                        } else {
                            (source_pixels, source_pixels.saturating_mul(2))
                        };
                    next_live = next_live.saturating_add(retained);
                    next_largest = next_largest.max(retained);
                    next_work = next_work.saturating_add(encoded).saturating_add(codec_work);
                    additions.push(info);
                }
                // Retained source bytes are bounded by the logical batch size, not by spare
                // encoded allowance. A source larger than the batch is staged alone.
                if next_work > target
                    || sources.len() + additions.len() > workers
                    || next_live > logical_bytes.max(next_largest)
                {
                    break;
                }
                for info in additions {
                    order.push(info.file_position);
                    sources.insert(info.file_position, info);
                }
                work = next_work;
                live_bytes = next_live;
                largest_source = next_largest;
                cached.push(None);
            }
            if cached.is_empty() {
                output.push(self.read_tile_cpu(&reqs[start])?);
                start += 1;
                continue;
            }
            // Source ownership precedes pool dispatch. Wait only after all
            // local producers have completed, on the original calling thread.
            self.slide.probe.record_prepared_bytes(|| {
                sources
                    .values()
                    .map(|info| {
                        u64::from(info.stored_size.w)
                            * u64::from(info.stored_size.h)
                            * info.pixel_type.bytes_per_pixel() as u64
                    })
                    .sum()
            });
            // Raw subblocks bypass the cache, so they have no claim and always need a read.
            let (owned, settled): (Vec<_>, Vec<_>) = order
                .iter()
                .enumerate()
                .map(|(index, key)| {
                    let info = &sources[key];
                    let claim = (info.compression != CziCompressionMode::UnCompressed)
                        .then(|| self.slide.claim_subblock(info));
                    (index, *key, claim)
                })
                .partition(|(.., claim)| claim.as_ref().is_none_or(|claim| claim.needs_decode()));
            let decode = |(index, key, claim)| {
                let info = &sources[&key];
                let result = match claim {
                    Some(claim) => self
                        .slide
                        .resolve_subblock_claim(info, claim)
                        .map(PreparedSubblock::Decoded),
                    None => self
                        .slide
                        .read_source_subblock(info)
                        .map(PreparedSubblock::Raw),
                };
                (index, key, result)
            };
            let mut results = if owned.len() <= 1 {
                owned.into_iter().map(decode).collect::<Vec<_>>()
            } else {
                crate::core::batch::install_codec_cpu(|| {
                    owned.into_par_iter().map(decode).collect::<Vec<_>>()
                })
            };
            results.extend(settled.into_iter().map(decode));
            results.sort_unstable_by_key(|(index, _, _)| *index);
            let prepared = results
                .into_iter()
                .map(|(_, key, result)| result.map(|tile| (key, tile)))
                .collect::<Result<PreparedSubblocks, _>>()?;
            let end = start + cached.len();
            for (req, cached) in reqs[start..end].iter().zip(cached) {
                output.push(match cached {
                    Some(tile) => tile,
                    None => self.slide.read_tile_with_sources(
                        req.scene.get(),
                        req.series.get(),
                        req.level.get(),
                        req.col,
                        req.row,
                        Some(&prepared),
                    )?,
                });
            }
            start = end;
        }
        Ok(output)
    }

    fn cached_batch(&self, reqs: &[TileRequest]) -> Option<Vec<CpuTile>> {
        let mut cache = self
            .slide
            .tile_cache
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        reqs.iter()
            .map(|req| {
                self.batch_tile_geometry(req)?;
                cache
                    .get(&(req.scene.get(), req.level.get() as usize, req.col, req.row))
                    .cloned()
            })
            .collect()
    }

    /// `None` for invalid requests, which must not reach the tile cache because
    /// its key carries no plane. [`Self::read_tile_cpu`] reports their errors.
    fn batch_tile_geometry(&self, req: &TileRequest) -> Option<(RegularTile, i64)> {
        let (_, level) = self
            .slide
            .dataset
            .level_at_plane(req.scene, req.series, req.level, req.plane)
            .ok()?;
        let tile = level.regular_tile(req).ok().flatten()?;
        Some((tile, level_ratio(level)))
    }

    fn batch_source_infos(
        &self,
        req: &TileRequest,
        bounds: &RegularTile,
        ratio: i64,
    ) -> Result<Option<Vec<DirectorySubBlockInfo>>, WsiError> {
        let indices = self
            .slide
            .tile_candidates(req.level.get(), req.col, req.row);
        let mut infos = Vec::new();
        let czi = self
            .slide
            .czi
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for &index in indices {
            let info = checked_subblock(&czi, index)?;
            if !info.compression.is_wsi_supported()
                || !matches!(info.pixel_type, CziPixelType::Bgr24 | CziPixelType::Bgra32)
            {
                return Ok(None);
            }
            if placement_in_tile(info, self.slide.subblock_origin, ratio, bounds).is_some() {
                infos.push(info.clone());
            }
        }
        Ok(Some(infos))
    }
}
