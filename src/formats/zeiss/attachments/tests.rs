use super::*;

#[test]
fn embedded_czi_accepts_jpeg_and_jpegxr_and_rejects_other_compression() {
    assert!(ensure_supported_embedded_czi([
        CziCompressionMode::UnCompressed,
        CziCompressionMode::Jpg,
        CziCompressionMode::JpgXr,
    ])
    .is_ok());
    let error = ensure_supported_embedded_czi([CziCompressionMode::Zstd0])
        .expect_err("unsupported embedded CZI compression must not reach dependency decode");
    assert!(error.to_string().contains("associated-image compression"));
}

#[test]
fn embedded_czi_rejects_oversized_plane_before_dependency_allocation() {
    assert!(ensure_embedded_czi_plane_budget((512, 512), 4).is_ok());
    let error = ensure_embedded_czi_plane_budget((32_768, 32_768), 1)
        .expect_err("oversized embedded plane must be rejected before allocation");
    assert!(error.to_string().contains("embedded CZI plane"));
}

#[test]
fn attachment_prefix_read_reports_offset_open_and_truncation_failures() {
    fn attachment(file_position: u64) -> AttachmentInfo {
        AttachmentInfo {
            index: 0,
            file_position,
            content_file_type: "JPG".into(),
            name: "Label".into(),
            data_size: 1,
        }
    }

    let overflow = read_attachment_prefix(Path::new("unused.czi"), &attachment(u64::MAX), 1)
        .expect_err("overflowing attachment offset");
    assert!(overflow.to_string().contains("offset overflow"));

    let directory = tempfile::tempdir().expect("attachment prefix directory");
    let missing = directory.path().join("missing.czi");
    assert!(matches!(
        read_attachment_prefix(&missing, &attachment(0), 1),
        Err(WsiError::IoWithPath { path, .. }) if path == missing
    ));

    assert!(matches!(
        read_attachment_prefix(directory.path(), &attachment(0), 1),
        Err(WsiError::IoWithPath { path, .. }) if path == directory.path()
    ));

    let truncated = directory.path().join("truncated.czi");
    std::fs::write(&truncated, []).expect("write truncated attachment fixture");
    assert!(matches!(
        read_attachment_prefix(&truncated, &attachment(0), 1),
        Err(WsiError::IoWithPath { path, .. }) if path == truncated
    ));
}

fn ensure_embedded_czi_plane_budget(
    dimensions: (i32, i32),
    bytes_per_pixel: usize,
) -> Result<(), WsiError> {
    ensure_embedded_czi_plane_budget_with_limit(
        dimensions,
        bytes_per_pixel,
        MAX_DECODED_IMAGE_BYTES,
    )
}
