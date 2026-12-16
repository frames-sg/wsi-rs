use std::sync::LockResult;
use std::time::Duration;

use super::*;
use crate::core::cache::CacheConfig;
use crate::core::types::ColorSpace;

impl<K: Hash + Eq> SourceBlockCache<K> {
    /// The block cache's lock, for tests that poison it or inspect it.
    pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, PrivateCache<K, Arc<CpuTile>>>> {
        self.blocks.lock()
    }
}

impl AssociatedImageCache {
    /// The image cache's lock, for tests that poison it or inspect it.
    pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, PrivateCache<String, CpuTile>>> {
        self.images.lock()
    }
}

fn capacity(config: CacheConfig) -> PrivateCacheCapacity {
    config.private_cache_budget(1).allocate_share()
}

fn pixel(value: u8) -> CpuTile {
    CpuTile::from_u8_interleaved(1, 1, 3, ColorSpace::Rgb, vec![value; 3]).unwrap()
}

#[test]
fn a_published_block_settles_later_claims_from_the_cache() {
    let cache = SourceBlockCache::new(capacity(CacheConfig::default()));
    let probe = SourceProbe::default();

    let claim = cache.claim(&7_u32, &probe);
    assert!(matches!(claim, TileClaim::Producer(_)));
    let Err(claim) = claim.settle() else {
        panic!("a cold block has to be decoded");
    };
    let published = cache.publish(7, pixel(9), claim);
    assert_eq!(published.as_u8(), Some(&[9, 9, 9][..]));

    let claim = cache.claim(&7, &probe);
    assert!(matches!(claim, TileClaim::Ready(_)));
    let Ok(settled) = claim.settle() else {
        panic!("a cached block needs no decode");
    };
    assert!(Arc::ptr_eq(&settled, &published));
    assert_eq!(cache.lock().unwrap().len(), 1);
}

#[test]
fn a_cache_without_capacity_decodes_every_claim() {
    let cache = SourceBlockCache::new(capacity(CacheConfig::default().with_shared_tile_bytes(0)));
    let probe = SourceProbe::default();
    for value in [1, 2] {
        let claim = cache.claim(&7_u32, &probe);
        assert!(matches!(claim, TileClaim::Uncoalesced));
        let Err(claim) = claim.settle() else {
            panic!("nothing is cached");
        };
        let published = cache.publish(7, pixel(value), claim);
        assert_eq!(published.as_u8(), Some(&[value; 3][..]));
    }
    assert_eq!(cache.lock().unwrap().len(), 0);
}

#[test]
fn waiters_take_the_published_block_and_decode_after_a_failed_producer() {
    let cache = SourceBlockCache::new(capacity(CacheConfig::default()));
    let probe = SourceProbe::default();
    for (key, publish) in [(1_u32, true), (2, false)] {
        let claim = cache.claim(&key, &probe);
        assert!(matches!(claim, TileClaim::Producer(_)));
        std::thread::scope(|scope| {
            let (waiting, started) = std::sync::mpsc::channel();
            let (cache, probe) = (&cache, &probe);
            let waiter = scope.spawn(move || {
                let claim = cache.claim(&key, probe);
                assert!(matches!(claim, TileClaim::Waiter(_)));
                waiting.send(()).unwrap();
                match claim.settle() {
                    Ok(block) => block.as_u8().map(<[u8]>::to_vec),
                    Err(claim) => {
                        assert!(matches!(claim, TileClaim::Uncoalesced));
                        None
                    }
                }
            });
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            if publish {
                cache.publish(key, pixel(5), claim);
            } else {
                drop(claim);
            }
            assert_eq!(waiter.join().unwrap(), publish.then(|| vec![5; 3]));
        });
    }
}

#[test]
fn associated_images_are_returned_and_kept_within_capacity() {
    let cache = AssociatedImageCache::new(capacity(CacheConfig::default()));
    assert!(cache.get("label").is_none());
    assert_eq!(cache.insert("label", pixel(3)).as_u8(), Some(&[3; 3][..]));
    assert_eq!(cache.get("label").unwrap().as_u8(), Some(&[3; 3][..]));
    assert!(cache.get("macro").is_none());

    let disabled =
        AssociatedImageCache::new(capacity(CacheConfig::default().with_shared_tile_bytes(0)));
    assert_eq!(
        disabled.insert("label", pixel(4)).as_u8(),
        Some(&[4; 3][..])
    );
    assert!(disabled.get("label").is_none());
}
