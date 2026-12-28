use std::io::{self, BufRead, Read, Seek, SeekFrom};

use crate::error::invalid;
use crate::{dictionary_vrs, tags::PIXEL_DATA, Error, ExplicitHeader, Tag, Vr};

const UNDEFINED_LENGTH: u32 = u32::MAX;
const ITEM: Tag = Tag(0xFFFE, 0xE000);
const ITEM_DELIMITATION: Tag = Tag(0xFFFE, 0xE00D);
const SEQUENCE_DELIMITATION: Tag = Tag(0xFFFE, 0xE0DD);

/// The byte order and VR form of a data set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Encoding {
    ExplicitLittle,
    ExplicitBig,
    ImplicitLittle,
}

impl Encoding {
    /// Data set layout for a seekable file. Deflated streams have no physical value offsets.
    pub fn from_transfer_syntax(uid: &str) -> Option<Self> {
        use crate::uids;
        match uid {
            uids::IMPLICIT_VR_LITTLE_ENDIAN => Some(Self::ImplicitLittle),
            uids::EXPLICIT_VR_BIG_ENDIAN => Some(Self::ExplicitBig),
            uids::DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN
            | uids::JPIP_REFERENCED_DEFLATE
            | uids::JPIPHTJ2K_REFERENCED_DEFLATE => None,
            uids::EXPLICIT_VR_LITTLE_ENDIAN
            | uids::RLE_LOSSLESS
            | "1.2.840.10008.1.2.1.98"
            | "1.2.840.10008.1.2.8.1" => Some(Self::ExplicitLittle),
            _ if uid.starts_with("1.2.840.10008.1.2.4.") && crate::is_transfer_syntax(uid) => {
                Some(Self::ExplicitLittle)
            }
            _ => None,
        }
    }
}

/// One structural event from a DICOM data set.
///
/// Offsets are absolute byte positions in the original seekable source.
/// Element and Fragment offsets identify their first Value byte;
/// PixelSequenceStart identifies its first Item header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// For Implicit VR, context-dependent or unknown representations stay
    /// `UN` until the caller can interpret the original bytes.
    Element {
        tag: Tag,
        vr: Vr,
        len: u32,
        value_offset: FileOffset,
    },
    SequenceStart {
        tag: Tag,
        vr: Vr,
        len: u32,
    },
    ItemStart {
        len: u32,
    },
    ItemEnd,
    SequenceEnd,
    PixelSequenceStart {
        vr: Vr,
        value_offset: FileOffset,
    },
    Fragment {
        len: u32,
        value_offset: FileOffset,
    },
}

/// An absolute byte position in the original seekable source.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FileOffset(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameKind {
    Root,
    Sequence,
    Item,
    PixelSequence,
}

struct Frame {
    kind: FrameKind,
    end: Option<u64>,
    encoding: Encoding,
}

struct PendingValue {
    len: u32,
    end: u64,
}

/// A bounded, forward-only structural reader over a seekable data set.
pub struct Reader<R> {
    source: R,
    seek: Option<fn(&mut R, i64) -> io::Result<()>>,
    frames: Vec<Frame>,
    pending: Option<PendingValue>,
    position: u64,
    file_end: u64,
    max_sequence_depth: usize,
    sequence_depth: usize,
    failed: bool,
    pub(crate) inspect: bool,
}

impl<R: BufRead + Seek> Reader<R> {
    /// Starts reading at the source's current position.
    pub fn new(mut source: R, encoding: Encoding, max_depth: usize) -> Result<Self, Error> {
        let start = source.stream_position()?;
        let file_end = source.seek(SeekFrom::End(0))?;
        source.seek(SeekFrom::Start(start))?;
        let mut reader = Self::bounded(source, encoding, max_depth, start, file_end);
        reader.seek = Some(Seek::seek_relative);
        Ok(reader)
    }
}

impl<R: BufRead> Reader<R> {
    // WHY: only the materializer may consume an inflated stream. Its logical
    // positions cannot be used for random access to the original file.
    pub(crate) fn inflated(source: R, max_depth: usize, max_bytes: u64) -> Self {
        Self::bounded(source, Encoding::ExplicitLittle, max_depth, 0, max_bytes)
    }

    fn bounded(source: R, encoding: Encoding, max_depth: usize, start: u64, file_end: u64) -> Self {
        Self {
            source,
            seek: None,
            frames: vec![Frame {
                kind: FrameKind::Root,
                end: Some(file_end),
                encoding,
            }],
            pending: None,
            position: start,
            file_end,
            max_sequence_depth: max_depth,
            sequence_depth: 0,
            failed: false,
            inspect: false,
        }
    }

    /// Whether the next event belongs to the top-level data set.
    #[must_use]
    pub fn at_root(&self) -> bool {
        self.frames.len() == 1
    }

    /// The encoding effective in the current data set or Item.
    #[must_use]
    pub fn encoding(&self) -> Encoding {
        self.frames
            .last()
            .expect("reader always has a root")
            .encoding
    }

    /// Bytes physically remaining in the original seekable source.
    #[must_use]
    pub fn remaining(&self) -> u64 {
        self.file_end.saturating_sub(self.position)
    }

    /// Returns the next structural event, skipping an unread primitive value.
    pub fn advance(&mut self) -> Result<Option<Event>, Error> {
        if self.failed {
            return Err(terminal_error());
        }
        let result = self.advance_inner();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn advance_inner(&mut self) -> Result<Option<Event>, Error> {
        self.skip_pending()?;
        if let Some(event) = self.finish_defined_container()? {
            return Ok(Some(event));
        }

        let position = self.position;
        if self.inspect && self.seek.is_some() {
            if self.at_root() && self.remaining() < 8 {
                return Ok(None);
            }
            if self.remaining() == 0
                && self
                    .frames
                    .last()
                    .is_some_and(|f| f.kind == FrameKind::PixelSequence)
            {
                return Ok(Some(self.end_container()));
            }
        }
        if self.at_root() {
            if self.seek.is_none() {
                if self.source.fill_buf()?.is_empty() {
                    return Ok(None);
                }
                if position >= self.file_end {
                    return Err(invalid(
                        "inflated DICOM data set exceeds the configured byte limit",
                    ));
                }
            } else if position == self.file_end {
                return Ok(None);
            }
        }
        if self.frames.last().is_some_and(|frame| frame.end.is_none())
            && position == self.enclosing_end()
        {
            return Err(invalid(
                "DICOM data set ends inside an unterminated container",
            ));
        }

        self.ensure_available(position, 8, "DICOM element header")?;
        let mut prefix = [0; 8];
        self.read_exact(&mut prefix, "DICOM element header")?;
        let encoding = self.encoding();
        let tag = decode_tag(
            prefix[0..4].try_into().expect("tag field is four bytes"),
            encoding,
        );

        if self.inspect && self.at_root() && tag == SEQUENCE_DELIMITATION && self.remaining() == 0 {
            return Ok(None);
        }
        if tag == ITEM_DELIMITATION || tag == SEQUENCE_DELIMITATION {
            let len = decode_u32(
                prefix[4..8].try_into().expect("length is four bytes"),
                encoding,
            );
            return self.delimiter(tag, len);
        }

        match self.frames.last().map(|frame| frame.kind) {
            Some(FrameKind::Sequence | FrameKind::PixelSequence) => {
                let len = decode_u32(
                    prefix[4..8].try_into().expect("length is four bytes"),
                    encoding,
                );
                self.item(tag, len)
            }
            Some(FrameKind::Root | FrameKind::Item) if tag == ITEM => {
                Err(invalid(format!("unexpected DICOM Item {tag}")))
            }
            Some(FrameKind::Root | FrameKind::Item) => self.element(prefix, encoding),
            None => Err(invalid("DICOM parser has no root data set")),
        }
    }

    /// Reads the complete value of the last element or fragment event.
    pub fn read_value(&mut self, destination: &mut [u8]) -> Result<(), Error> {
        if self.failed {
            return Err(terminal_error());
        }
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(|| invalid("no DICOM value is pending"))?;
        if destination.len() != pending.len as usize {
            return Err(invalid(format!(
                "DICOM value has {} bytes, destination has {}",
                pending.len,
                destination.len()
            )));
        }
        self.read_exact(destination, "DICOM value")?;
        self.pending = None;
        Ok(())
    }

    pub(crate) fn read_owned(&mut self) -> Result<Vec<u8>, Error> {
        let pending = self
            .pending
            .as_ref()
            .ok_or_else(|| invalid("no DICOM value is pending"))?;
        if pending.end > self.file_end {
            return Err(invalid("DICOM value extends beyond the bounded input"));
        }
        let len = pending.len as usize;
        let mut bytes = Vec::new();
        if self.seek.is_some() {
            bytes
                .try_reserve_exact(len)
                .map_err(|_| invalid("cannot allocate DICOM value"))?;
            bytes.resize(len, 0);
            self.read_value(&mut bytes)?;
        } else {
            // WHY: the output length of DEFLATE is unknown; allocate only for bytes produced.
            while bytes.len() < len {
                let available = self.source.fill_buf()?;
                if available.is_empty() {
                    return Err(invalid("truncated inflated DICOM value"));
                }
                let take = available.len().min(len - bytes.len());
                bytes
                    .try_reserve(take)
                    .map_err(|_| invalid("cannot allocate DICOM value"))?;
                bytes.extend_from_slice(&available[..take]);
                self.source.consume(take);
            }
            self.position = pending.end;
            self.pending = None;
        }
        Ok(bytes)
    }

    fn element(&mut self, prefix: [u8; 8], encoding: Encoding) -> Result<Option<Event>, Error> {
        let (tag, vr, short_len) = match encoding {
            Encoding::ExplicitLittle | Encoding::ExplicitBig => {
                let mut normalized = prefix;
                if encoding == Encoding::ExplicitBig {
                    normalized[0..2].reverse();
                    normalized[2..4].reverse();
                    normalized[6..8].reverse();
                }
                if self.inspect {
                    // WHY: a validator has already recorded the original VR and reserved bytes.
                    // Unknown VRs retain the long form so subsequent elements remain aligned.
                    let vr = Vr::from_bytes([normalized[4], normalized[5]]).unwrap_or(Vr::UN);
                    if vr.uses_long_length() {
                        normalized[4..6].copy_from_slice(&vr.to_bytes());
                        normalized[6..].fill(0);
                    }
                }
                let header = ExplicitHeader::from_le_bytes(normalized)
                    .map_err(|error| invalid(error.to_string()))?;
                (header.tag(), header.vr(), header.short_len())
            }
            Encoding::ImplicitLittle => {
                let tag =
                    Tag::from_le_bytes(prefix[0..4].try_into().expect("tag field is four bytes"));
                let vr = match tag {
                    Tag(_, 0) => Vr::UL,
                    _ => match dictionary_vrs(tag) {
                        [vr] => *vr,
                        _ => Vr::UN,
                    },
                };
                return self.element_with_length(
                    tag,
                    vr,
                    u32::from_le_bytes(prefix[4..8].try_into().expect("length is four bytes")),
                    encoding,
                );
            }
        };

        let len = if let Some(short_len) = short_len {
            u32::from(short_len)
        } else {
            let position = self.position;
            self.ensure_available(position, 4, "DICOM element length")?;
            let mut length = [0; 4];
            self.read_exact(&mut length, "DICOM element length")?;
            decode_u32(length, encoding)
        };
        self.element_with_length(tag, vr, len, encoding)
    }

    fn element_with_length(
        &mut self,
        tag: Tag,
        vr: Vr,
        len: u32,
        encoding: Encoding,
    ) -> Result<Option<Event>, Error> {
        let value_offset = self.position;
        if len == UNDEFINED_LENGTH {
            if tag == PIXEL_DATA && matches!(vr, Vr::OB | Vr::OW | Vr::UN) {
                self.push_sequence(FrameKind::PixelSequence, None, encoding)?;
                return Ok(Some(Event::PixelSequenceStart {
                    vr,
                    value_offset: FileOffset(value_offset),
                }));
            }
            if vr == Vr::SQ || vr == Vr::UN {
                let item_encoding = if vr == Vr::UN {
                    self.unknown_item_encoding(encoding)?
                } else {
                    encoding
                };
                self.push_sequence(FrameKind::Sequence, None, item_encoding)?;
                return Ok(Some(Event::SequenceStart { tag, vr, len }));
            }
            return Err(invalid(format!(
                "DICOM element {tag} uses undefined length with VR {vr}"
            )));
        }

        let end = self.checked_primitive_end(value_offset, len)?;
        if vr == Vr::SQ {
            self.check_container_end(end, "DICOM Sequence")?;
            self.push_sequence(FrameKind::Sequence, Some(end), encoding)?;
            return Ok(Some(Event::SequenceStart { tag, vr, len }));
        }
        self.pending = Some(PendingValue { len, end });
        Ok(Some(Event::Element {
            tag,
            vr,
            len,
            value_offset: FileOffset(value_offset),
        }))
    }

    fn unknown_item_encoding(&mut self, enclosing: Encoding) -> Result<Encoding, Error> {
        // WHY: PS3.5 6.2.2 requires implicit little endian even inside an
        // explicit data set. Inspect a malformed explicit Item only when the
        // first attribute has an identifiable explicit VR.
        if self.inspect && enclosing != Encoding::ImplicitLittle {
            let remaining = self
                .enclosing_end()
                .saturating_sub(self.position)
                .saturating_sub(16);
            if let Some(prefix) = self.source.fill_buf()?.get(..16) {
                let item = decode_tag(prefix[..4].try_into().unwrap(), enclosing);
                let len = decode_u32(prefix[4..8].try_into().unwrap(), enclosing);
                let implicit_length = u32::from_le_bytes(prefix[12..16].try_into().unwrap());
                let item_remaining = remaining.min(u64::from(len.saturating_sub(8)));
                if item == ITEM
                    && len >= 8
                    && u64::from(implicit_length) > item_remaining
                    && Vr::from_bytes([prefix[12], prefix[13]]).is_some()
                {
                    return Ok(enclosing);
                }
            }
        }
        Ok(Encoding::ImplicitLittle)
    }

    fn item(&mut self, tag: Tag, len: u32) -> Result<Option<Event>, Error> {
        if tag != ITEM {
            return Err(invalid(format!("expected a DICOM Item, found {tag}")));
        }
        let value_offset = self.position;
        let kind = self.frames.last().map(|frame| frame.kind);
        if kind == Some(FrameKind::PixelSequence) {
            if len == UNDEFINED_LENGTH {
                return Err(invalid("DICOM pixel fragment has undefined length"));
            }
            let end = value_offset
                .checked_add(u64::from(len))
                .ok_or_else(|| invalid("DICOM pixel fragment length overflows"))?;
            self.check_container_end(end, "DICOM pixel fragment")?;
            self.pending = Some(PendingValue { len, end });
            return Ok(Some(Event::Fragment {
                len,
                value_offset: FileOffset(value_offset),
            }));
        }

        let end = if len == UNDEFINED_LENGTH {
            None
        } else {
            let end = value_offset
                .checked_add(u64::from(len))
                .ok_or_else(|| invalid("DICOM Item length overflows"))?;
            self.check_container_end(end, "DICOM Item")?;
            Some(end)
        };
        let encoding = self.encoding();
        self.frames.push(Frame {
            kind: FrameKind::Item,
            end,
            encoding,
        });
        Ok(Some(Event::ItemStart { len }))
    }

    fn delimiter(&mut self, tag: Tag, len: u32) -> Result<Option<Event>, Error> {
        if len != 0 && !self.inspect {
            return Err(invalid(format!(
                "DICOM delimiter {tag} has a nonzero length"
            )));
        }
        let expected = if tag == ITEM_DELIMITATION {
            FrameKind::Item
        } else {
            FrameKind::Sequence
        };
        let Some(frame) = self.frames.last() else {
            return Err(invalid("DICOM delimiter occurs outside a container"));
        };
        let matches = frame.kind == expected
            || (tag == SEQUENCE_DELIMITATION && frame.kind == FrameKind::PixelSequence);
        if !matches || frame.end.is_some() {
            return Err(invalid(format!("unexpected DICOM delimiter {tag}")));
        }
        Ok(Some(self.end_container()))
    }

    fn push_sequence(
        &mut self,
        kind: FrameKind,
        end: Option<u64>,
        encoding: Encoding,
    ) -> Result<(), Error> {
        if self.sequence_depth >= self.max_sequence_depth {
            return Err(invalid(format!(
                "DICOM sequence nesting exceeds {} levels",
                self.max_sequence_depth
            )));
        }
        self.sequence_depth += 1;
        self.frames.push(Frame {
            kind,
            end,
            encoding,
        });
        Ok(())
    }

    fn finish_defined_container(&mut self) -> Result<Option<Event>, Error> {
        let position = self.position;
        let Some(frame) = self.frames.last() else {
            return Err(invalid("DICOM parser has no root data set"));
        };
        let Some(end) = frame.end else {
            return Ok(None);
        };
        if position > end {
            return Err(invalid("DICOM parser advanced beyond a container boundary"));
        }
        if position != end || frame.kind == FrameKind::Root {
            return Ok(None);
        }
        Ok(Some(self.end_container()))
    }

    fn end_container(&mut self) -> Event {
        match self.frames.pop().expect("container was present").kind {
            FrameKind::Sequence | FrameKind::PixelSequence => {
                self.sequence_depth -= 1;
                Event::SequenceEnd
            }
            FrameKind::Item => Event::ItemEnd,
            FrameKind::Root => unreachable!("the root has no delimiter"),
        }
    }

    fn skip_pending(&mut self) -> Result<(), Error> {
        if let Some(pending) = self.pending.as_ref() {
            if pending.end > self.file_end {
                return Err(invalid("DICOM value extends beyond the source file"));
            }
            if pending.len != 0 {
                if let Some(seek) = self.seek {
                    seek(&mut self.source, i64::from(pending.len))?;
                } else {
                    let length = u64::from(pending.len);
                    if io::copy(&mut self.source.by_ref().take(length), &mut io::sink())? != length
                    {
                        return Err(invalid("truncated inflated DICOM value"));
                    }
                }
                self.position = pending.end;
            }
            self.pending = None;
        }
        Ok(())
    }

    fn checked_primitive_end(&self, start: u64, len: u32) -> Result<u64, Error> {
        let end = start
            .checked_add(u64::from(len))
            .ok_or_else(|| invalid("DICOM element value length overflows"))?;
        if self
            .frames
            .iter()
            .skip(1)
            .any(|frame| frame.end.is_some_and(|container_end| end > container_end))
        {
            return Err(invalid(
                "DICOM element value extends beyond its enclosing DICOM container",
            ));
        }
        Ok(end)
    }

    fn check_container_end(&self, end: u64, field: &str) -> Result<(), Error> {
        if end > self.enclosing_end() {
            return Err(invalid(format!(
                "{field} extends beyond its enclosing DICOM container"
            )));
        }
        Ok(())
    }

    fn ensure_available(&self, start: u64, len: u64, field: &str) -> Result<(), Error> {
        let end = start
            .checked_add(len)
            .ok_or_else(|| invalid(format!("{field} length overflows")))?;
        if end > self.enclosing_end() {
            return Err(invalid(format!("truncated {field}")));
        }
        Ok(())
    }

    fn enclosing_end(&self) -> u64 {
        self.frames
            .iter()
            .rev()
            .find_map(|frame| frame.end)
            .unwrap_or(self.file_end)
    }

    fn read_exact(&mut self, destination: &mut [u8], field: &str) -> Result<(), Error> {
        if let Err(source) = self.source.read_exact(destination) {
            self.failed = true;
            return Err(if source.kind() == std::io::ErrorKind::UnexpectedEof {
                invalid(format!("truncated {field}"))
            } else {
                Error::Io(source)
            });
        }
        self.position = self
            .position
            .checked_add(destination.len() as u64)
            .ok_or_else(|| invalid("DICOM reader position overflows"))?;
        Ok(())
    }
}

fn decode_tag(bytes: [u8; 4], encoding: Encoding) -> Tag {
    match encoding {
        Encoding::ExplicitBig => Tag(
            u16::from_be_bytes([bytes[0], bytes[1]]),
            u16::from_be_bytes([bytes[2], bytes[3]]),
        ),
        Encoding::ExplicitLittle | Encoding::ImplicitLittle => Tag::from_le_bytes(bytes),
    }
}

fn decode_u32(bytes: [u8; 4], encoding: Encoding) -> u32 {
    match encoding {
        Encoding::ExplicitBig => u32::from_be_bytes(bytes),
        Encoding::ExplicitLittle | Encoding::ImplicitLittle => u32::from_le_bytes(bytes),
    }
}

fn terminal_error() -> Error {
    invalid("DICOM reader cannot continue after a parse failure")
}
