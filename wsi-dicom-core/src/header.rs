use std::fmt;

use crate::{Tag, Vr};

/// The fields present in the first eight bytes of an Explicit VR Little Endian element.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExplicitHeader {
    tag: Tag,
    vr: Vr,
    short_len: Option<u16>,
}

impl ExplicitHeader {
    /// The group and element numbers from the prefix.
    pub fn tag(self) -> Tag {
        self.tag
    }

    /// The representation declared by the file.
    pub fn vr(self) -> Vr {
        self.vr
    }

    /// For long-form VRs the 32-bit length follows this prefix instead.
    pub fn short_len(self) -> Option<u16> {
        self.short_len
    }

    /// Rejects unknown VR codes and nonzero reserved bytes.
    pub fn from_le_bytes(bytes: [u8; 8]) -> Result<Self, HeaderError> {
        let tag = Tag::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let vr = Vr::from_bytes([bytes[4], bytes[5]]).ok_or(HeaderError::InvalidVr(tag))?;
        let short_len = if vr.uses_long_length() {
            if bytes[6..8] != [0, 0] {
                return Err(HeaderError::ReservedBytes(tag));
            }
            None
        } else {
            Some(u16::from_le_bytes([bytes[6], bytes[7]]))
        };
        Ok(Self { tag, vr, short_len })
    }
}

/// Why an Explicit VR header prefix cannot be decoded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HeaderError {
    /// The VR bytes do not name a known DICOM value representation.
    InvalidVr(Tag),
    /// A long-form header has nonzero reserved bytes.
    ReservedBytes(Tag),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidVr(tag) => write!(formatter, "invalid VR in DICOM element {tag}"),
            Self::ReservedBytes(tag) => {
                write!(formatter, "invalid reserved bytes in DICOM element {tag}")
            }
        }
    }
}

impl std::error::Error for HeaderError {}
