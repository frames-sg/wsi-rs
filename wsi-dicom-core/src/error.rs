use std::{fmt, io};

/// Failures while reading a DICOM stream.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The underlying reader failed.
    Io(io::Error),
    /// The input is malformed, truncated, or exceeds a parsing limit.
    InvalidData(String),
    /// The declared transfer syntax has no supported file layout.
    UnsupportedTransferSyntax(String),
}

impl From<io::Error> for Error {
    fn from(source: io::Error) -> Self {
        Self::Io(source)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(source) => source.fmt(f),
            Self::InvalidData(message) => f.write_str(message),
            Self::UnsupportedTransferSyntax(uid) => write!(f, "unsupported transfer syntax {uid}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(source) => Some(source),
            Self::InvalidData(_) | Self::UnsupportedTransferSyntax(_) => None,
        }
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidData(message.into())
}
