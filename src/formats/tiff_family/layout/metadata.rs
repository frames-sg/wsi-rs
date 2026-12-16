//! Lenient readers for the vendor metadata text stored in TIFF tags:
//! `key=value` descriptions, associated-image descriptions, XML attributes
//! and base64 barcodes.

use std::str::FromStr;

use base64::prelude::BASE64_STANDARD;
use base64::Engine;

use crate::decode::xml::XmlNode;

/// Trimmed `(key, value)` of each `key=value` entry, split at its first `=`.
/// Entries without `=` or with an empty key are skipped; a value may be empty.
pub(super) fn key_value_entries<'a>(
    entries: impl Iterator<Item = &'a str>,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    entries.filter_map(|entry| {
        let (key, value) = entry.split_once('=')?;
        let key = key.trim();
        (!key.is_empty()).then_some((key, value.trim()))
    })
}

/// `"label"` or `"macro"` when an ImageDescription names that associated
/// image, in any letter case.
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

/// Attribute `name` of `node` parsed as `T`, or `None` when it is absent or
/// does not parse.
pub(super) fn parsed_attr<T: FromStr>(node: &XmlNode, name: &str) -> Option<T> {
    node.attr(name)?.parse().ok()
}

/// Standard base64 `encoded` decoded to UTF-8 text, as vendors store
/// barcodes; `None` when it is not base64 or not UTF-8.
pub(super) fn base64_text(encoded: &str) -> Option<String> {
    String::from_utf8(BASE64_STANDARD.decode(encoded).ok()?).ok()
}
