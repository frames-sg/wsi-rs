use std::ops::Range;

#[derive(Clone, Copy, Debug)]
pub(in super::super) struct DicomFragmentRef {
    pub(in super::super) payload_offset: u64,
    pub(in super::super) item_offset: u64,
    pub(in super::super) len: u32,
}

impl DicomFragmentRef {
    /// The offset just past the payload, or `None` on overflow.
    pub(in super::super) fn payload_end(&self) -> Option<u64> {
        self.payload_offset.checked_add(u64::from(self.len))
    }

    /// Whether `header`, the eight bytes at `item_offset`, is an Item header
    /// of this fragment's length.
    pub(super) fn matches_item_header(&self, header: [u8; 8]) -> bool {
        super::item_tag_and_length(header) == (super::DICOM_ITEM_TAG_LE, self.len)
    }
}

#[derive(Debug)]
pub(in super::super) struct DicomEncapsulatedFrames {
    pub(in super::super) fragments: Vec<DicomFragmentRef>,
    pub(in super::super) frame_ranges: Vec<Range<usize>>,
}

#[derive(Debug)]
pub(in super::super) struct DicomExtendedOffsetTables {
    pub(in super::super) offsets: Vec<u64>,
    pub(in super::super) lengths: Vec<u64>,
}

pub(in super::super) struct FastDicomFrameIndex {
    pub(in super::super) frames: DicomEncapsulatedFrames,
    pub(super) mapping: crate::DicomIndexMapping,
}
