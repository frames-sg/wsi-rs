//! Reading the IFD tags most vendor interpreters share, and the tile sources,
//! pyramid levels and associated images built from them. Which IFDs become
//! levels and which JPEG tables they decode with stays with each vendor.

use std::collections::HashMap;

use crate::core::types::{AssociatedImage, Compression, Level, SampleType};
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};

use super::common::{
    associated_channels, averaged_downsample, compression_from_tag, ensure_supported_compression,
    regular_tiff_level, stripped_tile_source, TiledIfdDescriptor,
};
use super::{TileSource, TileSourceKey};

/// Whether the IFD carries a TileWidth tag, which marks it as tiled.
pub(super) fn is_tiled(container: &TiffContainer, ifd_id: IfdId) -> bool {
    container
        .ifd_by_id(ifd_id)
        .is_ok_and(|ifd| ifd.tags.contains_key(&tags::TILE_WIDTH))
}

/// `(ImageWidth, ImageLength)` of an IFD, or `None` when either is missing,
/// unreadable or zero.
pub(super) fn nonzero_dimensions(container: &TiffContainer, ifd_id: IfdId) -> Option<(u64, u64)> {
    let width = container.get_u64(ifd_id, tags::IMAGE_WIDTH).ok()?;
    let height = container.get_u64(ifd_id, tags::IMAGE_LENGTH).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// Image dimensions clamped to the `u32` range of associated images.
pub(super) fn saturating_dimensions((width, height): (u64, u64)) -> (u32, u32) {
    (
        u32::try_from(width).unwrap_or(u32::MAX),
        u32::try_from(height).unwrap_or(u32::MAX),
    )
}

/// Compression of an IFD, uncompressed when the tag is missing or unreadable.
pub(super) fn compression_or_none(container: &TiffContainer, ifd_id: IfdId) -> Compression {
    compression_from_tag(container.get_u32(ifd_id, tags::COMPRESSION).unwrap_or(1))
}

/// Compression of an IFD that must declare one the TIFF pixel reader decodes.
pub(super) fn supported_compression(
    vendor: &str,
    container: &TiffContainer,
    ifd_id: IfdId,
) -> Result<Compression, TiffParseError> {
    let compression = compression_from_tag(container.get_u32(ifd_id, tags::COMPRESSION)?);
    ensure_supported_compression(vendor, compression)?;
    Ok(compression)
}

/// JPEGTables (tag 347) of an IFD, when present and readable.
pub(super) fn jpeg_tables(container: &TiffContainer, ifd_id: IfdId) -> Option<Vec<u8>> {
    container
        .get_bytes(ifd_id, tags::JPEG_TABLES)
        .ok()
        .map(<[u8]>::to_vec)
}

/// StripOffsets and StripByteCounts of an IFD, each empty when missing or
/// unreadable.
pub(super) fn strip_tables(container: &TiffContainer, ifd_id: IfdId) -> (Vec<u64>, Vec<u64>) {
    let table = |tag| {
        container
            .get_u64_array(ifd_id, tag)
            .map(<[u64]>::to_vec)
            .unwrap_or_default()
    };
    (table(tags::STRIP_OFFSETS), table(tags::STRIP_BYTE_COUNTS))
}

/// A tiled IFD as a tile source that decodes with the IFD's own JPEG tables.
pub(super) fn tiled_source(
    container: &TiffContainer,
    ifd_id: IfdId,
    compression: Compression,
) -> TileSource {
    TileSource::TiledIfd {
        ifd_id,
        jpeg_tables: jpeg_tables(container, ifd_id),
        compression,
    }
}

/// A stripped IFD as a tile source. Unlike [`stripped_tile_source`], missing
/// or unreadable strip tables are recorded as empty instead of failing the
/// open.
pub(super) fn lenient_stripped_source(
    container: &TiffContainer,
    ifd_id: IfdId,
    compression: Compression,
    jpeg_tables: Option<Vec<u8>>,
) -> TileSource {
    let (strip_offsets, strip_byte_counts) = strip_tables(container, ifd_id);
    TileSource::Stripped {
        ifd_id,
        jpeg_tables,
        compression,
        strip_offsets,
        strip_byte_counts,
    }
}

/// Levels and plane-0 tile sources of a pyramid of regularly tiled IFDs,
/// ordered full resolution first. A level's downsample is its averaged size
/// ratio to the first; `jpeg_tables` picks the tables its tiles decode with.
pub(super) fn regular_pyramid(
    vendor: &str,
    tiled: &[TiledIfdDescriptor],
    jpeg_tables: impl Fn(&TiledIfdDescriptor) -> Option<Vec<u8>>,
) -> Result<(Vec<Level>, HashMap<TileSourceKey, TileSource>), TiffParseError> {
    let mut levels = Vec::with_capacity(tiled.len());
    let mut tile_sources = HashMap::with_capacity(tiled.len());
    for (index, ifd) in tiled.iter().enumerate() {
        let downsample = if index == 0 {
            1.0
        } else {
            averaged_downsample((tiled[0].width, tiled[0].height), (ifd.width, ifd.height))
        };
        levels.push(regular_tiff_level(
            vendor,
            ifd.width,
            ifd.height,
            ifd.tile_width,
            ifd.tile_height,
            downsample,
        )?);
        tile_sources.insert(
            TileSourceKey::plane0(index as u32),
            TileSource::TiledIfd {
                ifd_id: ifd.ifd_id,
                jpeg_tables: jpeg_tables(ifd),
                compression: ifd.compression,
            },
        );
    }
    Ok((levels, tile_sources))
}

/// Registers stripped IFD `ifd_id` as the 8-bit associated image `name`,
/// for vendors that validate associated images up front: a missing size,
/// compression or strip table, a side beyond `u32` and an unsupported
/// compression are errors. An image with a zero side is skipped.
pub(super) fn insert_stripped_associated(
    vendor: &str,
    container: &TiffContainer,
    ifd_id: IfdId,
    name: &str,
    images: &mut HashMap<String, AssociatedImage>,
    sources: &mut HashMap<String, TileSource>,
) -> Result<(), TiffParseError> {
    let width = u32::try_from(container.get_u64(ifd_id, tags::IMAGE_WIDTH)?)
        .map_err(|_| TiffParseError::Structure(format!("{vendor} {name} width exceeds u32")))?;
    let height = u32::try_from(container.get_u64(ifd_id, tags::IMAGE_LENGTH)?)
        .map_err(|_| TiffParseError::Structure(format!("{vendor} {name} height exceeds u32")))?;
    if width == 0 || height == 0 {
        return Ok(());
    }
    let compression = supported_compression(vendor, container, ifd_id)?;
    images.insert(
        name.to_owned(),
        AssociatedImage::new(
            (width, height),
            SampleType::Uint8,
            associated_channels(container, ifd_id),
        ),
    );
    sources.insert(
        name.to_owned(),
        stripped_tile_source(container, ifd_id, compression)?,
    );
    Ok(())
}
