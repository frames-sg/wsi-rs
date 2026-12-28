use std::io::{BufRead, Seek};
use std::mem;

use crate::error::invalid;
use crate::{
    dictionary_vrs, tags, CharacterSet, Dataset, Element, Encoding, Error, Event, Length,
    PixelSequence, PrimitiveValue, Reader, Sequence, Tag, Value, Vr,
};

/// Resource limits applied before materializing a data set.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadLimits {
    pub max_depth: usize,
    pub max_elements: usize,
    pub max_value_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_depth: 64,
            max_elements: 2_000_000,
            max_value_bytes: 1024 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// Materializes the data set at the source's current position.
///
/// A top-level `stop_tag` stops before the first element at or after that tag.
pub fn read_dataset<R: BufRead + Seek>(
    source: R,
    encoding: Encoding,
    stop_tag: Option<Tag>,
    limits: ReadLimits,
) -> Result<Dataset, Error> {
    read_dataset_with_charset(source, encoding, stop_tag, limits, CharacterSet::default())
}

/// Reads a nested data set which inherits its parent's character repertoire.
pub fn read_dataset_with_charset<R: BufRead + Seek>(
    source: R,
    encoding: Encoding,
    stop_tag: Option<Tag>,
    limits: ReadLimits,
    charset: CharacterSet,
) -> Result<Dataset, Error> {
    let reader = Reader::new(source, encoding, limits.max_depth)?;
    materialize(reader, stop_tag, limits, charset)
}

pub(crate) fn materialize<R: BufRead>(
    mut reader: Reader<R>,
    stop_tag: Option<Tag>,
    limits: ReadLimits,
    charset: CharacterSet,
) -> Result<Dataset, Error> {
    validate_limits(limits)?;
    let mut budget = Budget::new(limits);
    let mut state = DatasetState::new(Context {
        charset,
        ..Context::default()
    });
    let mut containers = Vec::new();

    loop {
        let at_root = reader.at_root();
        let Some(event) = reader.advance()? else {
            break;
        };
        let event_tag = match event {
            Event::Element { tag, .. } | Event::SequenceStart { tag, .. } => Some(tag),
            Event::PixelSequenceStart { .. } => Some(tags::PIXEL_DATA),
            _ => None,
        };
        if at_root
            && stop_tag
                .zip(event_tag)
                .is_some_and(|(stop, tag)| tag >= stop)
        {
            break;
        }

        match event {
            Event::Element { tag, vr, len, .. } => {
                budget.element()?;
                budget.value(len)?;
                let value_encoding = reader.encoding();
                let mut bytes = reader.read_owned()?;

                let vr = if value_encoding == Encoding::ImplicitLittle {
                    resolve_vr(tag, vr, &state)
                } else {
                    vr
                };
                let code_extension_vm = if vr.uses_specific_character_set() && bytes.contains(&0x1b)
                {
                    let delimiters = if vr.is_multi_text() {
                        bytes.iter().filter(|&&b| b == 0x5c).count()
                    } else {
                        0
                    };
                    std::num::NonZeroU32::new(delimiters as u32 + 1)
                } else {
                    None
                };
                if tag == tags::SPECIFIC_CHARACTER_SET {
                    state.context.charset = match CharacterSet::from_bytes(&bytes) {
                        Ok(charset) => charset,
                        Err(_) if reader.inspect => CharacterSet::default(),
                        Err(error) => return Err(error),
                    };
                } else if vr.uses_specific_character_set() {
                    let decoded = match state.context.charset.decode(&bytes) {
                        Ok(text) => text,
                        // WHY: keep each offending byte visible to attribute checks after
                        // the raw encoding validator has rejected the stream.
                        Err(_) if reader.inspect => bytes.iter().copied().map(char::from).collect(),
                        Err(error) => return Err(error),
                    };
                    budget.expansion(bytes.len(), decoded.len())?;
                    bytes = decoded.into_bytes();
                }
                budget.text_structure(vr, &bytes)?;
                let primitive = PrimitiveValue::from_bytes(vr, bytes, value_encoding)?;
                state.observe(tag, &primitive);
                let mut element =
                    Element::new_with_len(tag, vr, Length(len), Value::Primitive(primitive));
                element.code_extension_vm = code_extension_vm;
                state.dataset.put(element);
            }
            Event::SequenceStart { tag, vr, len } => {
                budget.element()?;
                let inherited = state.context;
                containers
                    .try_reserve(1)
                    .map_err(|_| invalid("cannot allocate DICOM Sequence stack"))?;
                containers.push(Container::Sequence {
                    tag,
                    // WHY: undefined-length UN carries a Sequence in the typed data set.
                    // The raw event retains the encoded VR for diagnostics.
                    vr: if vr == Vr::UN && len == u32::MAX {
                        Vr::SQ
                    } else {
                        vr
                    },
                    len: Length(len),
                    parent: mem::replace(&mut state, DatasetState::new(inherited)),
                    inherited,
                    items: Vec::new(),
                    item_open: false,
                });
            }
            Event::ItemStart { .. } => {
                budget.element()?;
                let Container::Sequence {
                    inherited,
                    item_open,
                    ..
                } = containers
                    .last_mut()
                    .ok_or_else(|| invalid("DICOM Item occurs outside a Sequence"))?
                else {
                    return Err(invalid("DICOM Item occurs inside Pixel Data"));
                };
                if *item_open {
                    return Err(invalid("DICOM Sequence contains overlapping Items"));
                }
                state = DatasetState::new(*inherited);
                *item_open = true;
            }
            Event::ItemEnd => {
                let Container::Sequence {
                    items, item_open, ..
                } = containers
                    .last_mut()
                    .ok_or_else(|| invalid("DICOM Item end occurs outside a Sequence"))?
                else {
                    return Err(invalid("DICOM Item end occurs inside Pixel Data"));
                };
                if !mem::replace(item_open, false) {
                    return Err(invalid("DICOM Item end has no open Item"));
                }
                items
                    .try_reserve(1)
                    .map_err(|_| invalid("cannot allocate DICOM Sequence Item"))?;
                items.push(mem::take(&mut state.dataset));
            }
            Event::SequenceEnd => match containers.pop() {
                Some(Container::Sequence {
                    tag,
                    vr,
                    len,
                    mut parent,
                    items,
                    item_open,
                    ..
                }) => {
                    if item_open {
                        return Err(invalid("DICOM Sequence ended inside an Item"));
                    }
                    let value = Value::Sequence(Sequence::new(items, len));
                    parent
                        .dataset
                        .put(Element::new_with_len(tag, vr, len, value));
                    state = parent;
                }
                Some(Container::Pixel {
                    vr,
                    mut parent,
                    offset_table,
                    fragments,
                }) => {
                    let offsets = offset_table.unwrap_or_default();
                    parent.dataset.put(Element::new_with_len(
                        tags::PIXEL_DATA,
                        vr,
                        Length::UNDEFINED,
                        Value::PixelSequence(PixelSequence::new(offsets, fragments)),
                    ));
                    state = parent;
                }
                None => return Err(invalid("DICOM Sequence end has no open Sequence")),
            },
            Event::PixelSequenceStart { vr, .. } => {
                budget.element()?;
                let inherited = state.context;
                containers
                    .try_reserve(1)
                    .map_err(|_| invalid("cannot allocate DICOM Pixel Data stack"))?;
                containers.push(Container::Pixel {
                    vr,
                    parent: mem::replace(&mut state, DatasetState::new(inherited)),
                    offset_table: None,
                    fragments: Vec::new(),
                });
            }
            Event::Fragment { len, .. } => {
                budget.element()?;
                budget.value(len)?;
                let fragment_encoding = reader.encoding();
                let bytes = reader.read_owned()?;
                let Container::Pixel {
                    offset_table,
                    fragments,
                    ..
                } = containers
                    .last_mut()
                    .ok_or_else(|| invalid("DICOM Fragment occurs outside Pixel Data"))?
                else {
                    return Err(invalid("DICOM Fragment occurs inside a Sequence"));
                };
                if offset_table.is_none() {
                    if !bytes.len().is_multiple_of(4) {
                        return Err(invalid(
                            "DICOM Basic Offset Table length is not a multiple of four",
                        ));
                    }
                    let mut offsets = Vec::new();
                    offsets
                        .try_reserve_exact(bytes.len() / 4)
                        .map_err(|_| invalid("cannot allocate DICOM Basic Offset Table"))?;
                    let (chunks, remainder) = bytes.as_chunks::<4>();
                    debug_assert!(remainder.is_empty());
                    offsets.extend(chunks.iter().map(|&bytes| {
                        if fragment_encoding == Encoding::ExplicitBig {
                            u32::from_be_bytes(bytes)
                        } else {
                            u32::from_le_bytes(bytes)
                        }
                    }));
                    *offset_table = Some(offsets);
                } else if bytes.is_empty() {
                    if !reader.inspect {
                        return Err(invalid("empty DICOM pixel fragment"));
                    }
                } else {
                    fragments
                        .try_reserve(1)
                        .map_err(|_| invalid("cannot allocate DICOM Fragment"))?;
                    fragments.push(bytes);
                }
            }
        }
    }

    if !containers.is_empty() {
        return Err(invalid("DICOM data set stopped inside a container"));
    }
    Ok(state.dataset)
}

enum Container {
    Sequence {
        tag: Tag,
        vr: Vr,
        len: Length,
        parent: DatasetState,
        inherited: Context,
        items: Vec<Dataset>,
        item_open: bool,
    },
    Pixel {
        vr: Vr,
        parent: DatasetState,
        offset_table: Option<Vec<u32>>,
        fragments: Vec<Vec<u8>>,
    },
}

struct DatasetState {
    dataset: Dataset,
    context: Context,
}

impl DatasetState {
    fn new(context: Context) -> Self {
        Self {
            dataset: Dataset::new(),
            context,
        }
    }

    fn observe(&mut self, tag: Tag, value: &PrimitiveValue) {
        let Some(value) = single_u16(value) else {
            return;
        };
        if tag == tags::PIXEL_REPRESENTATION {
            self.context.pixel_representation = Some(value);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Context {
    charset: CharacterSet,
    pixel_representation: Option<u16>,
}

fn single_u16(value: &PrimitiveValue) -> Option<u16> {
    match value {
        PrimitiveValue::U16(values) if values.len() == 1 => Some(values[0]),
        _ => None,
    }
}

fn resolve_vr(tag: Tag, vr: Vr, state: &DatasetState) -> Vr {
    if vr != Vr::UN {
        return vr;
    }
    if !tag.0.is_multiple_of(2) && (0x0010..=0x00ff).contains(&tag.1) {
        return Vr::LO;
    }
    let possible = dictionary_vrs(tag);
    if possible == [Vr::US, Vr::SS] {
        return match state.context.pixel_representation {
            Some(0) => Vr::US,
            Some(1) => Vr::SS,
            _ => Vr::UN,
        };
    }
    if tag == tags::PIXEL_DATA {
        return Vr::OW;
    }
    if possible.contains(&Vr::OW) {
        return Vr::OW;
    }
    Vr::UN
}

struct Budget {
    limits: ReadLimits,
    elements: usize,
    total: u64,
}

impl Budget {
    const fn new(limits: ReadLimits) -> Self {
        Self {
            limits,
            elements: 0,
            total: 0,
        }
    }

    fn element(&mut self) -> Result<(), Error> {
        self.elements = self
            .elements
            .checked_add(1)
            .ok_or_else(|| invalid("DICOM element count overflows"))?;
        if self.elements > self.limits.max_elements {
            return Err(invalid(format!(
                "DICOM data set exceeds {} elements",
                self.limits.max_elements
            )));
        }
        Ok(())
    }

    fn value(&mut self, bytes: u32) -> Result<(), Error> {
        let bytes = u64::from(bytes);
        if bytes > self.limits.max_value_bytes {
            return Err(invalid(format!(
                "DICOM value has {bytes} bytes, exceeding max_value_bytes={}",
                self.limits.max_value_bytes
            )));
        }
        self.add_total(bytes)
    }

    fn expansion(&mut self, encoded: usize, decoded: usize) -> Result<(), Error> {
        if decoded as u64 > self.limits.max_value_bytes {
            return Err(invalid(format!(
                "decoded DICOM value has {decoded} bytes, exceeding max_value_bytes={}",
                self.limits.max_value_bytes
            )));
        }
        if decoded > encoded {
            self.add_total((decoded - encoded) as u64)?;
        }
        Ok(())
    }

    fn text_structure(&mut self, vr: Vr, bytes: &[u8]) -> Result<(), Error> {
        if !vr.is_multi_text() || !bytes.contains(&b'\\') {
            return Ok(());
        }
        let values = bytes.iter().filter(|&&byte| byte == b'\\').count() + 1;
        let retained = values
            .checked_mul(mem::size_of::<String>())
            .ok_or_else(|| invalid("DICOM text value storage overflows"))?;
        self.add_total(retained as u64)
    }

    fn add_total(&mut self, bytes: u64) -> Result<(), Error> {
        self.total = self
            .total
            .checked_add(bytes)
            .ok_or_else(|| invalid("DICOM retained value bytes overflow"))?;
        if self.total > self.limits.max_total_bytes {
            return Err(invalid(format!(
                "DICOM data set exceeds max_total_bytes={}",
                self.limits.max_total_bytes
            )));
        }
        Ok(())
    }
}

fn validate_limits(limits: ReadLimits) -> Result<(), Error> {
    if limits.max_depth == 0
        || limits.max_elements == 0
        || limits.max_value_bytes == 0
        || limits.max_total_bytes == 0
    {
        return Err(invalid("DICOM read limits must be nonzero"));
    }
    Ok(())
}
