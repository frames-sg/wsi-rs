use std::path::Path;

use crate::core::limits::ensure_within;
use crate::error::WsiError;

use super::model::DicomFragmentRef;

/// Call before reserving, copying or decoding any payload bytes.
pub(in super::super) fn preflight_compressed_frame(
    path: &Path,
    fragments: &[DicomFragmentRef],
) -> Result<usize, WsiError> {
    preflight_compressed_frame_with_limit(
        path,
        fragments,
        crate::core::limits::MAX_COMPRESSED_INPUT_BYTES,
    )
}

pub(in super::super) fn preflight_compressed_frame_with_limit(
    path: &Path,
    fragments: &[DicomFragmentRef],
    limit: u64,
) -> Result<usize, WsiError> {
    if fragments.is_empty() {
        return Err(WsiError::invalid_slide(
            path,
            "compressed DICOM frame has no fragments",
        ));
    }
    for fragment in fragments {
        let expected_payload_offset = fragment
            .item_offset
            .checked_add(8)
            .ok_or_else(|| WsiError::invalid_slide(path, "DICOM fragment Item offset overflow"))?;
        if expected_payload_offset != fragment.payload_offset {
            return Err(WsiError::invalid_slide(
                path,
                "DICOM fragment payload offset does not follow its Item header",
            ));
        }
        fragment.payload_end().ok_or_else(|| {
            WsiError::invalid_slide(path, "DICOM fragment payload offset overflow")
        })?;
    }
    let mut total = 0u64;
    for fragment in fragments {
        total = total.checked_add(u64::from(fragment.len)).ok_or_else(|| {
            WsiError::invalid_slide(path, "DICOM compressed frame length overflow")
        })?;
        ensure_within("compressed DICOM frame", total, limit)?;
    }
    usize::try_from(total)
        .map_err(|_| WsiError::invalid_slide(path, "DICOM compressed frame is not addressable"))
}
