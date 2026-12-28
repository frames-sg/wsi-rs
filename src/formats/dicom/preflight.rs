use std::io::BufReader;

use wsi_dicom_core::{
    read_file_meta, read_transfer_syntax, CharacterSet, Dataset as DicomDataset, Element, Encoding,
    Error, Event, Preamble, PrimitiveValue, Reader, Sequence as DataSequence, Tag, Value, Vr,
};

use super::*;
use crate::core::read_control::check_cancelled_opt;
use crate::core::registry::OpenBudget;
use crate::SlideLimits;

const MAX_METADATA_TOKENS: usize = 2_000_000;
const MAX_METADATA_SEQUENCE_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DicomPixelDataLocation {
    Native { value_offset: u64, value_len: u32 },
    Encapsulated { value_offset: u64 },
    Missing,
}

pub(super) struct OpenedDicomMetadata {
    pub(super) object: DicomDataset,
    pub(super) transfer_syntax_uid: String,
    pub(super) media_storage_sop_class_uid: String,
    pub(super) pixel_data: DicomPixelDataLocation,
    pub(super) source_identity: FileIdentity,
}

pub(super) fn open_metadata_object_until_with_budget(
    path: &Path,
    stop_tag: Tag,
    budget: &OpenBudget,
) -> Result<OpenedDicomMetadata, WsiError> {
    let mut file = File::open(path).map_err(|source| WsiError::io_with_path(path, source))?;
    let source_identity = FileIdentity::from_open_file(path, &file)?;
    let meta =
        read_file_meta(&mut file, Preamble::Auto).map_err(|error| parse_error(path, error))?;
    let mut fields = SelectedMetadata::default();
    let pixel_data = scan_metadata(
        &file,
        path,
        &meta.transfer_syntax_uid,
        Scan::Open { budget, stop_tag },
        &mut fields,
    )?;
    Ok(OpenedDicomMetadata {
        object: fields.object,
        transfer_syntax_uid: meta.transfer_syntax_uid,
        media_storage_sop_class_uid: meta.media_storage_sop_class_uid,
        pixel_data,
        source_identity,
    })
}

pub(super) fn reread_metadata_object_until(
    path: &Path,
    stop_tag: Tag,
    source_identity: &FileIdentity,
    limits: SlideLimits,
) -> Result<DicomDataset, WsiError> {
    let mut file = FileIdentity::open_verified(
        path,
        source_identity,
        "DICOM source changed while metadata was parsed",
    )?;
    let uid = preflight_file_meta(&mut file, path)?;
    // WHY: the first scan already charged the series budget through Pixel Data.
    let budget = OpenBudget::new(limits);
    let mut fields = SelectedMetadata::default();
    scan_metadata(
        &file,
        path,
        &uid,
        Scan::Reread {
            budget: &budget,
            stop_tag,
        },
        &mut fields,
    )?;
    Ok(fields.object)
}

#[cfg(test)]
pub(super) fn preflight_dicom_metadata_with_budget(
    file: &mut File,
    path: &Path,
    budget: &OpenBudget,
) -> Result<DicomPixelDataLocation, WsiError> {
    let uid = preflight_file_meta(file, path)?;
    scan_metadata(
        file,
        path,
        &uid,
        Scan::Open {
            budget,
            stop_tag: Tag(0, 0),
        },
        &mut SelectedMetadata::default(),
    )
}

pub(super) fn locate_pixel_data(
    file: &File,
    path: &Path,
    transfer_syntax: &str,
    control: Option<&crate::ReadControl>,
) -> Result<DicomPixelDataLocation, WsiError> {
    scan_metadata(
        file,
        path,
        transfer_syntax,
        Scan::Locate(control),
        &mut SelectedMetadata::default(),
    )
}

enum Scan<'a> {
    Open {
        budget: &'a OpenBudget,
        stop_tag: Tag,
    },
    Reread {
        budget: &'a OpenBudget,
        stop_tag: Tag,
    },
    Locate(Option<&'a crate::ReadControl>),
}

fn scan_metadata(
    file: &File,
    path: &Path,
    uid: &str,
    scan: Scan<'_>,
    fields: &mut SelectedMetadata,
) -> Result<DicomPixelDataLocation, WsiError> {
    let encoding = Encoding::from_transfer_syntax(uid).ok_or_else(|| {
        WsiError::invalid_slide(path, format!("unsupported transfer syntax {uid}"))
    })?;
    let mut reader = Reader::new(BufReader::new(file), encoding, MAX_METADATA_SEQUENCE_DEPTH)
        .map_err(|error| parse_error(path, error))?;
    let mut tokens = 0;
    let mut collecting = !matches!(scan, Scan::Locate(_));
    loop {
        if let Scan::Locate(control) = scan {
            check_cancelled_opt(control)?;
        }
        let at_root = reader.at_root();
        let Some(event) = reader.advance().map_err(|error| parse_error(path, error))? else {
            return Ok(DicomPixelDataLocation::Missing);
        };
        // WHY: the limit counts value payloads separately from their headers.
        tokens += match event {
            Event::Element { .. } | Event::Fragment { .. } => 2,
            _ => 1,
        };
        if tokens > MAX_METADATA_TOKENS {
            return Err(WsiError::invalid_slide(
                path,
                format!("DICOM metadata exceeds the {MAX_METADATA_TOKENS}-token limit"),
            ));
        }
        if at_root && collecting {
            if let Event::Element { tag, .. } | Event::SequenceStart { tag, .. } = event {
                match scan {
                    Scan::Reread { stop_tag, .. } if tag >= stop_tag => {
                        return Ok(DicomPixelDataLocation::Missing)
                    }
                    Scan::Open { stop_tag, .. } if tag >= stop_tag => collecting = false,
                    _ => {}
                }
            }
        }
        if let Event::Element {
            tag,
            vr,
            len,
            value_offset,
        } = event
        {
            if len % 2 != 0 {
                return Err(WsiError::invalid_slide(path, format!(
                    "DICOM metadata element {tag} declares an odd {len}-byte value length; encoded value lengths must be even"
                )));
            }
            if let Some(width) = vr.fixed_width() {
                if len % width != 0 {
                    return Err(WsiError::invalid_slide(path, format!(
                        "DICOM metadata element {tag} with fixed-width VR {vr} declares a {len}-byte value length; the length must be a multiple of {width}"
                    )));
                }
            }
            if at_root && tag == tags::PIXEL_DATA {
                if u64::from(len) > reader.remaining() {
                    return Err(WsiError::invalid_slide(
                        path,
                        "DICOM Pixel Data extends beyond the source file",
                    ));
                }
                return Ok(DicomPixelDataLocation::Native {
                    value_offset: value_offset.0,
                    value_len: len,
                });
            }
        }
        if let Event::PixelSequenceStart { value_offset, .. } = event {
            if at_root {
                return Ok(DicomPixelDataLocation::Encapsulated {
                    value_offset: value_offset.0,
                });
            }
        }
        if let Scan::Open { budget, .. } | Scan::Reread { budget, .. } = scan {
            // WHY: Items can have no value bytes, and sparse groups may only be
            // materialized on a later read against this same admission budget.
            match event {
                Event::Element { len, .. } | Event::Fragment { len, .. } => {
                    budget.retain_metadata(u64::from(len))?;
                }
                Event::ItemStart { .. } => {
                    budget.retain_metadata_storage(size_of::<DicomDataset>() as u64)?;
                }
                Event::SequenceStart { .. } => {
                    budget.retain_metadata_storage(size_of::<Value>() as u64)?;
                }
                _ => {}
            }
            if collecting {
                fields.accept(&mut reader, event, budget, path)?;
            }
        }
    }
}

#[derive(Default)]
struct SelectedMetadata {
    object: DicomDataset,
    charset: CharacterSet,
    sequences: Vec<Sequence>,
    skipped: usize,
}

struct Sequence {
    tag: Tag,
    parent: DicomDataset,
    charset: CharacterSet,
    items: Vec<DicomDataset>,
}

impl SelectedMetadata {
    fn accept(
        &mut self,
        reader: &mut Reader<BufReader<&File>>,
        event: Event,
        budget: &OpenBudget,
        path: &Path,
    ) -> Result<(), WsiError> {
        let invalid = |error| parse_error(path, error);
        if self.skipped != 0 {
            match event {
                Event::SequenceStart { .. } | Event::PixelSequenceStart { .. } => self.skipped += 1,
                Event::SequenceEnd => self.skipped -= 1,
                _ => {}
            }
            return Ok(());
        }
        match event {
            Event::SequenceStart { tag, .. } if selected(tag) => {
                self.sequences.push(Sequence {
                    tag,
                    parent: std::mem::take(&mut self.object),
                    charset: self.charset,
                    items: Vec::new(),
                });
            }
            Event::SequenceStart { .. } | Event::PixelSequenceStart { .. } => self.skipped = 1,
            Event::ItemEnd => {
                let sequence = self.sequences.last_mut().expect("Item in Sequence");
                sequence.items.try_reserve(1).map_err(|_| {
                    WsiError::invalid_slide(path, "cannot allocate DICOM sequence item")
                })?;
                sequence.items.push(std::mem::take(&mut self.object));
                self.charset = sequence.charset;
            }
            Event::SequenceEnd => {
                let sequence = self.sequences.pop().expect("opened Sequence");
                self.object = sequence.parent;
                self.object.put(Element::new(
                    sequence.tag,
                    Vr::SQ,
                    DataSequence::from(sequence.items),
                ));
            }
            Event::Element { tag, vr, len, .. } if selected(tag) => {
                if u64::from(len) > reader.remaining() {
                    return Err(WsiError::invalid_slide(
                        path,
                        format!("truncated DICOM value {tag}"),
                    ));
                }
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(len as usize).map_err(|_| {
                    WsiError::invalid_slide(path, format!("cannot allocate DICOM value {tag}"))
                })?;
                bytes.resize(len as usize, 0);
                reader.read_value(&mut bytes).map_err(invalid)?;
                if tag == tags::SPECIFIC_CHARACTER_SET {
                    self.charset = CharacterSet::from_bytes(&bytes).map_err(invalid)?;
                } else if vr.uses_specific_character_set() {
                    let text = self.charset.decode(&bytes).map_err(invalid)?;
                    if text.len() > bytes.len() {
                        budget.check_metadata_value(text.len() as u64)?;
                        budget.retain_metadata_storage((text.len() - bytes.len()) as u64)?;
                    }
                    bytes = text.into_bytes();
                }
                let value =
                    PrimitiveValue::from_bytes(vr, bytes, reader.encoding()).map_err(invalid)?;
                self.object.put(Element::new(tag, vr, value));
            }
            _ => {}
        }
        Ok(())
    }
}

fn selected(tag: Tag) -> bool {
    use tags::*;
    matches!(
        tag,
        BARCODE_VALUE
            | BITS_ALLOCATED
            | BITS_STORED
            | COLUMNS
            | COLUMN_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX
            | CONTAINER_IDENTIFIER
            | DIMENSION_ORGANIZATION_TYPE
            | FRAME_OF_REFERENCE_UID
            | HIGH_BIT
            | ICC_PROFILE
            | IMAGE_TYPE
            | NUMBER_OF_FRAMES
            | OBJECTIVE_LENS_POWER
            | OPTICAL_PATH_IDENTIFIER
            | OPTICAL_PATH_SEQUENCE
            | PER_FRAME_FUNCTIONAL_GROUPS_SEQUENCE
            | PHOTOMETRIC_INTERPRETATION
            | PIXEL_MEASURES_SEQUENCE
            | PIXEL_REPRESENTATION
            | PIXEL_SPACING
            | PLANAR_CONFIGURATION
            | PLANE_POSITION_SLIDE_SEQUENCE
            | ROWS
            | ROW_POSITION_IN_TOTAL_IMAGE_PIXEL_MATRIX
            | SAMPLES_PER_PIXEL
            | SERIES_INSTANCE_UID
            | SHARED_FUNCTIONAL_GROUPS_SEQUENCE
            | SOP_INSTANCE_UID
            | SPECIFIC_CHARACTER_SET
            | SPECIMEN_IDENTIFIER
            | STUDY_INSTANCE_UID
            | TOTAL_PIXEL_MATRIX_COLUMNS
            | TOTAL_PIXEL_MATRIX_FOCAL_PLANES
            | TOTAL_PIXEL_MATRIX_ROWS
    )
}

fn parse_error(path: &Path, error: Error) -> WsiError {
    match error {
        Error::Io(source) => WsiError::io_with_path(path, source),
        other => WsiError::invalid_slide(path, other.to_string()),
    }
}

pub(super) fn preflight_file_meta(
    reader: &mut (impl Read + Seek),
    path: &Path,
) -> Result<String, WsiError> {
    read_transfer_syntax(reader, Preamble::Auto).map_err(|error| parse_error(path, error))
}
