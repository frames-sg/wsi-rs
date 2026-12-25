//! Little-endian NGR columns; layout documented by OpenSlide's ImHex pattern.
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use crate::core::limits::ensure_within;
use crate::core::positioned_file::PositionedFile;
use crate::core::types::*;
use crate::error::WsiError;

/// Three 16-bit samples.
const PIXEL_BYTES: u64 = 6;
pub(super) const MAX_TILE_WIDTH: u32 = 256;
pub(super) const MAX_TILE_HEIGHT: u32 = 64;

pub(super) struct Ngr {
    file: PositionedFile,
    path: Arc<Path>,
    file_len: u64,
    pub width: u32,
    pub height: u32,
    column_width: u32,
    start: u64,
}

impl Ngr {
    pub(super) fn open(path: &Path) -> Result<Self, WsiError> {
        let file = File::open(path).map_err(|e| WsiError::io_with_path(path, e))?;
        let length = file
            .metadata()
            .map_err(|e| WsiError::io_with_path(path, e))?
            .len();
        let file = PositionedFile::new(file);
        let mut header = [0u8; 28];
        file.read_exact_at(&mut header, 0)
            .map_err(|e| WsiError::io_with_path(path, e))?;
        if &header[..2] != b"GN" {
            return Err(WsiError::invalid_slide(path, "NGR magic must be GN"));
        }
        let word = |offset| {
            u32::from_le_bytes(
                header[offset..offset + 4]
                    .try_into()
                    .expect("fixed header word"),
            )
        };
        let (width, height, column_width, start) =
            (word(4), word(8), word(12), u64::from(word(24)));
        if width == 0 || height == 0 || column_width == 0 || width % column_width != 0 || start < 28
        {
            return Err(WsiError::invalid_slide(
                path,
                "invalid NGR dimensions, column width, or data offset",
            ));
        }
        let end = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|n| n.checked_mul(PIXEL_BYTES))
            .and_then(|n| n.checked_add(start))
            .ok_or_else(|| WsiError::invalid_slide(path, "NGR data span overflow"))?;
        if end > length {
            return Err(WsiError::invalid_slide(path, "truncated NGR pixel data"));
        }
        Ok(Self {
            file,
            path: Arc::from(path),
            file_len: length,
            width,
            height,
            column_width,
            start,
        })
    }

    // Virtual tiles cap allocations independently of a scanner's column width.
    pub(super) fn level(&self, downsample: f64) -> Level {
        let tile_width = self.column_width.min(MAX_TILE_WIDTH);
        let tile_height = self.height.min(MAX_TILE_HEIGHT);
        Level {
            dimensions: (u64::from(self.width), u64::from(self.height)),
            downsample,
            tile_layout: TileLayout::Regular {
                tile_width,
                tile_height,
                tiles_across: u64::from(self.width.div_ceil(tile_width)),
                tiles_down: u64::from(self.height.div_ceil(tile_height)),
            },
        }
    }

    pub(super) fn read_tile(&self, tile: RegularTile, limit: u64) -> Result<CpuTile, WsiError> {
        let bytes = self.read_tile_bytes(tile, limit)?;
        let samples = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        CpuTile::new(
            tile.width,
            tile.height,
            3,
            ColorSpace::Rgb,
            CpuTileLayout::Interleaved,
            CpuTileData::u16(samples),
        )
    }

    /// Returns native-endian samples, so big-endian hosts swap the stored bytes.
    pub(super) fn read_raw_tile(
        &self,
        tile: RegularTile,
        limit: u64,
    ) -> Result<RawCompressedTile, WsiError> {
        let mut bytes = self.read_tile_bytes(tile, limit)?;
        if cfg!(target_endian = "big") {
            for pair in bytes.as_chunks_mut::<2>().0 {
                pair.swap(0, 1);
            }
        }
        Ok(RawCompressedTile::builder(Compression::None)
            .dimensions(tile.width, tile.height)
            .bits_allocated(16)
            .samples_per_pixel(3)
            .photometric_interpretation(EncodedTilePhotometricInterpretation::Rgb)
            .data(bytes)
            .build()?)
    }

    /// Emits one unit per NGR column crossed. Rows are contiguous, and so form one
    /// segment, only when the tile spans the whole column width.
    pub(super) fn tile_location(&self, tile: RegularTile) -> Result<TileLocation, WsiError> {
        let RegularTile { width, height, .. } = tile;
        let (x, y) = tile_origin(tile);
        let codec = EncodedCodec::new(
            Compression::None,
            16,
            3,
            EncodedTilePhotometricInterpretation::Rgb,
        )
        .with_significant_bits(12)
        .with_byte_order(ByteOrder::LittleEndian);
        let mut units = Vec::new();
        for span in self.column_spans(x, width) {
            let rows: Vec<_> = if span.count == self.column_width {
                vec![self.pixel_range(span.column, y, 0, span.count * height)]
            } else {
                (0..height)
                    .map(|dy| self.pixel_range(span.column, y + dy, span.within, span.count))
                    .collect()
            };
            units.push(
                EncodedUnit::builder(Arc::clone(&self.path), codec.clone(), span.count, height)
                    .segments(rows)
                    .framing(StoredFraming::BarePayload)
                    .tile_region(PixelRect::new(span.dx, 0, span.count, height))
                    .build(self.file_len)?,
            );
        }
        Ok(TileLocation::Stored(StoredTile::new(width, height, units)?))
    }

    fn read_tile_bytes(&self, tile: RegularTile, limit: u64) -> Result<Vec<u8>, WsiError> {
        let RegularTile { width, height, .. } = tile;
        let (x, y) = tile_origin(tile);
        ensure_within("encoded tile/frame unit", tile_bytes(width, height), limit)?;
        // `level` caps a tile at 256 x 64 pixels.
        let row_bytes = width as usize * PIXEL_BYTES as usize;
        let mut data = vec![0u8; row_bytes * height as usize];
        for span in self.column_spans(x, width) {
            for dy in 0..height {
                let range = self.pixel_range(span.column, y + dy, span.within, span.count);
                let dest = dy as usize * row_bytes + span.dx as usize * PIXEL_BYTES as usize;
                self.file
                    .read_exact_at(&mut data[dest..dest + range.length as usize], range.offset)
                    .map_err(|e| WsiError::io_with_path(&self.path, e))?;
            }
        }
        Ok(data)
    }

    fn column_spans(&self, x: u32, width: u32) -> impl Iterator<Item = ColumnSpan> + '_ {
        let mut dx = 0;
        std::iter::from_fn(move || {
            (dx < width).then(|| {
                let sx = x + dx;
                let within = sx % self.column_width;
                let span = ColumnSpan {
                    column: sx / self.column_width,
                    within,
                    dx,
                    count: (self.column_width - within).min(width - dx),
                };
                dx += span.count;
                span
            })
        })
    }

    fn pixel_range(&self, column: u32, row: u32, within: u32, count: u32) -> ByteRange {
        // Open validates the complete span, so all in-bounds offsets fit u64.
        let pixel = u64::from(column) * u64::from(self.height) * u64::from(self.column_width)
            + u64::from(row) * u64::from(self.column_width)
            + u64::from(within);
        ByteRange::new(
            self.start + pixel * PIXEL_BYTES,
            u64::from(count) * PIXEL_BYTES,
        )
    }
}

pub(super) fn tile_bytes(width: u32, height: u32) -> u64 {
    u64::from(width) * u64::from(height) * PIXEL_BYTES
}

/// A tile inside the level starts below the level's `u32` width and height.
fn tile_origin(tile: RegularTile) -> (u32, u32) {
    (tile.x as u32, tile.y as u32)
}

/// Part of a tile that lies in one NGR column.
struct ColumnSpan {
    column: u32,
    /// First pixel inside the column.
    within: u32,
    /// First pixel inside the tile.
    dx: u32,
    count: u32,
}
