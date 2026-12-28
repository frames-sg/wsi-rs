use std::fs::File;
use std::io::{self, BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::{Deref, DerefMut};
use std::path::Path;

use flate2::{bufread::DeflateDecoder, write::DeflateEncoder, Compression};

use crate::error::invalid;
use crate::{
    read_file_meta, tags, uids, writer, Dataset, Encoding, Error, FileMeta, Preamble, ReadLimits,
    Tag,
};

const IMPLEMENTATION_UID: &str = "2.25.42219023559521029327676730108629200683";

#[derive(Clone, Debug, Default)]
pub struct FileMetaBuilder {
    class: Option<String>,
    instance: Option<String>,
    syntax: Option<String>,
}

impl FileMetaBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn media_storage_sop_class_uid(mut self, uid: impl Into<String>) -> Self {
        self.class = Some(uid.into());
        self
    }

    pub fn media_storage_sop_instance_uid(mut self, uid: impl Into<String>) -> Self {
        self.instance = Some(uid.into());
        self
    }

    pub fn transfer_syntax(mut self, uid: impl Into<String>) -> Self {
        self.syntax = Some(uid.into());
        self
    }

    pub fn build(self) -> Result<FileMeta, Error> {
        Ok(FileMeta {
            information_version: [0, 1],
            media_storage_sop_class_uid: self.class.unwrap_or_default(),
            media_storage_sop_instance_uid: self.instance.unwrap_or_default(),
            transfer_syntax_uid: self
                .syntax
                .ok_or_else(|| invalid("missing Transfer Syntax UID"))?,
            implementation_class_uid: IMPLEMENTATION_UID.into(),
            implementation_version_name: Some("WSI_DICOM_CORE".into()),
            source_application_entity_title: None,
        })
    }
}

impl FileMeta {
    pub fn media_storage_sop_class_uid(&self) -> &str {
        &self.media_storage_sop_class_uid
    }

    pub fn media_storage_sop_instance_uid(&self) -> &str {
        &self.media_storage_sop_instance_uid
    }

    pub fn transfer_syntax(&self) -> &str {
        &self.transfer_syntax_uid
    }
}

impl Dataset {
    /// Fills omitted SOP identifiers from the data set.
    pub fn with_meta(self, mut builder: FileMetaBuilder) -> Result<DicomFile, Error> {
        for (dest, tag) in [
            (&mut builder.class, tags::SOP_CLASS_UID),
            (&mut builder.instance, tags::SOP_INSTANCE_UID),
        ] {
            if dest.is_none() {
                if let Some(element) = self.get(tag) {
                    *dest = Some(element.to_str()?.into_owned());
                }
            }
        }
        Ok(self.with_exact_meta(builder.build()?))
    }

    pub fn with_exact_meta(self, meta: FileMeta) -> DicomFile {
        DicomFile {
            meta,
            dataset: self,
        }
    }
}

/// A Part 10 file with separate File Meta Information and data set.
#[derive(Clone, Debug, PartialEq)]
pub struct DicomFile {
    meta: FileMeta,
    dataset: Dataset,
}

impl Deref for DicomFile {
    type Target = Dataset;
    fn deref(&self) -> &Self::Target {
        &self.dataset
    }
}

impl DerefMut for DicomFile {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.dataset
    }
}

impl DicomFile {
    pub fn meta(&self) -> &FileMeta {
        &self.meta
    }

    pub fn meta_mut(&mut self) -> &mut FileMeta {
        &mut self.meta
    }

    pub fn into_inner(self) -> Dataset {
        self.dataset
    }

    fn prepare(&self, structural: bool) -> Result<PreparedFile<'_>, Error> {
        let uid = self.meta.transfer_syntax();
        let encoding = layout(uid)?;
        if !structural {
            for (tag, expected) in [
                (tags::SOP_CLASS_UID, self.meta.media_storage_sop_class_uid()),
                (
                    tags::SOP_INSTANCE_UID,
                    self.meta.media_storage_sop_instance_uid(),
                ),
            ] {
                if let Some(element) = self.get(tag) {
                    if element.to_str()? != expected {
                        return Err(invalid(format!(
                            "File Meta and data set identifiers differ at {tag}"
                        )));
                    }
                }
            }
        }
        let mut prefix = Vec::new();
        writer::write_meta(&mut prefix, &self.meta)?;
        let dataset = writer::prepare_dataset(&self.dataset, encoding, structural)?;
        Ok(PreparedFile {
            prefix,
            dataset,
            deflated: deflated(uid),
        })
    }

    pub fn write_all(&self, mut output: impl Write) -> Result<(), Error> {
        self.prepare(false)?.write_to(&mut output)
    }

    /// Validates the file before creating or truncating its destination.
    pub fn write_to_file(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        self.prepare(false)?.write_to_file(path.as_ref())
    }

    /// Writes negative fixtures with deliberately invalid attribute values or VRs.
    pub fn write_to_file_structural(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        self.prepare(true)?.write_to_file(path.as_ref())
    }
}

struct PreparedFile<'a> {
    prefix: Vec<u8>,
    dataset: writer::PreparedDataset<'a>,
    deflated: bool,
}

impl PreparedFile<'_> {
    fn write_to_file(self, path: &Path) -> Result<(), Error> {
        let mut file = BufWriter::new(File::create(path)?);
        self.write_to(&mut file)?;
        file.flush()?;
        Ok(())
    }

    fn write_to(self, output: &mut impl Write) -> Result<(), Error> {
        output.write_all(&self.prefix)?;
        if self.deflated {
            let mut stream = DeflateEncoder::new(output, Compression::default());
            self.dataset.write_to(&mut stream)?;
            stream.try_finish()?;
            let odd = stream.total_out() % 2 != 0;
            let output = stream.finish()?;
            if odd {
                output.write_all(&[0])?;
            }
            Ok(())
        } else {
            self.dataset.write_to(output)
        }
    }
}

fn deflated(uid: &str) -> bool {
    matches!(
        uid,
        uids::DEFLATED_EXPLICIT_VR_LITTLE_ENDIAN
            | uids::JPIP_REFERENCED_DEFLATE
            | uids::JPIPHTJ2K_REFERENCED_DEFLATE
    )
}

fn layout(uid: &str) -> Result<Encoding, Error> {
    if deflated(uid) {
        Ok(Encoding::ExplicitLittle)
    } else {
        Encoding::from_transfer_syntax(uid)
            .ok_or_else(|| Error::UnsupportedTransferSyntax(uid.to_owned()))
    }
}

pub fn open_file(path: impl AsRef<Path>) -> Result<DicomFile, Error> {
    OpenFileOptions::new().open_file(path)
}

#[derive(Clone, Copy, Debug)]
pub struct OpenFileOptions {
    preamble: Preamble,
    stop_tag: Option<Tag>,
    limits: ReadLimits,
    inspect: bool,
}

impl Default for OpenFileOptions {
    fn default() -> Self {
        Self {
            preamble: Preamble::Auto,
            stop_tag: None,
            limits: ReadLimits::default(),
            inspect: false,
        }
    }
}

impl OpenFileOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enables best-effort inspection of an already rejected encoding.
    /// Only for diagnostics alongside a separate raw byte check. Never use
    /// recovered values for rendering, export, or successful validation.
    pub fn inspect_invalid_encoding(mut self) -> Self {
        self.inspect = true;
        self
    }

    pub fn read_preamble(mut self, preamble: Preamble) -> Self {
        self.preamble = preamble;
        self
    }

    /// Stops before the first top-level attribute at or beyond this tag.
    pub fn read_until(mut self, tag: Tag) -> Self {
        self.stop_tag = Some(tag);
        self
    }

    pub fn limits(mut self, limits: ReadLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn open_file(self, path: impl AsRef<Path>) -> Result<DicomFile, Error> {
        self.from_seekable(File::open(path)?)
    }

    pub fn from_bytes(self, bytes: &[u8]) -> Result<DicomFile, Error> {
        self.from_seekable(Cursor::new(bytes))
    }

    /// Freezes the readable extent even if the file grows during parsing.
    pub fn from_limited_file(mut self, file: File, max_bytes: u64) -> Result<DicomFile, Error> {
        let len = file.metadata()?.len();
        if len > max_bytes {
            return Err(invalid("DICOM input exceeds the configured byte limit"));
        }
        self.limits.max_total_bytes = self.limits.max_total_bytes.min(max_bytes);
        self.from_seekable(LimitedFile {
            file,
            len,
            position: 0,
        })
    }

    pub fn from_seekable(self, source: impl Read + Seek) -> Result<DicomFile, Error> {
        // WHY: file-meta validation seeks back to the data set after checking
        // EOF. Keep its discarded read-ahead small while batching the headers.
        let mut header = BufReader::with_capacity(512, source);
        let meta = read_file_meta(&mut header, self.preamble)?;
        let reader = BufReader::new(header.into_inner());
        let uid = meta.transfer_syntax();
        let encoding = layout(uid)?;
        let dataset = if deflated(uid) {
            let decoder =
                DeflateDecoder::new(reader).take(self.limits.max_total_bytes.saturating_add(1));
            let mut stream = crate::Reader::inflated(
                BufReader::new(decoder),
                self.limits.max_depth,
                self.limits.max_total_bytes,
            );
            stream.inspect = self.inspect;
            crate::read_dataset::materialize(
                stream,
                self.stop_tag,
                self.limits,
                crate::CharacterSet::default(),
            )?
        } else {
            let mut stream = crate::Reader::new(reader, encoding, self.limits.max_depth)?;
            stream.inspect = self.inspect;
            crate::read_dataset::materialize(
                stream,
                self.stop_tag,
                self.limits,
                crate::CharacterSet::default(),
            )?
        };
        Ok(dataset.with_exact_meta(meta))
    }
}

struct LimitedFile {
    file: File,
    len: u64,
    position: u64,
}

impl Read for LimitedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (&mut self.file)
            .take(self.len.saturating_sub(self.position))
            .read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for LimitedFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let position = match position {
            SeekFrom::End(delta) => {
                SeekFrom::Start(self.len.checked_add_signed(delta).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid file offset")
                })?)
            }
            other => other,
        };
        self.position = self.file.seek(position)?;
        Ok(self.position)
    }
}
