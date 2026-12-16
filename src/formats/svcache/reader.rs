use super::storage::{
    cache_planes_are_addressable, dataset_from_metadata, read_svcache_with_budget_and_identity,
};
use super::*;

impl FormatProbe for SvcacheBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
        let mut magic = [0_u8; 8];
        if file.read_exact(&mut magic).is_err() {
            return Ok(ProbeResult::not_detected("svcache"));
        }
        if &magic == MAGIC {
            return Ok(ProbeResult::detected("svcache", ProbeConfidence::Definite));
        }
        // Preserve the existing externally observable negative confidence.
        Ok(ProbeResult {
            detected: false,
            vendor: "svcache".into(),
            confidence: ProbeConfidence::Definite,
        })
    }
}

impl ConfiguredFormatProbe for SvcacheBackend {}

impl DatasetReader for SvcacheBackend {
    fn open(&self, path: &Path) -> Result<Box<dyn SlideReader>, WsiError> {
        let reader = self.open_with_config(path, BackendOpenConfig::deterministic())?;
        Ok(reader)
    }
}

impl ConfiguredDatasetReader for SvcacheBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        let budget = OpenBudget::new(config.limits);
        let (file, payload_start, metadata) = read_svcache_with_budget_and_identity(path, &budget)?;
        if !cache_planes_are_addressable(&metadata) {
            return Err(WsiError::UnsupportedFormat(
                "svcache schema 4 has no plane index for this multi-plane slide".into(),
            ));
        }
        let dataset = dataset_from_metadata(path, &metadata);
        let associated_index_bytes = entry_bytes::<(String, usize)>(metadata.associated.len());
        budget.retain_index(associated_index_bytes)?;
        let mut associated_index = reserved_map(
            metadata.associated.len(),
            "svcache associated-image index",
            associated_index_bytes,
            config.limits.tile_index_bytes(),
        )?;
        for (idx, assoc) in metadata.associated.iter().enumerate() {
            associated_index.insert(assoc.name.clone(), idx);
        }
        let reader = SvcacheReader {
            path: path.to_path_buf(),
            file: PositionedFile::new(file),
            payload_start,
            metadata,
            dataset,
            associated_index,
            encoded_unit_bytes: config.limits.encoded_unit_bytes(),
        };
        Ok(Box::new(reader))
    }
}

impl SlideReader for SvcacheReader {
    fn dataset(&self) -> &Dataset {
        &self.dataset
    }

    fn read_tile_cpu(&self, req: &TileRequest) -> Result<CpuTile, WsiError> {
        let tile = self.tile_meta(req)?;
        self.read_tile_meta(tile)
    }

    fn read_associated(&self, name: &str) -> Result<CpuTile, WsiError> {
        self.read_tile_meta(self.associated_tile(name)?)
    }
}

impl ManagedSlideReader for SvcacheReader {
    fn tile_encoded_upper_bound(&self, req: &TileRequest) -> Result<u64, WsiError> {
        Ok(self.tile_meta(req)?.payload_len)
    }

    fn tile_batch_encoded_upper_bound(&self, reqs: &[TileRequest]) -> Result<u64, WsiError> {
        reqs.iter().try_fold(0_u64, |total, req| {
            total
                .checked_add(self.tile_meta(req)?.payload_len)
                .ok_or(WsiError::ResourceLimit {
                    resource: "per-operation transient work",
                    requested: u64::MAX,
                    limit: self.encoded_unit_bytes,
                })
        })
    }

    fn display_tile_encoded_upper_bound(&self, _req: &TileViewRequest) -> Result<u64, WsiError> {
        Ok(self.encoded_unit_bytes)
    }

    fn associated_encoded_upper_bound(&self, name: &str) -> Result<u64, WsiError> {
        Ok(self.associated_tile(name)?.payload_len)
    }

    fn region_fastpath_encoded_upper_bound(&self, _req: &RegionRequest) -> Result<u64, WsiError> {
        Ok(self.encoded_unit_bytes)
    }
}

impl SvcacheReader {
    fn tile_meta(&self, req: &TileRequest) -> Result<&TileMeta, WsiError> {
        let (level, idx) = self.metadata.tile_slot(req)?;
        level
            .tile_meta_for_index(idx)
            .ok_or_else(|| WsiError::tile_read(req, ".svcache tile not populated"))
    }

    fn associated_tile(&self, name: &str) -> Result<&TileMeta, WsiError> {
        let idx = self
            .associated_index
            .get(name)
            .copied()
            .ok_or_else(|| WsiError::AssociatedImageNotFound(name.into()))?;
        Ok(&self.metadata.associated[idx].tile)
    }

    fn read_tile_meta(&self, tile: &TileMeta) -> Result<CpuTile, WsiError> {
        let payload_len = usize::try_from(tile.payload_len).map_err(|_| {
            invalid_svcache(&self.path, "svcache tile payload length is not addressable")
        })?;
        let mut encoded = vec![0_u8; payload_len];
        {
            let offset = self
                .payload_start
                .checked_add(tile.payload_offset)
                .ok_or_else(|| {
                    invalid_svcache(&self.path, "svcache tile payload offset overflow")
                })?;
            self.file
                .read_exact_at(&mut encoded, offset)
                .map_err(|source| WsiError::io_with_path(&self.path, source))?;
        }
        if payload_sha256(&encoded) != tile.sha256 {
            return Err(invalid_svcache(
                &self.path,
                "svcache tile checksum mismatch",
            ));
        }
        let decoded = match tile.codec {
            PayloadCodec::Zstd => {
                crate::core::compression::decode_zstd_bounded(&encoded, tile.decoded_len).map_err(
                    |err| WsiError::Codec {
                        codec: "svcache-zstd",
                        source: Box::new(err),
                    },
                )?
            }
        };
        CpuTile::from_u8_interleaved(
            tile.width,
            tile.height,
            tile.channels,
            tile.color_space.into(),
            decoded,
        )
    }
}
