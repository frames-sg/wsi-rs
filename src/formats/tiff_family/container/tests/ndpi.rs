use super::*;

#[test]
fn ndpi_fixup_low_offset_unchanged() {
    let result = fix_offset_ndpi(1000, 500);
    assert_eq!(result, 500);
}

#[test]
fn ndpi_fixup_high_diroff_reconstructs() {
    let diroff: u64 = 5 * 1024 * 1024 * 1024; // 5 GB
    let real_offset: u64 = 4 * 1024 * 1024 * 1024 + 500_000_000; // 4.5 GB
    let stored_offset = real_offset & u64::from(u32::MAX); // low 32 bits
    let result = fix_offset_ndpi(diroff, stored_offset);
    assert_eq!(result, real_offset);
}

#[test]
fn ndpi_fixup_result_below_diroff() {
    let diroff: u64 = 6 * 1024 * 1024 * 1024;
    let stored_offset: u64 = 100;
    let result = fix_offset_ndpi(diroff, stored_offset);
    assert!(result <= diroff, "result {} > diroff {}", result, diroff);
}

#[test]
fn ndpi_fixup_zero_diroff() {
    // The 4 GiB step back saturates at 0.
    let result = fix_offset_ndpi(0, 12345);
    assert_eq!(result, 0);
}

#[test]
fn ndpi_high_word_extends_a_byte_count_that_fits_the_file() {
    // Level 0 of the OpenSlide test slide Hamamatsu-1.ndpi: a 4.8 GB strip.
    let file_len = 6_901_027_524;
    assert_eq!(
        ndpi_extended_byte_count(506_102_801, 1, file_len),
        Some(4_801_070_097)
    );
    assert_eq!(ndpi_extended_byte_count(506_102_801, 0, file_len), None);
    assert_eq!(ndpi_extended_byte_count(506_102_801, 2, file_len), None);
    assert_eq!(ndpi_extended_byte_count(1000, 1, 4096), None);
}

#[test]
fn ndpi_high_words_follow_the_next_directory_pointer() {
    assert_eq!(
        ndpi_value_high_word_offset(4_806_040_202, 40, 22),
        Some(4_806_040_202 + 2 + 480 + 8 + 88)
    );
    assert_eq!(ndpi_value_high_word_offset(u64::MAX - 4, 1, 0), None);
    assert_eq!(ndpi_value_high_word_offset(0, u64::MAX, 0), None);
}

/// `trailing` follows the 8-byte next pointer, where NDPI keeps one high word per entry.
fn tiff_with_strip_byte_count(low: u32, other_tag: u16, trailing: &[u32]) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"II");
    write_u16(&mut data, Endian::Little, 42);
    write_u32(&mut data, Endian::Little, 8);
    write_u16(&mut data, Endian::Little, 2);
    for (tag, value) in [(tags::STRIP_BYTE_COUNTS, low), (other_tag, 1)] {
        write_u16(&mut data, Endian::Little, tag);
        write_u16(&mut data, Endian::Little, 4); // LONG
        write_u32(&mut data, Endian::Little, 1);
        write_u32(&mut data, Endian::Little, value);
    }
    write_u64(&mut data, Endian::Little, 0);
    for &word in trailing {
        write_u32(&mut data, Endian::Little, word);
    }
    data
}

fn strip_byte_count(file: &tempfile::NamedTempFile) -> u64 {
    let container = TiffContainer::open(file.path()).expect("open TIFF");
    container
        .get_u64(container.top_ifds()[0], tags::STRIP_BYTE_COUNTS)
        .expect("strip byte count")
}

/// Tests that need a file larger than 4 GiB run only on Unix, where sparse files make
/// the extension free.
#[cfg(unix)]
fn extend_sparse(file: &tempfile::NamedTempFile, len: u64) {
    file.as_file().set_len(len).unwrap();
}

#[cfg(unix)]
#[test]
fn an_ndpi_strip_longer_than_4_gib_reads_its_whole_byte_count() {
    let file = write_tiff_tempfile(&tiff_with_strip_byte_count(
        1000,
        tags::NDPI_MARKER,
        &[1, 0],
    ));
    extend_sparse(&file, (1 << 32) + 8192);

    assert_eq!(strip_byte_count(&file), (1 << 32) + 1000);
}

#[cfg(unix)]
#[test]
fn only_ndpi_directories_carry_high_words() {
    let file = write_tiff_tempfile(&tiff_with_strip_byte_count(
        1000,
        tags::IMAGE_WIDTH,
        &[1, 0],
    ));
    extend_sparse(&file, (1 << 32) + 8192);

    assert_eq!(strip_byte_count(&file), 1000);
}

#[test]
fn an_ndpi_high_word_naming_more_than_the_file_holds_is_ignored() {
    let file = write_tiff_tempfile(&tiff_with_strip_byte_count(
        1000,
        tags::NDPI_MARKER,
        &[1, 0],
    ));

    assert_eq!(strip_byte_count(&file), 1000);
}

#[test]
fn an_ndpi_directory_that_ends_the_file_keeps_its_byte_count() {
    let file = write_tiff_tempfile(&tiff_with_strip_byte_count(1000, tags::NDPI_MARKER, &[]));

    assert_eq!(strip_byte_count(&file), 1000);
}

#[test]
#[ignore = "requires WSI_RS_NDPI_WRAPPED_FIXTURE; see cargo xtask conformance-test"]
fn opens_wrapped_first_ifd_ndpi_when_corpus_is_available() {
    let path = crate::test_support::required_fixture_path("WSI_RS_NDPI_WRAPPED_FIXTURE");

    let container = TiffContainer::open(&path).expect("open wrapped-offset NDPI");
    assert!(container.is_ndpi());
    assert!(!container.top_ifds().is_empty());
}
