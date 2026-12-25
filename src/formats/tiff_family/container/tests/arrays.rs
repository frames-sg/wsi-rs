use super::*;

#[test]
fn get_u64_array_from_long() {
    let mut ool = Vec::new();
    ool.extend_from_slice(&100u32.to_le_bytes());
    ool.extend_from_slice(&200u32.to_le_bytes());

    let entries = vec![SyntheticEntry {
        tag: tags::TILE_OFFSETS,
        tiff_type: 4, // LONG
        count: 2,
        inline_data: None,
        out_of_line_data: Some(ool),
    }];
    let data = make_classic_tiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    let ifd_id = container.top_ifds()[0];
    let arr = container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap();
    assert_eq!(arr, &[100, 200]);
}

#[test]
fn get_u64_array_from_long8() {
    let mut ool = Vec::new();
    ool.extend_from_slice(&5_000_000_000u64.to_le_bytes());
    ool.extend_from_slice(&6_000_000_000u64.to_le_bytes());

    let entries = vec![SyntheticEntry {
        tag: tags::TILE_OFFSETS,
        tiff_type: 16, // LONG8
        count: 2,
        inline_data: None,
        out_of_line_data: Some(ool),
    }];
    let data = make_bigtiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    let ifd_id = container.top_ifds()[0];
    let arr = container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap();
    assert_eq!(arr, &[5_000_000_000, 6_000_000_000]);
}

#[test]
fn get_u64_array_cached_pointer_equality() {
    let mut ool = Vec::new();
    ool.extend_from_slice(&100u32.to_le_bytes());
    ool.extend_from_slice(&200u32.to_le_bytes());

    let entries = vec![SyntheticEntry {
        tag: tags::TILE_OFFSETS,
        tiff_type: 4,
        count: 2,
        inline_data: None,
        out_of_line_data: Some(ool),
    }];
    let data = make_classic_tiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    let ifd_id = container.top_ifds()[0];

    let arr1 = container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap();
    let arr2 = container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap();
    assert_eq!(arr1.as_ptr(), arr2.as_ptr());
}

#[test]
fn get_u64_array_accepts_ifd_offset_types() {
    let mut ifd8 = Vec::new();
    ifd8.extend_from_slice(&5_000_000_000u64.to_le_bytes());
    ifd8.extend_from_slice(&6_000_000_000u64.to_le_bytes());
    let bigtiff = make_bigtiff_single(
        Endian::Little,
        &[SyntheticEntry {
            tag: tags::TILE_OFFSETS,
            tiff_type: 18, // IFD8
            count: 2,
            inline_data: None,
            out_of_line_data: Some(ifd8),
        }],
    );
    let classic = make_classic_tiff_single(
        Endian::Little,
        &[SyntheticEntry {
            tag: tags::TILE_OFFSETS,
            tiff_type: 13, // IFD
            count: 1,
            inline_data: Some(300u32.to_le_bytes().to_vec()),
            out_of_line_data: None,
        }],
    );

    for (data, expected) in [
        (bigtiff, vec![5_000_000_000, 6_000_000_000]),
        (classic, vec![300]),
    ] {
        let tmp = write_tiff_tempfile(&data);
        let container = TiffContainer::open(tmp.path()).unwrap();
        let ifd_id = container.top_ifds()[0];
        assert_eq!(
            container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap(),
            expected.as_slice()
        );
    }
}

#[test]
fn get_u64_array_reads_big_endian_out_of_line_values() {
    let mut longs = Vec::new();
    longs.extend_from_slice(&100u32.to_be_bytes());
    longs.extend_from_slice(&0x0102_0304u32.to_be_bytes());
    let classic = make_classic_tiff_single(
        Endian::Big,
        &[SyntheticEntry {
            tag: tags::TILE_OFFSETS,
            tiff_type: 4, // LONG
            count: 2,
            inline_data: None,
            out_of_line_data: Some(longs),
        }],
    );
    let mut long8s = Vec::new();
    long8s.extend_from_slice(&5_000_000_000u64.to_be_bytes());
    long8s.extend_from_slice(&6_000_000_000u64.to_be_bytes());
    let bigtiff = make_bigtiff_single(
        Endian::Big,
        &[SyntheticEntry {
            tag: tags::TILE_OFFSETS,
            tiff_type: 16, // LONG8
            count: 2,
            inline_data: None,
            out_of_line_data: Some(long8s),
        }],
    );

    for (data, expected) in [
        (classic, vec![100, 0x0102_0304]),
        (bigtiff, vec![5_000_000_000, 6_000_000_000]),
    ] {
        let tmp = write_tiff_tempfile(&data);
        let container = TiffContainer::open(tmp.path()).unwrap();
        let ifd_id = container.top_ifds()[0];
        assert_eq!(
            container.get_u64_array(ifd_id, tags::TILE_OFFSETS).unwrap(),
            expected.as_slice()
        );
    }
}

fn short_entry(tag: u16, values: &[u16]) -> SyntheticEntry {
    let data: Vec<u8> = values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let (inline_data, out_of_line_data) = if data.len() <= 4 {
        (Some(data), None)
    } else {
        (None, Some(data))
    };
    SyntheticEntry {
        tag,
        tiff_type: 3, // SHORT
        count: values.len() as u64,
        inline_data,
        out_of_line_data,
    }
}

fn open_single_ifd(entries: &[SyntheticEntry]) -> TiffContainer {
    let tmp = write_tiff_tempfile(&make_classic_tiff_single(Endian::Little, entries));
    TiffContainer::open(tmp.path()).unwrap()
}

#[test]
fn get_uniform_u64_reads_scalars_and_equal_arrays() {
    let byte_scalar = SyntheticEntry {
        tag: tags::BITS_PER_SAMPLE,
        tiff_type: 1, // BYTE
        count: 1,
        inline_data: Some(vec![8]),
        out_of_line_data: None,
    };
    for (entry, expected) in [
        (short_entry(tags::BITS_PER_SAMPLE, &[16]), 16),
        (short_entry(tags::BITS_PER_SAMPLE, &[16, 16]), 16),
        (short_entry(tags::BITS_PER_SAMPLE, &[16, 16, 16]), 16),
        (byte_scalar, 8),
    ] {
        let count = entry.count;
        let container = open_single_ifd(&[entry]);
        let ifd_id = container.top_ifds()[0];
        assert_eq!(
            container
                .get_uniform_u64(ifd_id, tags::BITS_PER_SAMPLE)
                .unwrap(),
            Some(expected),
            "count {count}"
        );
        assert_eq!(container.bits_per_sample(ifd_id).unwrap(), expected);
    }
}

#[test]
fn get_uniform_u64_separates_absent_tags_from_invalid_ones() {
    let container = open_single_ifd(&[short_entry(tags::SAMPLES_PER_PIXEL, &[3])]);
    let ifd_id = container.top_ifds()[0];
    assert_eq!(
        container
            .get_uniform_u64(ifd_id, tags::BITS_PER_SAMPLE)
            .unwrap(),
        None
    );
    assert_eq!(container.bits_per_sample(ifd_id).unwrap(), 8);
    assert_eq!(container.sample_format(ifd_id).unwrap(), 1);

    let over_count = vec![8; usize::from(u16::MAX) + 1];
    let ascii = SyntheticEntry {
        tag: tags::BITS_PER_SAMPLE,
        tiff_type: 2, // ASCII
        count: 2,
        inline_data: Some(b"8\0".to_vec()),
        out_of_line_data: None,
    };
    for (entry, name) in [
        (short_entry(tags::BITS_PER_SAMPLE, &[8, 16, 8]), "mixed"),
        (short_entry(tags::BITS_PER_SAMPLE, &[]), "empty"),
        (short_entry(tags::BITS_PER_SAMPLE, &over_count), "too long"),
        (ascii, "ASCII"),
    ] {
        let container = open_single_ifd(&[entry]);
        let ifd_id = container.top_ifds()[0];
        assert!(
            matches!(
                container.bits_per_sample(ifd_id),
                Err(TiffParseError::InvalidTag { .. })
            ),
            "{name} BitsPerSample must not read as absent"
        );
    }
}

#[test]
fn get_u64_array_type_mismatch() {
    let entries = vec![SyntheticEntry {
        tag: tags::IMAGE_DESCRIPTION,
        tiff_type: 2, // ASCII
        count: 4,
        inline_data: Some(b"foo\0".to_vec()),
        out_of_line_data: None,
    }];
    let data = make_classic_tiff_single(Endian::Little, &entries);
    let tmp = write_tiff_tempfile(&data);
    let container = TiffContainer::open(tmp.path()).unwrap();
    let ifd_id = container.top_ifds()[0];
    let result = container.get_u64_array(ifd_id, tags::IMAGE_DESCRIPTION);
    assert!(matches!(
        result.unwrap_err(),
        TiffParseError::InvalidTag { .. }
    ));
}
