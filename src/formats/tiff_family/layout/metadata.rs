//! Lenient readers for vendor metadata text in TIFF tags.

use std::str::FromStr;

use base64::prelude::BASE64_STANDARD;
use base64::Engine;

use crate::decode::xml::XmlNode;

/// Skips entries with no `=` or an empty key, but keeps empty values.
pub(super) fn key_value_entries<'a>(
    entries: impl Iterator<Item = &'a str>,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    entries.filter_map(|entry| {
        let (key, value) = entry.split_once('=')?;
        let key = key.trim();
        (!key.is_empty()).then_some((key, value.trim()))
    })
}

pub(super) fn label_or_macro(description: &str) -> Option<&'static str> {
    let lower = description.to_ascii_lowercase();
    if lower.contains("label") {
        Some("label")
    } else if lower.contains("macro") {
        Some("macro")
    } else {
        None
    }
}

pub(super) fn parsed_attr<T: FromStr>(node: &XmlNode, name: &str) -> Option<T> {
    node.attr(name)?.parse().ok()
}

/// Vendors store barcodes as base64-encoded UTF-8.
pub(super) fn base64_text(encoded: &str) -> Option<String> {
    String::from_utf8(BASE64_STANDARD.decode(encoded).ok()?).ok()
}
