use crate::core::limits::{ensure_within, MAX_DECODED_IMAGE_BYTES};
use crate::decode::jp2k::Jp2kColorSpace;
use crate::WsiError;

#[derive(Debug)]
pub(crate) struct Jp2kCodestreamInfo {
    pub image_width: u32,
    pub image_height: u32,
    pub components: Vec<j2k::J2kComponentInfo>,
    pub multiple_component_transform: bool,
}

#[cfg(test)]
pub(crate) fn parse_codestream_header(data: &[u8]) -> Result<Jp2kCodestreamInfo, WsiError> {
    let view = j2k::J2kView::parse(data).map_err(crate::decode::jp2k::codec_error)?;
    codestream_header_from_view(&view)
}

pub(crate) fn codestream_header_from_view(
    view: &j2k::J2kView<'_>,
) -> Result<Jp2kCodestreamInfo, WsiError> {
    let metadata = view
        .support_info()
        .ok_or_else(|| WsiError::Jp2k("missing strict J2K component metadata".into()))?;
    Ok(Jp2kCodestreamInfo {
        image_width: metadata.info.dimensions.0,
        image_height: metadata.info.dimensions.1,
        components: metadata.components.clone(),
        multiple_component_transform: matches!(
            metadata.info.colorspace,
            j2k_core::Colorspace::Ict | j2k_core::Colorspace::Rct
        ),
    })
}

pub(crate) fn effective_output_colorspace(
    header: &Jp2kCodestreamInfo,
    requested_colorspace: Jp2kColorSpace,
) -> Jp2kColorSpace {
    if header.multiple_component_transform {
        Jp2kColorSpace::Rgb
    } else {
        requested_colorspace
    }
}

/// j2k validates coding styles, quantization, packet organization and tile parts.
pub(crate) fn validate_pixel_contract(info: &Jp2kCodestreamInfo) -> Result<(), WsiError> {
    validate_decoded_size(info.image_width, info.image_height)?;
    validate_component_contract(info)
}

/// Bounds the RGB8 output of one decode: the whole image, or a region of it.
pub(crate) fn validate_decoded_size(width: u32, height: u32) -> Result<(), WsiError> {
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|n| n.checked_mul(3))
        .unwrap_or(u64::MAX);
    ensure_within("decoded JP2K image", decoded_bytes, MAX_DECODED_IMAGE_BYTES).map(drop)
}

pub(crate) fn validate_component_contract(info: &Jp2kCodestreamInfo) -> Result<(), WsiError> {
    if info.components.len() != 3 || info.components.iter().any(|c| c.bit_depth != 8 || c.signed) {
        return Err(WsiError::Jp2k(
            "WSI JP2K output requires three unsigned 8-bit components".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "jp2k_codestream/tests/adapter.rs"]
mod adapter_tests;
#[cfg(test)]
#[path = "jp2k_codestream/tests/reference.rs"]
mod reference;
