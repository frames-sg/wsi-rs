//! Classifies transfer syntaxes once per image so per-tile dispatch avoids UID strings.

use std::path::Path;

use dicom_dictionary_std::uids;

use super::decode::jp2k_photometric_is_ycbcr;
use crate::core::types::{Compression, TileCodecKind};
use crate::error::WsiError;

// Retired but still decodable Huffman-coded progressive JPEG syntaxes.
pub(super) const JPEG_SPECTRAL_SELECTION_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.4.53";
pub(super) const JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.4.55";
pub(super) const EXPLICIT_VR_BIG_ENDIAN_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.2";
pub(super) const HTJ2K_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.4.203";
pub(super) const HTJ2K_LOSSLESS_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.4.201";
pub(super) const HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX: &str = "1.2.840.10008.1.2.4.202";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DicomTransferSyntax {
    /// Uncompressed Pixel Data in the dataset's byte order.
    Native { big_endian: bool },
    /// JPEG frames of one coding process.
    Jpeg(DicomJpegProcess),
    /// `ht` selects HTJ2K. `lossless_only` syntaxes admit only reversible coding.
    Jp2k { ht: bool, lossless_only: bool },
    /// RLE Lossless frames.
    Rle,
    /// `near_lossless` admits a nonzero `NEAR`, a bounded reconstruction error.
    JpegLs { near_lossless: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DicomJpegProcess {
    Baseline,
    /// Extended or retired progressive DCT, which also carries 12-bit samples.
    Extended,
    /// Lossless with any predictor.
    Lossless,
    /// Lossless with first-order prediction (selection value 1) only.
    LosslessSv1,
}

impl DicomTransferSyntax {
    pub(super) fn from_uid(uid: &str) -> Option<Self> {
        Some(match uid {
            uids::IMPLICIT_VR_LITTLE_ENDIAN | uids::EXPLICIT_VR_LITTLE_ENDIAN => {
                Self::Native { big_endian: false }
            }
            EXPLICIT_VR_BIG_ENDIAN_TRANSFER_SYNTAX => Self::Native { big_endian: true },
            uids::JPEG_BASELINE8_BIT => Self::Jpeg(DicomJpegProcess::Baseline),
            uids::JPEG_EXTENDED12_BIT
            | JPEG_SPECTRAL_SELECTION_TRANSFER_SYNTAX
            | JPEG_FULL_PROGRESSION_TRANSFER_SYNTAX => Self::Jpeg(DicomJpegProcess::Extended),
            uids::JPEG_LOSSLESS => Self::Jpeg(DicomJpegProcess::Lossless),
            uids::JPEG_LOSSLESS_SV1 => Self::Jpeg(DicomJpegProcess::LosslessSv1),
            uids::JPEG2000_LOSSLESS => Self::Jp2k {
                ht: false,
                lossless_only: true,
            },
            uids::JPEG2000 => Self::Jp2k {
                ht: false,
                lossless_only: false,
            },
            HTJ2K_LOSSLESS_TRANSFER_SYNTAX | HTJ2K_LOSSLESS_RPCL_TRANSFER_SYNTAX => Self::Jp2k {
                ht: true,
                lossless_only: true,
            },
            HTJ2K_TRANSFER_SYNTAX => Self::Jp2k {
                ht: true,
                lossless_only: false,
            },
            uids::RLE_LOSSLESS => Self::Rle,
            uids::JPEGLS_LOSSLESS => Self::JpegLs {
                near_lossless: false,
            },
            uids::JPEGLS_NEAR_LOSSLESS => Self::JpegLs {
                near_lossless: true,
            },
            _ => return None,
        })
    }

    pub(super) fn supported(path: &Path, uid: &str) -> Result<Self, WsiError> {
        Self::from_uid(uid).ok_or_else(|| {
            WsiError::invalid_slide(path, format!("Unsupported transfer syntax {uid}"))
        })
    }

    pub(super) fn is_encapsulated(self) -> bool {
        !matches!(self, Self::Native { .. })
    }

    /// Returns `None` when codestreams of this syntax may be lossy or lossless.
    pub(super) fn is_lossy(self) -> Option<bool> {
        match self {
            Self::Jpeg(process) => Some(!process.is_lossless()),
            Self::Jp2k {
                lossless_only: false,
                ..
            }
            | Self::JpegLs {
                near_lossless: true,
            } => None,
            Self::Native { .. } | Self::Jp2k { .. } | Self::Rle | Self::JpegLs { .. } => {
                Some(false)
            }
        }
    }

    pub(super) fn tile_codec_kind(self) -> TileCodecKind {
        match self {
            Self::Jpeg(_) => TileCodecKind::Jpeg,
            Self::Jp2k { ht: true, .. } => TileCodecKind::Htj2k,
            Self::Jp2k { ht: false, .. } => TileCodecKind::Jp2k,
            Self::Native { .. } | Self::Rle | Self::JpegLs { .. } => TileCodecKind::Other,
        }
    }

    pub(super) fn source_compression(self, photometric_interpretation: &str) -> Compression {
        match self {
            Self::Native { .. } => Compression::None,
            Self::Rle => Compression::Rle,
            Self::JpegLs { .. } => Compression::JpegLs,
            Self::Jpeg(_) => Compression::Jpeg,
            Self::Jp2k { .. } if jp2k_photometric_is_ycbcr(photometric_interpretation) => {
                Compression::Jp2kYcbcr
            }
            Self::Jp2k { .. } => Compression::Jp2kRgb,
        }
    }
}

impl DicomJpegProcess {
    pub(super) fn is_lossless(self) -> bool {
        matches!(self, Self::Lossless | Self::LosslessSv1)
    }

    pub(super) fn accepts(self, sof: j2k_jpeg::SofKind, lossless_predictor: u8) -> bool {
        match self {
            // Scanners such as 3DHISTECH store progressive frames under the
            // baseline syntax. The decoder follows each frame's own DCT
            // process, and the precision check keeps the declared sample type.
            Self::Baseline | Self::Extended => sof != j2k_jpeg::SofKind::Lossless,
            Self::Lossless => sof == j2k_jpeg::SofKind::Lossless,
            Self::LosslessSv1 => sof == j2k_jpeg::SofKind::Lossless && lossless_predictor == 1,
        }
    }
}
