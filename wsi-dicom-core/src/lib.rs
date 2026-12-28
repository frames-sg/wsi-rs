#![forbid(unsafe_code)]

mod charset;
mod dataset;
mod dictionary;
mod error;
mod file;
mod file_meta;
mod header;
mod primitive;
mod read_dataset;
mod reader;
mod tag;
mod vr;
mod writer;

pub use charset::CharacterSet;
pub use dataset::{Dataset, Element, ElementHeader, Length, PixelSequence, Sequence, Value};
pub use dictionary::{dictionary_vrs, is_transfer_syntax, keyword, tag_by_keyword, tags, uids};
pub use error::Error;
pub use file::{open_file, DicomFile, FileMetaBuilder, OpenFileOptions};
pub use file_meta::{read_file_meta, read_transfer_syntax, FileMeta, Preamble};
pub use header::{ExplicitHeader, HeaderError};
pub use primitive::PrimitiveValue;
pub use read_dataset::{read_dataset, read_dataset_with_charset, ReadLimits};
pub use reader::{Encoding, Event, FileOffset, Reader};
pub use tag::Tag;
pub use vr::Vr;
pub use writer::{
    write_dataset, write_dataset_structural, write_dataset_with_encoding, write_file_meta,
    write_meta, write_primitive_element, write_primitive_value,
};
