use std::path::Path;
use std::sync::Arc;

use crate::core::registry::{
    BackendOpenConfig, ConfiguredDatasetReader, ConfiguredFormatProbe, FormatProbe,
    ManagedSlideReader, ProbeConfidence, ProbeResult, SlideReader,
};
use crate::core::types::{
    CpuTile, Dataset, RawCompressedTile, RegularTile, TileCodecKind, TileLocation, TileRequest,
};
use crate::error::WsiError;

mod pixels;
mod scene;
mod slide;

use scene::EtsTileKey;
use slide::{companion_dir, OlympusVsiSlide};

pub(crate) struct OlympusVsiBackend;

impl FormatProbe for OlympusVsiBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        let detected = is_vsi_path(path) && companion_dir(path).is_some_and(|dir| dir.is_dir());
        if detected {
            return Ok(ProbeResult::detected("olympus", ProbeConfidence::Definite));
        }
        // Callers can observe this confidence, so it stays Definite.
        Ok(ProbeResult {
            detected: false,
            vendor: String::new(),
            confidence: ProbeConfidence::Definite,
        })
    }
}

impl ConfiguredFormatProbe for OlympusVsiBackend {}

impl ConfiguredDatasetReader for OlympusVsiBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        let reader = Box::new(OlympusVsiReader {
            slide: Arc::new(OlympusVsiSlide::parse_with_config(path, config)?),
        });
        Ok(reader)
    }
}

struct OlympusVsiReader {
    slide: Arc<OlympusVsiSlide>,
}

impl SlideReader for OlympusVsiReader {
    fn dataset(&self) -> &Dataset {
        &self.slide.dataset
    }

    fn source_dependencies(&self) -> Vec<std::path::PathBuf> {
        self.slide
            .scenes
            .iter()
            .map(|scene| scene.path.clone())
            .collect()
    }

    fn read_tiles_cpu(&self, reqs: &[TileRequest]) -> Result<Vec<CpuTile>, WsiError> {
        let mut output = vec![None; reqs.len()];
        let mut jobs = Vec::new();
        let mut slots = Vec::new();
        let mut unique = std::collections::HashMap::new();
        let mut duplicates = Vec::new();
        for (slot, req) in reqs.iter().enumerate() {
            let (scene, _, tile) = self.tile_for_request(req)?;
            let key = (req.scene.get(), tile_key(req));
            if let Some(&source_slot) = unique.get(&key) {
                duplicates.push((slot, source_slot));
                continue;
            }
            unique.insert(key, slot);
            if let Some(tile) = tile {
                jobs.push(
                    scene
                        .prepare_tile(tile)
                        .map_err(|err| WsiError::tile_read(req, err.to_string()))?,
                );
                slots.push(slot);
            } else {
                let level = &scene.levels[0];
                output[slot] = Some(scene.background_tile(level.tile_width, level.tile_height)?);
            }
        }
        let decoded = crate::decode::jp2k::decode_batch_jp2k(&jobs);
        let decoded =
            crate::core::batch::expect_exact_count(decoded, slots.len(), "Olympus ETS batch")?;
        for (slot, tile) in slots.into_iter().zip(decoded) {
            output[slot] =
                Some(tile.map_err(|err| WsiError::tile_read(&reqs[slot], err.to_string()))?);
        }
        for (slot, source_slot) in duplicates {
            output[slot] = output[source_slot].clone();
        }
        Ok(output
            .into_iter()
            .map(|tile| tile.expect("every ETS request has an output slot"))
            .collect())
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        crate::core::batch::exactly_one(
            self.read_tiles_cpu(std::slice::from_ref(req))?,
            "Olympus ETS tile",
        )
    }

    fn tile_codec_kind(&self, req: &TileRequest) -> TileCodecKind {
        // Sparse tiles are synthesized from the ETS background without a codec.
        match self.tile_for_request(req) {
            Ok((_, _, Some(_))) => TileCodecKind::Jp2k,
            Ok((_, _, None)) | Err(_) => TileCodecKind::Other,
        }
    }

    fn read_raw_compressed_tile(&self, req: &TileRequest) -> Result<RawCompressedTile, WsiError> {
        let (scene, _, tile) = self.tile_for_request(req)?;
        let tile = tile.ok_or_else(|| WsiError::Unsupported {
            reason: format!(
                "ETS tile ({}, {}) at level {} has no stored codestream: the tile table leaves this background tile out, and readers paint the ETS background color (tile_location reports it Absent)",
                req.col,
                req.row,
                req.level.get()
            ),
        })?;
        scene.raw_compressed_tile(tile)
    }

    /// Tiles missing from the ETS tile table are background, reported as absent.
    fn tile_location(&self, req: &TileRequest) -> Result<TileLocation, WsiError> {
        let (scene, bounds, tile) = self.tile_for_request(req)?;
        let Some(tile) = tile else {
            return Ok(TileLocation::Absent);
        };
        scene.tile_location(tile, bounds.width, bounds.height)
    }

    #[cfg(feature = "metal")]
    fn read_tiles_metal(
        &self,
        reqs: &[TileRequest],
        sessions: &crate::output::metal::MetalBackendSessions,
    ) -> Result<Vec<crate::output::metal::MetalDeviceTile>, WsiError> {
        let stored = self.stored_jp2k_tiles(reqs)?;
        crate::core::batch::map_tile_results(
            crate::decode::jp2k::decode_batch_jp2k_metal(
                &stored.jobs(j2k_core::BackendRequest::Metal),
                sessions,
            ),
            reqs,
        )
    }

    #[cfg(feature = "cuda")]
    fn read_tiles_cuda(
        &self,
        reqs: &[TileRequest],
        sessions: &crate::output::cuda::CudaBackendSessions,
    ) -> Result<Vec<crate::output::cuda::CudaDeviceTile>, WsiError> {
        let stored = self.stored_jp2k_tiles(reqs)?;
        crate::core::batch::map_tile_results(
            crate::decode::jp2k::decode_batch_jp2k_cuda(
                &stored.jobs(j2k_core::BackendRequest::Cuda),
                sessions,
            ),
            reqs,
        )
    }
}

#[cfg(any(feature = "metal", feature = "cuda"))]
struct StoredJp2kTiles<'a> {
    payloads: Vec<Vec<u8>>,
    /// The scene and payload index of each request, in request order.
    slots: Vec<(&'a scene::EtsScene, usize)>,
}

#[cfg(any(feature = "metal", feature = "cuda"))]
impl StoredJp2kTiles<'_> {
    fn jobs(
        &self,
        backend: j2k_core::BackendRequest,
    ) -> Vec<crate::decode::jp2k::Jp2kDecodeJob<'_>> {
        self.slots
            .iter()
            .map(|(scene, index)| scene.jp2k_job(&self.payloads[*index], backend))
            .collect()
    }
}

impl OlympusVsiReader {
    /// Sparse background tiles have no codestream, so device reads reject them
    /// rather than upload host pixels.
    #[cfg(any(feature = "metal", feature = "cuda"))]
    fn stored_jp2k_tiles(&self, reqs: &[TileRequest]) -> Result<StoredJp2kTiles<'_>, WsiError> {
        use std::collections::hash_map::Entry;
        let mut unique = std::collections::HashMap::new();
        let mut payloads = Vec::new();
        let mut slots = Vec::with_capacity(reqs.len());
        for req in reqs {
            let (scene, _, tile) = self.tile_for_request(req)?;
            let tile = tile.ok_or_else(|| WsiError::Unsupported {
                reason: "device backend not available for sparse ETS background tile".into(),
            })?;
            let index = match unique.entry((req.scene.get(), tile_key(req))) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    payloads.push(
                        scene
                            .read_payload(tile)
                            .map_err(|err| WsiError::tile_read(req, err.to_string()))?,
                    );
                    *entry.insert(payloads.len() - 1)
                }
            };
            slots.push((scene, index));
        }
        Ok(StoredJp2kTiles { payloads, slots })
    }

    fn tile_for_request(
        &self,
        req: &TileRequest,
    ) -> Result<(&scene::EtsScene, RegularTile, Option<&scene::EtsTile>), WsiError> {
        let (_, level) = self
            .slide
            .dataset
            .level_at_plane(req.scene, req.series, req.level, req.plane)?;
        let bounds = level
            .regular_tile(req)?
            .ok_or_else(|| WsiError::tile_read(req, "ETS levels are regular grids"))?;
        // Dataset scenes are built in the order of `slide.scenes`.
        let scene = &self.slide.scenes[req.scene.get()];
        Ok((scene, bounds, scene.tiles.get(&tile_key(req))))
    }
}

fn tile_key(req: &TileRequest) -> EtsTileKey {
    EtsTileKey {
        level: req.level.get(),
        z: req.plane.get().z,
        c: req.plane.get().c,
        t: req.plane.get().t,
        col: req.col as u32,
        row: req.row as u32,
    }
}

impl ManagedSlideReader for OlympusVsiReader {
    fn tile_encoded_upper_bound(&self, req: &TileRequest) -> Result<u64, WsiError> {
        Ok(self
            .tile_for_request(req)?
            .2
            .map_or(0, |tile| u64::from(tile.byte_count)))
    }
    fn tile_batch_encoded_upper_bound(&self, reqs: &[TileRequest]) -> Result<u64, WsiError> {
        let mut unique = std::collections::HashSet::new();
        reqs.iter().try_fold(0_u64, |sum, req| {
            let tile = self.tile_for_request(req)?.2;
            if !unique.insert((req.scene.get(), tile_key(req))) {
                return Ok(sum);
            }
            Ok(sum.saturating_add(tile.map_or(0, |tile| u64::from(tile.byte_count))))
        })
    }
    fn display_tile_encoded_upper_bound(
        &self,
        _: &crate::TileViewRequest,
    ) -> Result<u64, WsiError> {
        Ok(self.slide.scenes[0].encoded_unit_limit)
    }
    fn associated_encoded_upper_bound(&self, _: &str) -> Result<u64, WsiError> {
        Ok(self.slide.scenes[0].encoded_unit_limit)
    }
    fn region_fastpath_encoded_upper_bound(
        &self,
        _: &crate::RegionRequest,
    ) -> Result<u64, WsiError> {
        Ok(self.slide.scenes[0].encoded_unit_limit)
    }
}

pub(crate) fn is_vsi_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some(ext) if ext.eq_ignore_ascii_case("vsi")
    )
}

#[cfg(test)]
mod tests;
