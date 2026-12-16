mod attachments;
mod batch;
mod composition;
mod container;
mod level;
mod locations;
mod metadata;
mod preflight;
mod raster;
mod slide;
mod source;
mod subblock;
mod tiles;

#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};
use std::convert::TryFrom;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use container::{
    AttachmentBlob, AttachmentInfo, Bitmap, CompressionMode as CziCompressionMode, CziContainer,
    Dimension as CziDimension, DirectorySubBlockInfo, FileHeaderInfo, IntRect, MetadataSummary,
    PixelType as CziPixelType, RawSubBlock, SubBlockStatistics,
};

use std::collections::HashMap as StdHashMap;

use crate::core::cache::PrivateCache;
use crate::core::file_identity::FileIdentity;
use crate::core::hash::{dataset_id_from_quickhash, Quickhash1};
use crate::core::limits::{checked_product_to_usize, ensure_within, MAX_DECODED_IMAGE_BYTES};
use crate::core::registry::{
    crop_rgb_interleaved_u8_buffer, BackendOpenConfig, ConfiguredDatasetReader,
    ConfiguredFormatProbe, ConservativeManagedReader, DatasetReader, FormatProbe,
    ManagedSlideReader, ProbeConfidence, ProbeResult, SlideReader,
};
use crate::core::types::*;
use crate::decode::jpeg::{decode_batch_jpeg, JpegDecodeJob};
use crate::error::WsiError;
use crate::formats::caches::{AssociatedImageCache, SourceBlockCache};
use crate::properties::Properties;

use slide::{ZeissReader, ZeissSlide};

const FILE_MAGIC: &[u8; 16] = b"ZISRAWFILE\0\0\0\0\0\0";
const MAX_CZI_METADATA_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CZI_DIRECTORY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CZI_SUBBLOCKS: usize = 1_000_000;
const MAX_CZI_ATTACHMENTS: usize = 1_024;
const MAX_CZI_SCENES: usize = 1_024;
const MAX_CZI_LEVELS: usize = 1_024;
const MAX_CZI_TILE_ASSOCIATIONS: usize = 4_000_000;

pub(crate) struct ZeissBackend;

impl FormatProbe for ZeissBackend {
    fn probe(&self, path: &Path) -> Result<ProbeResult, WsiError> {
        let mut magic = [0u8; 16];
        let mut file = match fs::File::open(path) {
            Ok(file) => file,
            Err(_) => {
                return Ok(ProbeResult::not_detected(""));
            }
        };
        if std::io::Read::read_exact(&mut file, &mut magic).is_err() || &magic != FILE_MAGIC {
            return Ok(ProbeResult::not_detected(""));
        }

        Ok(ProbeResult::detected("zeiss", ProbeConfidence::Definite))
    }
}

impl ConfiguredFormatProbe for ZeissBackend {}

impl DatasetReader for ZeissBackend {
    fn open(&self, path: &Path) -> Result<Box<dyn SlideReader>, WsiError> {
        let reader = self.open_with_config(path, BackendOpenConfig::deterministic())?;
        Ok(reader)
    }
}

impl ConfiguredDatasetReader for ZeissBackend {
    fn open_with_config(
        &self,
        path: &Path,
        config: BackendOpenConfig,
    ) -> Result<Box<dyn ManagedSlideReader>, WsiError> {
        let encoded_unit_bytes = config.limits.encoded_unit_bytes();
        let slide = Arc::new(ZeissSlide::parse_with_config(path, config)?);
        slide.validate_wsi_pixels()?;
        let reader: Box<dyn SlideReader> = Box::new(ZeissReader { slide });
        Ok(Box::new(ConservativeManagedReader::builtin(
            reader,
            encoded_unit_bytes,
        )))
    }
}
