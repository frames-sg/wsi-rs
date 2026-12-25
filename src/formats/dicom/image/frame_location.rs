use crate::core::positioned_file::PositionedFile;
use crate::core::types::{
    ByteOrder, ByteRange, EncodedCodec, EncodedUnit, PixelRect, PlanarConfiguration, StoredFraming,
    StoredTile, TileLocation,
};
use crate::error::WsiError;

use super::DicomImage;
use crate::formats::dicom::decode::{
    encapsulated_frame_without_padding, raw_photometric_interpretation,
};
use crate::formats::dicom::transfer_syntax::DicomTransferSyntax;

impl DicomImage {
    /// An encapsulated frame is its fragments' value bytes in order, without Item
    /// headers. JPEG, JPEG 2000 and JPEG-LS frames are standalone codestreams that
    /// omit the DICOM padding byte, as [`DicomImage::read_raw_compressed_tile`]
    /// does. Detecting it reads the frame's last three bytes, the only frame bytes
    /// a location reads. RLE frames, header and padding included, and native
    /// frames are bare payloads that need the codec's size, sample and layout
    /// parameters.
    pub(in super::super) fn tile_location(
        &self,
        frame_index: u32,
        (width, height): (u32, u32),
    ) -> Result<TileLocation, WsiError> {
        let (segments, framing) = match self.transfer_syntax {
            DicomTransferSyntax::Native { .. } => {
                self.frame_store.ensure_source_unchanged()?;
                let range = self
                    .native_frame_range(frame_index)
                    .map_err(|reason| self.invalid_location(frame_index, reason))?;
                (vec![range], StoredFraming::BarePayload)
            }
            DicomTransferSyntax::Jpeg(_)
            | DicomTransferSyntax::Jp2k { .. }
            | DicomTransferSyntax::JpegLs { .. } => (
                self.fragment_segments(frame_index, true)?,
                StoredFraming::Standalone,
            ),
            DicomTransferSyntax::Rle => (
                self.fragment_segments(frame_index, false)?,
                StoredFraming::BarePayload,
            ),
        };
        let whole = PixelRect::new(0, 0, width, height);
        let unit = EncodedUnit::builder(
            self.frame_store.path.clone(),
            self.location_codec()?,
            self.tile_width,
            self.tile_height,
        )
        .segments(segments)
        .framing(framing)
        .source_region(whole)
        .tile_region(whole)
        .build(self.frame_store.source_len)?;
        Ok(TileLocation::Stored(StoredTile::new(
            width,
            height,
            vec![unit],
        )?))
    }

    /// Absolute file range, checked against the Pixel Data length.
    pub(in super::super) fn native_frame_range(
        &self,
        frame_index: u32,
    ) -> Result<ByteRange, String> {
        let native = self
            .frame_store
            .native_pixel_data
            .as_ref()
            .ok_or("native DICOM Pixel Data location is unavailable")?;
        let frame_len = self
            .checked_native_frame_bytes()
            .ok_or("DICOM frame size overflows u64")?;
        let start = u64::from(frame_index)
            .checked_mul(frame_len)
            .ok_or("DICOM frame offset overflow")?;
        let end = start
            .checked_add(frame_len)
            .ok_or("DICOM frame byte range overflow")?;
        if end > u64::from(native.value_len) {
            return Err(format!(
                "DICOM frame {frame_index} byte range {start}..{end} exceeds pixel data length {}",
                native.value_len
            ));
        }
        let offset = native
            .value_offset
            .checked_add(start)
            .ok_or("DICOM frame file offset overflow")?;
        Ok(ByteRange::new(offset, frame_len))
    }

    /// Empty fragments hold no stream bytes and are left out. `trim_padding`
    /// also omits the DICOM padding byte.
    fn fragment_segments(
        &self,
        frame_index: u32,
        trim_padding: bool,
    ) -> Result<Vec<ByteRange>, WsiError> {
        let file = if trim_padding {
            Some(self.location_file()?)
        } else {
            self.frame_store.ensure_source_unchanged()?;
            None
        };
        let frames = self.ensure_encapsulated_frames()?;
        let fragments = frames
            .frame_ranges
            .get(frame_index as usize)
            .and_then(|range| frames.fragments.get(range.clone()))
            .ok_or_else(|| {
                self.invalid_location(
                    frame_index,
                    format!(
                        "frame is outside the {}-frame index",
                        frames.frame_ranges.len()
                    ),
                )
            })?;
        let mut segments = fragments
            .iter()
            .filter(|fragment| fragment.len > 0)
            .map(|fragment| ByteRange::new(fragment.payload_offset, u64::from(fragment.len)))
            .collect::<Vec<_>>();
        let padded = match file {
            Some(file) => self.ends_with_padding(&segments, file)?,
            None => false,
        };
        if padded {
            if let Some(last) = segments.last_mut() {
                last.length -= 1;
                if last.length == 0 {
                    segments.pop();
                }
            }
        }
        Ok(segments)
    }

    fn ends_with_padding(
        &self,
        segments: &[ByteRange],
        file: &PositionedFile,
    ) -> Result<bool, WsiError> {
        let mut tail = [0u8; 3];
        let mut needed = tail.len();
        for range in segments.iter().rev() {
            if needed == 0 {
                break;
            }
            let take = needed.min(usize::try_from(range.length).unwrap_or(usize::MAX));
            let end = range
                .end()
                .filter(|end| *end <= self.frame_store.source_len)
                .ok_or_else(|| {
                    WsiError::invalid_slide(
                        &self.frame_store.path,
                        format!(
                            "DICOM fragment {}+{} exceeds the {}-byte file",
                            range.offset, range.length, self.frame_store.source_len
                        ),
                    )
                })?;
            file.read_exact_at(&mut tail[needed - take..needed], end - take as u64)
                .map_err(|source| WsiError::io_with_path(&self.frame_store.path, source))?;
            needed -= take;
        }
        Ok(needed == 0 && encapsulated_frame_without_padding(&tail).len() < tail.len())
    }

    fn location_file(&self) -> Result<&PositionedFile, WsiError> {
        let source = &self.frame_store;
        if let Some(file) = source.location_file.get() {
            source.ensure_source_unchanged()?;
            return Ok(file);
        }
        let file = source.open_source()?;
        Ok(source
            .location_file
            .get_or_init(|| PositionedFile::new(file)))
    }

    fn location_codec(&self) -> Result<EncodedCodec, WsiError> {
        let mut codec = EncodedCodec::new(
            self.transfer_syntax
                .source_compression(&self.photometric_interpretation),
            self.bit_depth.bits_allocated(),
            self.samples_per_pixel,
            raw_photometric_interpretation(
                self.samples_per_pixel,
                &self.photometric_interpretation,
            )?,
        );
        if let Some(bits) = self.bit_depth.significant_bits() {
            codec = codec.with_significant_bits(bits);
        }
        if let DicomTransferSyntax::Native { big_endian } = self.transfer_syntax {
            if self.samples_per_pixel > 1 && self.planar_configuration == Some(1) {
                codec = codec.with_planar_configuration(PlanarConfiguration::Planar);
            }
            if self.bit_depth.bytes_per_sample() > 1 {
                codec = codec.with_byte_order(if big_endian {
                    ByteOrder::BigEndian
                } else {
                    ByteOrder::LittleEndian
                });
            }
        }
        Ok(codec)
    }

    fn invalid_location(&self, frame_index: u32, reason: impl std::fmt::Display) -> WsiError {
        WsiError::invalid_slide(
            &self.frame_store.path,
            format!("DICOM frame {frame_index} location: {reason}"),
        )
    }
}
