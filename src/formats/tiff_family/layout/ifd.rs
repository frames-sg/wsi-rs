//! Shared IFD readers and builders. Each vendor chooses its level IFDs and JPEG
//! tables.

use std::collections::HashMap;

use crate::core::types::{AssociatedImage, Compression, Level, SampleType};
use crate::formats::tiff_family::container::{tags, TiffContainer};
use crate::formats::tiff_family::error::{IfdId, TiffParseError};

use super::common::{
    associated_channels, averaged_downsample, compression_from_tag, ensure_supported_compression,
    regular_tiff_level, TiledIfdDescriptor,
};
use super::{TileSource, TileSourceKey};

pub(super) fn is_tiled(container: &TiffContainer, ifd_id: IfdId) -> bool {
    container
        .ifd_by_id(ifd_id)
        .is_ok_and(|ifd| ifd.tags.contains_key(&tags::TILE_WIDTH))
}

pub(super) fn nonzero_dimensions(container: &TiffContainer, ifd_id: IfdId) -> Option<(u64, u64)> {
    let width = container.get_u64(ifd_id, tags::IMAGE_WIDTH).ok()?;
    let height = container.get_u64(ifd_id, tags::IMAGE_LENGTH).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

pub(super) fn saturating_dimensions((width, height): (u64, u64)) -> (u32, u32) {
    (
        u32::try_from(width).unwrap_or(u32::MAX),
        u32::try_from(height).unwrap_or(u32::MAX),
    )
}

pub(super) fn compression_or_none(container: &TiffContainer, ifd_id: IfdId) -> Compression {
    compression_from_tag(container.get_u32(ifd_id, tags::COMPRESSION).unwrap_or(1))
}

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

pub(super) fn strip_tables(container: &TiffContainer, ifd_id: IfdId) -> (Vec<u64>, Vec<u64>) {
    let table = |tag| {
        container
            .get_u64_array(ifd_id, tag)
            .map(<[u64]>::to_vec)
            .unwrap_or_default()
    };
    (table(tags::STRIP_OFFSETS), table(tags::STRIP_BYTE_COUNTS))
}

pub(super) fn tiled_ifd_descriptor(
    container: &TiffContainer,
    ifd_id: IfdId,
    compression: Compression,
) -> Result<TiledIfdDescriptor, TiffParseError> {
    Ok(TiledIfdDescriptor {
        ifd_id,
        width: container.get_u64(ifd_id, tags::IMAGE_WIDTH)?,
        height: container.get_u64(ifd_id, tags::IMAGE_LENGTH)?,
        tile_width: container.get_u32(ifd_id, tags::TILE_WIDTH)?,
        tile_height: container.get_u32(ifd_id, tags::TILE_LENGTH)?,
        compression,
        jpeg_tables: jpeg_tables(container, ifd_id),
    })
}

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

fn stripped_tile_source(
    container: &TiffContainer,
    ifd_id: IfdId,
    compression: Compression,
) -> Result<TileSource, TiffParseError> {
    Ok(TileSource::Stripped {
        ifd_id,
        jpeg_tables: jpeg_tables(container, ifd_id),
        compression,
        strip_offsets: container
            .get_u64_array(ifd_id, tags::STRIP_OFFSETS)?
            .to_vec(),
        strip_byte_counts: container
            .get_u64_array(ifd_id, tags::STRIP_BYTE_COUNTS)?
            .to_vec(),
    })
}

/// Unlike [`stripped_tile_source`], records missing or unreadable strip tables as
/// empty instead of failing the open. JPEG images without their own JPEGTables use
/// `fallback_tables`, and other codecs keep none.
pub(super) fn lenient_stripped_source(
    container: &TiffContainer,
    ifd_id: IfdId,
    compression: Compression,
    fallback_tables: Option<&[u8]>,
) -> TileSource {
    let jpeg_tables = if compression == Compression::Jpeg {
        jpeg_tables(container, ifd_id).or_else(|| fallback_tables.map(<[u8]>::to_vec))
    } else {
        None
    };
    let (strip_offsets, strip_byte_counts) = strip_tables(container, ifd_id);
    TileSource::Stripped {
        ifd_id,
        jpeg_tables,
        compression,
        strip_offsets,
        strip_byte_counts,
    }
}

/// `tiled` is the caller's own tile tag check, which differs between vendors.
pub(super) fn associated_source(
    container: &TiffContainer,
    ifd_id: IfdId,
    compression: Compression,
    tiled: bool,
) -> TileSource {
    if tiled {
        tiled_source(container, ifd_id, compression)
    } else {
        lenient_stripped_source(container, ifd_id, compression, None)
    }
}

/// Expects `tiled` ordered with full resolution first.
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

/// For vendors that validate associated images up front, so missing or unsupported
/// tags are errors. Images with a zero side are skipped.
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
