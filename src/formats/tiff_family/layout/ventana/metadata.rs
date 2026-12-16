use memchr::memmem;

use super::*;

// ── Detection helper ────────────────────────────────────────────────

/// Check if an IFD has an XMP tag containing `<iScan`.
pub(super) fn has_iscan_xmp(container: &TiffContainer, ifd_id: IfdId) -> bool {
    // Try get_string first (type ASCII), fall back to get_bytes (type BYTE/Undefined).
    if let Ok(s) = container.get_string(ifd_id, tags::XMP) {
        return s.contains("iScan");
    }
    container
        .get_bytes(ifd_id, tags::XMP)
        .is_ok_and(|bytes| memmem::find(bytes, b"iScan").is_some())
}

// ── XMP parsing ─────────────────────────────────────────────────────

/// The iScan element of the first top-level IFD whose XMP tag holds one.
/// The tag is searched as raw bytes whatever its type: an ASCII tag's text is
/// a prefix of them, so it yields the same element start and attributes.
pub(super) fn find_xmp_string(container: &TiffContainer) -> Option<String> {
    container.top_ifds().iter().find_map(|&ifd_id| {
        extract_iscan_fragment_bytes(container.get_bytes(ifd_id, tags::XMP).ok()?)
    })
}

/// Parse iScan attributes into vendor properties.
pub(super) fn parse_iscan_properties(xmp: &str, properties: &mut Properties) {
    for (key, value) in parse_iscan_attributes(xmp) {
        if !value.is_empty() {
            properties.insert(format!("ventana.{key}"), value);
        }
    }

    if let Some(mag) = properties
        .get("ventana.Magnification")
        .map(|s| s.to_string())
    {
        if let Ok(power) = mag.parse::<f64>() {
            if power.is_finite() && power > 0.0 && power <= u32::MAX as f64 {
                properties.insert("openslide.objective-power", format!("{}", power as u32));
            }
        }
    }
    if let Some(res) = properties.get("ventana.ScanRes").map(|s| s.to_string()) {
        if res
            .parse::<f64>()
            .is_ok_and(|value| value.is_finite() && value > 0.0)
        {
            properties.insert("openslide.mpp-x", res.clone());
            properties.insert("openslide.mpp-y", res);
        }
    }
}

fn parse_iscan_attributes(xmp: &str) -> Vec<(String, String)> {
    let start = match xmp.find("<iScan") {
        Some(pos) => pos + "<iScan".len(),
        None => return Vec::new(),
    };
    let end = match xmp[start..].find('>') {
        Some(pos) => start + pos,
        None => return Vec::new(),
    };
    let mut attrs = Vec::new();
    let mut rest = xmp[start..end].trim();

    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with('/') {
            break;
        }
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let key = rest[..eq_idx].trim();
        if key.is_empty() {
            break;
        }
        let mut value_rest = rest[eq_idx + 1..].trim_start();
        let Some(quote) = value_rest.chars().next() else {
            break;
        };
        if quote != '"' && quote != '\'' {
            break;
        }
        value_rest = &value_rest[quote.len_utf8()..];
        let Some(close_idx) = value_rest.find(quote) else {
            break;
        };
        attrs.push((key.to_string(), value_rest[..close_idx].to_string()));
        rest = &value_rest[close_idx + quote.len_utf8()..];
    }

    attrs
}

// ── EncodeInfo XML discovery ────────────────────────────────────────

/// Search IFD data for `<EncodeInfo>` XML containing the tile layout.
/// Ventana stores this in one of the IFDs (typically as XMP or ImageDescription,
/// or sometimes embedded in the strip/tile data). We search all IFDs for any
/// tag payload that contains an `EncodeInfo` fragment.
pub(super) fn find_encode_info_xml(container: &TiffContainer) -> Result<String, TiffParseError> {
    for &ifd_id in container.top_ifds() {
        for &tag in &[tags::IMAGE_DESCRIPTION, tags::XMP] {
            if let Ok(bytes) = container.get_bytes(ifd_id, tag) {
                if let Some(xml) = extract_encode_info_bytes(bytes) {
                    return Ok(xml);
                }
            }
        }
    }
    Err(TiffParseError::Structure(
        "Ventana BIF: no EncodeInfo XML found".into(),
    ))
}

/// Extract `<EncodeInfo ...>...</EncodeInfo>` from raw tag bytes.
pub(super) fn extract_encode_info_bytes(bytes: &[u8]) -> Option<String> {
    const END_TAG: &[u8] = b"</EncodeInfo>";
    let fragment = &bytes[memmem::find(bytes, b"<EncodeInfo")?..];
    let end = memmem::find(fragment, END_TAG)? + END_TAG.len();
    Some(String::from_utf8_lossy(&fragment[..end]).into_owned())
}

/// Extract `<iScan .../>` or `<iScan ...></iScan>` from raw tag bytes.
pub(super) fn extract_iscan_fragment_bytes(bytes: &[u8]) -> Option<String> {
    const END_TAG: &[u8] = b"</iScan>";
    let fragment = &bytes[memmem::find(bytes, b"<iScan")?..];
    let end = memmem::find(fragment, b"/>")
        .map(|pos| pos + 2)
        .or_else(|| memmem::find(fragment, END_TAG).map(|pos| pos + END_TAG.len()))?;
    Some(String::from_utf8_lossy(&fragment[..end]).into_owned())
}
