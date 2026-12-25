//! Per-slide decoded caches shared by several format readers.

use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::core::cache::{PrivateCache, PrivateCacheCapacity, TileClaim, TileFlights};
use crate::core::test_hooks::SourceProbe;
use crate::core::types::CpuTile;

/// Decoded source blocks, such as MIRAX images and CZI subblocks, that
/// several output tiles are cut from. With capacity, concurrent misses decode
/// a block once.
pub(crate) struct SourceBlockCache<K: Hash + Eq> {
    blocks: Mutex<PrivateCache<K, Arc<CpuTile>>>,
    flights: TileFlights<K>,
}

impl<K: Hash + Eq + Clone> SourceBlockCache<K> {
    pub(crate) fn new(capacity: PrivateCacheCapacity) -> Self {
        let blocks = PrivateCache::new(capacity);
        Self {
            flights: TileFlights::new(blocks.capacity_bytes()),
            blocks: Mutex::new(blocks),
        }
    }

    pub(crate) fn claim(&self, key: &K, probe: &SourceProbe) -> TileClaim<'_, K> {
        let cached = || self.lock_blocks().get(key).cloned();
        if let Some(block) = cached() {
            return TileClaim::Ready(block);
        }
        probe.wait_before_miss();
        self.flights.claim_miss(key, cached)
    }

    /// `claim` must be the one [`TileClaim::settle`] handed back.
    pub(crate) fn publish(&self, key: K, block: CpuTile, claim: TileClaim<'_, K>) -> Arc<CpuTile> {
        let block = Arc::new(block);
        let retained_bytes = u64::try_from(block.data.byte_size()).unwrap_or(u64::MAX);
        self.lock_blocks().put(key, block.clone(), retained_bytes);
        claim.complete(&block);
        block
    }

    fn lock_blocks(&self) -> MutexGuard<'_, PrivateCache<K, Arc<CpuTile>>> {
        self.blocks
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

pub(crate) struct AssociatedImageCache {
    images: Mutex<PrivateCache<String, CpuTile>>,
}

impl AssociatedImageCache {
    pub(crate) fn new(capacity: PrivateCacheCapacity) -> Self {
        Self {
            images: Mutex::new(PrivateCache::new(capacity)),
        }
    }

    pub(crate) fn get(&self, name: &str) -> Option<CpuTile> {
        self.lock_images().get(name).cloned()
    }

    pub(crate) fn insert(&self, name: &str, image: CpuTile) -> CpuTile {
        let retained_bytes = u64::try_from(image.data.byte_size()).unwrap_or(u64::MAX);
        self.lock_images()
            .put(name.to_string(), image.clone(), retained_bytes);
        image
    }

    fn lock_images(&self) -> MutexGuard<'_, PrivateCache<String, CpuTile>> {
        self.images
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

#[cfg(test)]
mod tests;
