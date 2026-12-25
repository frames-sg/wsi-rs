use super::*;

fn make_sample_buffer(size: usize) -> CpuTile {
    CpuTile {
        width: 64,
        height: 64,
        channels: 3,
        color_space: ColorSpace::Rgb,
        layout: CpuTileLayout::Interleaved,
        data: CpuTileData::u8(vec![0u8; size]),
    }
}

#[test]
fn full_decode_cache_eviction() {
    let cache = FullDecodeCache::new(250);
    cache.put(
        FullDecodeKey::Level(IfdId(100)),
        Arc::new(make_sample_buffer(100)),
    );
    cache.put(
        FullDecodeKey::Level(IfdId(200)),
        Arc::new(make_sample_buffer(100)),
    );
    assert!(cache.get(&FullDecodeKey::Level(IfdId(100))).is_some());
    assert!(cache.get(&FullDecodeKey::Level(IfdId(200))).is_some());

    cache.put(
        FullDecodeKey::Level(IfdId(300)),
        Arc::new(make_sample_buffer(100)),
    );
    assert!(cache.get(&FullDecodeKey::Level(IfdId(100))).is_none());
    assert!(cache.get(&FullDecodeKey::Level(IfdId(200))).is_some());
    assert!(cache.get(&FullDecodeKey::Level(IfdId(300))).is_some());
}

#[test]
fn full_decode_cache_oversize_rejected() {
    let cache = FullDecodeCache::new(50);
    let buf = Arc::new(make_sample_buffer(100));
    cache.put(FullDecodeKey::Level(IfdId(1000)), buf);

    assert!(cache.get(&FullDecodeKey::Level(IfdId(1000))).is_none());
    assert_eq!(cache.current_bytes(), 0);
}

#[test]
fn full_decode_cache_replacement_updates_bytes() {
    let cache = FullDecodeCache::new(500);
    cache.put(
        FullDecodeKey::Level(IfdId(100)),
        Arc::new(make_sample_buffer(100)),
    );
    assert_eq!(cache.current_bytes(), 100);

    cache.put(
        FullDecodeKey::Level(IfdId(100)),
        Arc::new(make_sample_buffer(200)),
    );
    assert_eq!(cache.current_bytes(), 200);

    assert!(cache.get(&FullDecodeKey::Level(IfdId(100))).is_some());
}

#[test]
fn synthetic_level_cache_default_budget_holds_common_tail_overview_level() {
    let cache = SyntheticLevelCache::new(DEFAULT_SYNTHETIC_LEVEL_CACHE_BYTES);
    let common_tail_level_bytes = 1674_u64 * 1100 * 3;

    assert!(
        cache.max_bytes() >= common_tail_level_bytes,
        "default synthetic cache should hold a common NDPI tail overview level"
    );
}

#[test]
fn tiff_private_cache_defaults_sum_to_thirty_two_mib() {
    for uses_ndpi_caches in [false, true] {
        let (full, strips, mcu, synthetic) = super::super::reader::private_cache_budgets(
            crate::CacheConfig::deterministic(),
            uses_ndpi_caches,
        );

        assert_eq!(full + strips + mcu + synthetic * 2, 32 * 1024 * 1024);
    }
}

#[test]
fn configured_private_budgets_stay_within_the_aggregate_and_skip_unused_ndpi_caches() {
    let config = crate::CacheConfig::deterministic().with_shared_tile_bytes(32 * 1024 * 1024);
    let aggregate = config.private_cache_budget_bytes();

    let ndpi = super::super::reader::private_cache_budgets(config, true);
    assert!(ndpi.0 + ndpi.1 + ndpi.2 + ndpi.3 * 2 <= aggregate);
    assert!(ndpi.1 > 0 && ndpi.2 > 0 && ndpi.3 > 0);

    let other = super::super::reader::private_cache_budgets(config, false);
    assert_eq!(other, (aggregate, 0, 0, 0));
}

#[test]
fn private_cache_environment_shares_are_clamped_to_the_aggregate() {
    let [full, strips, mcu, synthetic] =
        super::super::reader::clamp_private_cache_budgets(1_000, [10_000; 4]);

    assert!(full + strips + mcu + synthetic * 2 <= 1_000);
    assert!(full > 0 && strips > 0 && mcu > 0 && synthetic > 0);
}

#[test]
fn ndpi_relative_index_markers_share_the_existing_byte_bound_and_evict() {
    let relative = (IfdId(1), 8, 100);
    let normalized = (IfdId(2), 108, 100);
    for budget in [0, 1, 127, 128, 200] {
        let mut cache = NdpiMcuStartsCache::new(budget);
        cache.put(relative, 0);
        assert_eq!(cache.get(&relative).is_some(), budget >= 128);
        cache.put(normalized, 108);
        assert!(cache.current_bytes() <= budget);
        assert!(cache.get(&relative).is_none(), "disabled or evicted marker");
        assert_eq!(cache.get(&normalized).is_some(), budget >= 128);
        cache.put(relative, 0);
        assert_eq!(cache.get(&relative).is_some(), budget >= 128);
        assert!(cache.current_bytes() <= budget);
    }
}
