//! Coalesce active region misses without retaining another decoded-tile cache.
use super::{CacheKey, CpuTile, TileCache};
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::ThreadId;
use std::time::Duration;

pub(crate) struct TileFlights<K: Hash + Eq = CacheKey> {
    entries: Mutex<HashMap<K, Weak<TileFlight>>>,
    limit: usize,
}

impl<K: Hash + Eq> TileFlights<K> {
    pub(crate) fn new(cache_bytes: u64) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            // Bounds records for arbitrarily large batches. Disabled caches get zero
            // and skip coalescing.
            limit: (cache_bytes / 128).min(128) as usize,
        }
    }
}

pub(crate) enum TileClaim<'a, K: Hash + Eq = CacheKey> {
    Ready(Arc<CpuTile>),
    Producer(TileProducer<'a, K>),
    Waiter(Arc<TileFlight>),
    Uncoalesced,
}

impl<K: Hash + Eq> TileClaim<'_, K> {
    /// Whether the decode already falls to the caller. A batch must complete
    /// these claims before it settles the rest: settling a waiter blocks, and
    /// its producer may be waiting for this batch.
    pub(crate) fn needs_decode(&self) -> bool {
        matches!(self, Self::Producer(_) | Self::Uncoalesced)
    }

    /// Settles the claim without decoding when its tile is cached or another
    /// reader produces it. `Err` hands the claim back: the caller decodes the
    /// tile and passes it to [`Self::complete`].
    pub(crate) fn settle(self) -> Result<Arc<CpuTile>, Self> {
        match self {
            Self::Ready(tile) => Ok(tile),
            // A producer that failed publishes nothing. Its waiters decode for
            // themselves, so each reports its own error.
            Self::Waiter(flight) => flight.wait().ok_or(Self::Uncoalesced),
            claim => Err(claim),
        }
    }

    /// Publishes `tile` to waiters. Only a producer's claim has any.
    pub(crate) fn complete(self, tile: &Arc<CpuTile>) {
        if let Self::Producer(producer) = self {
            producer.complete(tile.clone());
        }
    }
}

pub(crate) struct TileFlight {
    owner: ThreadId,
    result: Mutex<(bool, Option<Arc<CpuTile>>)>,
    ready: Condvar,
}

impl TileFlight {
    pub(crate) fn wait(&self) -> Option<Arc<CpuTile>> {
        let mut result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        while !result.0 {
            result = self.ready.wait(result).unwrap_or_else(|e| e.into_inner());
        }
        result.1.clone()
    }

    pub(crate) fn wait_with_control(
        &self,
        control: Option<&crate::ReadControl>,
    ) -> Result<Option<Arc<CpuTile>>, crate::WsiError> {
        let Some(control) = control else {
            return Ok(self.wait());
        };
        let mut result = self.result.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            control.check_cancelled()?;
            if result.0 {
                return Ok(result.1.clone());
            }
            let waited = self.ready.wait_timeout(result, Duration::from_millis(10));
            result = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

pub(crate) struct TileProducer<'a, K: Hash + Eq = CacheKey> {
    flights: &'a TileFlights<K>,
    key: K,
    flight: Arc<TileFlight>,
}

impl<K: Hash + Eq> TileProducer<'_, K> {
    pub(crate) fn complete(self, tile: Arc<CpuTile>) {
        self.flight
            .result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1 = Some(tile);
    }
}

impl<K: Hash + Eq> Drop for TileProducer<'_, K> {
    fn drop(&mut self) {
        // Also releases waiters when a read fails or unwinds.
        self.flight
            .result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0 = true;
        self.flights
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
        self.flight.ready.notify_all();
    }
}

impl TileCache {
    pub(crate) fn claim_miss(&self, key: &CacheKey) -> TileClaim<'_> {
        self.flights
            .claim_miss(key, || self.state().lru.get(key).cloned())
    }
}

impl<K: Hash + Eq + Clone> TileFlights<K> {
    pub(crate) fn claim_miss(
        &self,
        key: &K,
        cached: impl FnOnce() -> Option<Arc<CpuTile>>,
    ) -> TileClaim<'_, K> {
        // Never block a decode-pool worker waiting for work queued to its own
        // pool. NDPI's existing source-strip coalescing remains independent.
        if self.limit == 0 || rayon::current_thread_index().is_some() {
            return TileClaim::Uncoalesced;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // The initial cache lookup may have raced a completed producer.
        if let Some(tile) = cached() {
            return TileClaim::Ready(tile);
        }
        let owner = std::thread::current().id();
        if let Some(flight) = entries.get(key).and_then(Weak::upgrade) {
            return if flight.owner == owner {
                TileClaim::Uncoalesced
            } else {
                TileClaim::Waiter(flight)
            };
        }
        if entries.len() >= self.limit {
            return TileClaim::Uncoalesced;
        }
        let flight = Arc::new(TileFlight {
            owner,
            result: Mutex::new((false, None)),
            ready: Condvar::new(),
        });
        entries.insert(key.clone(), Arc::downgrade(&flight));
        TileClaim::Producer(TileProducer {
            flights: self,
            key: key.clone(),
            flight,
        })
    }
}

#[cfg(test)]
mod tests;
