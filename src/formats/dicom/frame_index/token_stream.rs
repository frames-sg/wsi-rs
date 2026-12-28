use std::fs::File;
use std::path::Path;

use crate::core::read_control::check_cancelled_opt;
use crate::error::WsiError;

use super::model::DicomEncapsulatedFrames;
use super::offset_tables::build_encapsulated_frame_index;
use super::raw_little_endian::scan_pixel_items;
use crate::formats::dicom::preflight::{
    locate_pixel_data, preflight_file_meta, DicomPixelDataLocation,
};

pub(super) fn scan_encapsulated_frames_tokenized(
    file: &File,
    path: &Path,
    transfer_syntax_uid: &str,
    number_of_frames: u32,
    control: Option<&crate::ReadControl>,
) -> Result<DicomEncapsulatedFrames, WsiError> {
    check_cancelled_opt(control)?;
    let mut source = file;
    let actual_transfer_syntax = preflight_file_meta(&mut source, path)?;
    if actual_transfer_syntax != transfer_syntax_uid {
        return Err(WsiError::invalid_slide(
            path,
            format!(
                "DICOM transfer syntax changed from {transfer_syntax_uid} to {actual_transfer_syntax}"
            ),
        ));
    }
    let DicomPixelDataLocation::Encapsulated { value_offset } =
        locate_pixel_data(file, path, transfer_syntax_uid, control)?
    else {
        return Err(WsiError::invalid_slide(
            path,
            "missing encapsulated Pixel Data",
        ));
    };
    let file_len = file
        .metadata()
        .map_err(|source| WsiError::io_with_path(path, source))?
        .len();
    let (fragments, offset_table) = scan_pixel_items(
        &mut source,
        path,
        value_offset,
        file_len,
        Some(number_of_frames),
        control,
    )?;

    check_cancelled_opt(control)?;
    if offset_table.is_empty() {
        if let Some(frame_ranges) = super::j2k_frames::ranges(
            file,
            path,
            transfer_syntax_uid,
            &fragments,
            number_of_frames,
            control,
        )? {
            return Ok(DicomEncapsulatedFrames {
                fragments,
                frame_ranges,
            });
        }
    }
    build_encapsulated_frame_index(path, fragments, offset_table, number_of_frames)
}
