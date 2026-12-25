use super::*;
use std::hash::Hash;

/// Default full-level decode share of the 32 MiB TIFF-private cache budget.
pub(super) const DEFAULT_FULL_DECODE_CACHE_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const FULL_DECODE_CACHE_BYTES_ENV: &str = "WSI_RS_FULL_DECODE_CACHE_BYTES";
/// Kept small for predictable RSS because large NDPI display traces are often
/// one-way walks through strip space. Raise `WSI_RS_NDPI_STRIP_CACHE_BYTES` for
/// repeated-region workloads.
pub(super) const DEFAULT_NDPI_STRIP_CACHE_BYTES: u64 = 1024 * 1024;
pub(super) const NDPI_STRIP_CACHE_BYTES_ENV: &str = "WSI_RS_NDPI_STRIP_CACHE_BYTES";
pub(super) const DEFAULT_NDPI_MCU_STARTS_CACHE_BYTES: u64 = 1024 * 1024;
/// Applies to each of the synthetic level and region caches, so it counts twice
/// in the 32 MiB default total.
pub(super) const DEFAULT_SYNTHETIC_LEVEL_CACHE_BYTES: u64 = 7 * 1024 * 1024;
pub(super) const SYNTHETIC_LEVEL_CACHE_BYTES_ENV: &str = "WSI_RS_SYNTHETIC_LEVEL_CACHE_BYTES";

/// IFD, strip offset and strip byte count.
type NdpiMcuStartsKey = (IfdId, u64, u64);

/// After validating both TIFF arrays, retain just the base to subtract from
/// each start (zero for strip-relative offsets).
pub(super) struct NdpiMcuStartsCache {
    entries: WeightedLru<NdpiMcuStartsKey, u64>,
}

impl NdpiMcuStartsCache {
    pub(super) fn new(max_bytes: u64) -> Self {
        Self {
            entries: WeightedLru::new(max_bytes),
        }
    }

    pub(super) fn get(&mut self, key: &NdpiMcuStartsKey) -> Option<u64> {
        self.entries.get(key).copied()
    }

    pub(super) fn put(&mut self, key: NdpiMcuStartsKey, base: u64) {
        // Charge the key, value, and LRU bookkeeping.
        self.entries.put(key, base, 128);
    }
}

pub(super) struct NdpiJpegTilePayload {
    pub(super) jpeg: Vec<u8>,
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(super) struct ByteSizedTileCache<K: Eq + Hash> {
    entries: WeightedLru<K, Arc<CpuTile>>,
}

impl<K> ByteSizedTileCache<K>
where
    K: Eq + Hash,
{
    pub(super) fn new(max_bytes: u64) -> Self {
        Self {
            entries: WeightedLru::new(max_bytes),
        }
    }

    pub(super) fn get(&mut self, key: &K) -> Option<Arc<CpuTile>> {
        self.entries.get(key).cloned()
    }

    pub(super) fn put(&mut self, key: K, data: Arc<CpuTile>) {
        let byte_size = data.data.byte_size() as u64;
        self.entries.put(key, data, byte_size);
    }

    pub(super) fn max_bytes(&self) -> u64 {
        self.entries.capacity_bytes()
    }
}

#[derive(Clone, Debug, Default)]
struct DecodeFlight {
    waiters: usize,
    result: Option<Result<Arc<CpuTile>, String>>,
}

/// Coalesces concurrent misses for one key and runs the loader with neither
/// mutex held. Failures reach current waiters but are not cached, so later
/// requests retry.
pub(super) struct SingleFlightTileCache<K>
where
    K: Eq + Hash,
{
    cache: Mutex<ByteSizedTileCache<K>>,
    flights: Mutex<HashMap<K, DecodeFlight>>,
    ready: Condvar,
}

impl<K> SingleFlightTileCache<K>
where
    K: Clone + Eq + Hash,
{
    pub(super) fn new(max_bytes: u64) -> Self {
        Self {
            cache: Mutex::new(ByteSizedTileCache::new(max_bytes)),
            flights: Mutex::new(HashMap::new()),
            ready: Condvar::new(),
        }
    }

    pub(super) fn get(&self, key: &K) -> Option<Arc<CpuTile>> {
        self.cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(key)
    }

    pub(super) fn put(&self, key: K, value: Arc<CpuTile>) {
        self.cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .put(key, value);
    }

    pub(super) fn max_bytes(&self) -> u64 {
        self.cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .max_bytes()
    }

    pub(super) fn get_or_try_insert_with<F>(&self, key: K, load: F) -> Result<Arc<CpuTile>, String>
    where
        F: FnOnce() -> Result<Arc<CpuTile>, String>,
    {
        self.get_or_try_insert_with_error(key, load, std::convert::identity)
    }

    pub(super) fn get_or_try_insert_with_error<E, F, M>(
        &self,
        key: K,
        load: F,
        map_shared_error: M,
    ) -> Result<Arc<CpuTile>, E>
    where
        E: ToString,
        F: FnOnce() -> Result<Arc<CpuTile>, E>,
        M: Fn(String) -> E,
    {
        if let Some(value) = self.get(&key) {
            return Ok(value);
        }

        let mut flights = self.flights.lock().unwrap_or_else(|err| err.into_inner());
        let mut registered_waiter = false;
        loop {
            match flights.get_mut(&key) {
                Some(flight) => {
                    if !registered_waiter {
                        flight.waiters += 1;
                        registered_waiter = true;
                    }
                    if let Some(result) = flight.result.clone() {
                        flight.waiters -= 1;
                        if flight.waiters == 0 {
                            flights.remove(&key);
                        }
                        return result.map_err(&map_shared_error);
                    }
                    flights = self
                        .ready
                        .wait(flights)
                        .unwrap_or_else(|err| err.into_inner());
                }
                None if registered_waiter => {
                    return Err(map_shared_error(
                        "single-flight producer ended without a result".into(),
                    ));
                }
                None => {
                    // A producer may have populated the cache after our first
                    // lookup but before we acquired the flight lock.
                    if let Some(value) = self.get(&key) {
                        return Ok(value);
                    }
                    flights.insert(key.clone(), DecodeFlight::default());
                    break;
                }
            }
        }
        drop(flights);

        let mut cleanup = FlightCleanup {
            owner: self,
            key: Some(key.clone()),
        };
        let result = load();
        if let Ok(value) = &result {
            self.put(key.clone(), value.clone());
        }
        let shared_result = result.as_ref().map(Arc::clone).map_err(ToString::to_string);

        let mut flights = self.flights.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(flight) = flights.get_mut(&key) {
            flight.result = Some(shared_result);
            if flight.waiters == 0 {
                flights.remove(&key);
            }
        }
        cleanup.key = None;
        drop(flights);
        self.ready.notify_all();

        result
    }
}

struct FlightCleanup<'a, K>
where
    K: Eq + Hash,
{
    owner: &'a SingleFlightTileCache<K>,
    key: Option<K>,
}

impl<K> Drop for FlightCleanup<'_, K>
where
    K: Eq + Hash,
{
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        self.owner
            .flights
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&key);
        self.owner.ready.notify_all();
    }
}

pub(super) type FullDecodeCache = SingleFlightTileCache<FullDecodeKey>;

/// A decoded image shared by several logical tiles. It is a whole NDPI level that
/// restart intervals cannot serve, a stored TIFF tile cropped by Ventana
/// reduced-level subtiles, or a compressed strip of a generic stripped level.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum FullDecodeKey {
    Level(IfdId),
    StoredTile { ifd_id: IfdId, index: usize },
    Strip { ifd_id: IfdId, index: usize },
}
pub(super) type NdpiStripCache = SingleFlightTileCache<NdpiStripKey>;
pub(super) type SyntheticLevelCache = SingleFlightTileCache<TileSourceKey>;
pub(super) type SyntheticRegionCache = ByteSizedTileCache<TileSourceKey>;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct NdpiStripKey {
    pub(super) ifd_id: IfdId,
    pub(super) col: u32,
    pub(super) native_row: u32,
    /// 1 for full resolution; 2, 4, or 8 for a DCT-scaled decode of the same
    /// restart interval (OpenSlide's `scale_denom` levels).
    pub(super) scale_denom: u32,
}

#[cfg(test)]
#[path = "caches/tests/single_flight.rs"]
mod single_flight_tests;
