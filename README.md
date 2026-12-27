<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

# wsi-rs

> Whole-slide image reader for Rust

[![CI](https://github.com/frames-sg/wsi-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/frames-sg/wsi-rs/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/wsi-rs.svg)](https://crates.io/crates/wsi-rs)
[![docs.rs](https://img.shields.io/docsrs/wsi-rs)](https://docs.rs/wsi-rs)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-orange.svg)](#license)

[Project website](https://frames-sg.com/whole-slide-imaging-rust/) ·
[API documentation](https://docs.rs/wsi-rs)

Read any rectangle from a whole-slide image at any pyramid level.
`wsi-rs` finds, decodes, and stitches the tiles. Existing OpenSlide programs
can use the [C shim](wsi-rs-openslide-shim/README.md).

```sh
cargo add wsi-rs
```

wsi-rs needs Rust 1.99 or newer. CI tests Linux x86_64, macOS arm64 and Windows x86_64.

```rust,no_run
use wsi_rs::{RegionRequest, Slide};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let slide = Slide::open("sample.svs")?;

    // The pyramid of the first image, from full resolution down.
    let levels = &slide.dataset().scenes[0].series[0].levels;
    for (index, level) in levels.iter().enumerate() {
        println!(
            "level {index}: {} x {} pixels, downsample {}",
            level.dimensions.0, level.dimensions.1, level.downsample
        );
    }

    // A 1024 x 1024 region from the top-left corner of level 0.
    let region = RegionRequest::builder(0usize, 0usize, 0u32)
        .origin_px((0, 0))
        .size_px((1024, 1024))
        .build()?;
    slide.read_region_rgba(&region)?.save("region.png")?;

    // The photo of the slide label, if the scanner stored one.
    if slide.dataset().associated_images.contains_key("label") {
        slide.read_associated("label")?.to_rgba()?.save("label.png")?;
    }

    // Scanner metadata, using OpenSlide's property names.
    if let Some(mpp) = slide.dataset().properties.get("openslide.mpp-x") {
        println!("{mpp} microns per pixel");
    }
    Ok(())
}
```

| Task | API |
| --- | --- |
| Read a rectangle as `image::RgbaImage` | `read_region_rgba` |
| Read several rectangles in order as `CpuTile` values | `read_regions`, `read_regions_controlled` |
| Read native tiles or a custom display grid | `read_tile`, `read_tiles`, `read_display_tile` |
| Read a label, macro image, or thumbnail | `read_associated` |
| Inspect scenes, series, levels, and metadata | `slide.dataset()` |
| Locate or extract compressed bytes | [Encoded Tiles](#encoded-tiles) |

Level 0 is full resolution. Each level's `downsample` gives its scale.
Common properties use OpenSlide names such as `openslide.mpp-x`. Vendor
properties keep their prefix, such as `aperio.AppMag`. ICC profiles are
available as stored. The reader does not apply them.

Use the `RegionRequest` and `TileRequest` builders to check requests. Pass
`SlideOpenOptions` to `Slide::open_with_options` for cache sizes, limits,
decoding options, and `.svcache` lookup. Failed reads return `WsiError`.

## Why wsi-rs

- Region interpolation follows OpenSlide arithmetic. The [parity tests](docs/testing.md#openslide-comparison)
  compare pixels on public slides.
- [J2K](https://frames-sg.com/j2k/rust-jpeg2000-codec/) and
  [JXR](https://frames-sg.com/rust-jpeg-xr-codec/) decode JPEG, JPEG 2000,
  and JPEG XR in Rust. Deflate and Zstd use zlib and zstd. The library
  confines `unsafe` to its Metal interface.
- Parsers check sizes, counts, and offsets and enforce memory limits.
  JPEG decoding logs warnings for stray bytes before EOI, ambiguous Adobe
  color transforms, and missing final progressive scans. Truncated or
  corrupt image data returns an error.
- Optional [Metal and CUDA reads](#feature-flags) keep JPEG 2000 and HTJ2K tiles on the GPU.

## Supported Formats

| Format                   | Files                                     |
| ------------------------ | ----------------------------------------- |
| Aperio SVS               | `.svs`, `.tif`                            |
| Hamamatsu NDPI           | `.ndpi`                                   |
| Hamamatsu VMS and VMU    | `.vms`, `.vmu` with their companion files |
| Leica SCN                | `.scn`                                    |
| Roche Ventana BIF        | `.bif`, `.tif`                            |
| Philips TIFF             | `.tiff`                                   |
| Trestle                  | `.tif`                                    |
| ARGOS                    | `.avs`                                    |
| Huron                    | `.tif`                                    |
| 3DHISTECH MIRAX          | `.mrxs` with its data folder              |
| Olympus VSI              | `.vsi` with its `.ets` files              |
| Zeiss CZI and ZVI        | `.czi`, `.zvi`                            |
| DICOM whole-slide images | `.dcm` files or a folder of them          |
| OME-TIFF                 | `.ome.tif`, `.ome.tiff`                   |
| Other TIFF               | `.tif`, `.tiff`                           |
| Raw JPEG 2000            | `.j2k`, `.j2c`                            |
| wsi-rs pre-decoded cache | `.svcache` (see below)                    |

Sakura is not supported: there is no public sample file to test against.

- **Zeiss CZI:** single-plane RGB brightfield scans, stored uncompressed, as JPEG or as JPEG XR.
  Fluorescence channels, Z-stacks and other pixel types return an error. Multiple scenes are
  combined onto one canvas.
- **OME-TIFF:** single-file OME-TIFF with tiled planes; each plane's SubIFDs are its pyramid levels.
  Planes can be 8-bit RGB, or 8-bit, 16-bit or float channels, with Z planes and time points. Images
  named `label`, `macro` or `thumbnail` become associated images; others become scenes. Multi-file
  datasets, `.companion.ome` metadata and stripped planes return an error.
- **Other TIFF:** any tiled TIFF, and stripped TIFFs whose largest image is 8-bit grayscale or RGB,
  uncompressed or compressed with LZW, Deflate, Zstd, PackBits or JPEG. A read decodes only the
  strips it covers, so the whole image may exceed the decoded-image limit. Stripped images with
  16-bit samples, a palette, CMYK or alpha return an error. JPEG XR tiles must be 8-bit gray or RGB
  without alpha.
- **DICOM:** unsigned 8-bit images and images stored in 16-bit words. Native, RLE, lossless JPEG,
  JPEG-LS (lossless and near-lossless), JPEG 2000 and HTJ2K frames keep 9- to 16-bit samples as
  `Uint16`; JPEG Extended and progressive JPEG frames keep their 12-bit precision. JPEG-LS frames
  are gray or RGB.
- **Hamamatsu VMU:** 12-bit samples come back as 16-bit samples with all bits kept. Test files are
  generated from
  [OpenSlide's NGR layout description](https://github.com/openslide/openslide/blob/main/misc/imhex/hamamatsu-vmu-ngr.hexpat);
  no real VMU scan is in the test corpus.

To display samples above 8 bits as 8-bit RGBA, use `read_region_rgba_windowed` with an explicit
range, such as `DisplayWindow::new(0.0, 4095.0)?` for 12-bit data.

## Encoded Tiles

`read_raw_compressed_tile` returns a standalone stream. It merges TIFF
`JPEGTables` into JPEG tiles and supplies an NDPI JPEG header. For a tile
inside a larger JPEG, it crops coefficients losslessly. Use
[`RawCompressedTile::tile_region`](https://docs.rs/wsi-rs/latest/wsi_rs/struct.RawCompressedTile.html)
to locate the tile if the crop starts at the preceding MCU boundary or the
reader returns the full image. Lossless tiles that cannot be extracted
as stored return exact uncompressed samples.

`tile_location` and `level_tile_locations` return the file, byte ranges,
framing, and codec parameters, or an [`Absent` or `NotAddressable` result](https://docs.rs/wsi-rs/latest/wsi_rs/enum.TileLocation.html).
Use `EncodedUnit::assemble` to rebuild the stream from those ranges.

```sh
cargo run --example tile_locations -- <slide>
```

## Memory

The default cache budget per slide is 128 MiB. Decoded tiles get 64 MiB,
display tiles 32 MiB, and format data 32 MiB. Set tile and display budgets
with `SlideOpenOptions::with_cache_config`. Format caches get half the
tile budget.

Use `SlideOpenOptions::with_limits` to change the following hard limits.

| Limit                                     | Default                             |
| ----------------------------------------- | ----------------------------------- |
| All metadata in a slide                   | 128 MiB                             |
| One metadata value                        | 16 MiB                              |
| Tile index                                | 128 MiB                             |
| One compressed tile or frame              | 128 MiB                             |
| One decoded tile or image                 | 128 MiB                             |
| One region                                | 33,554,432 pixels (128 MiB as RGBA) |
| One lossless JPEG crop in a raw tile read | 256 MiB                             |
| Scratch memory per operation              | 384 MiB                             |
| Memory in use per slide at once           | 512 MiB                             |

Large batches are split into chunks of at most 256 MiB (`SlideLimits::batch_chunk_bytes`) and
processed in order; a request fails only when a single tile, image or region is over a limit. A raw
read that may crop a stored JPEG reserves the crop limit as scratch memory, so keep it within the
per-operation limit.

## Feature Flags

- `metal`: decode JPEG 2000 and HTJ2K tiles into Metal buffers on macOS with `read_tile_metal` and
  `read_tiles_metal`.
- `cuda`: decode JPEG 2000 and HTJ2K tiles into CUDA memory with `read_tile_cuda` and
  `read_tiles_cuda`.
- `route-telemetry`: export decode-route counters for benchmarks.
- `fuzzing`, `parity-openslide`, `parity-metal`: fuzzing entry points and parity tests.

Ordinary reads use the CPU even in GPU builds. `DecodeAcceleration::CpuOnly`
guarantees that behavior across releases. The default `Auto` policy can
change as measurements improve.

Explicit GPU reads return an error on unsupported input. Metal requires
unsigned 8-bit RGB and CUDA rejects YCbCr. `download_cpu()` copies a GPU
tile to host memory. [CPU and Metal timings](docs/testing.md#gpu-decoding-measurements)
include that transfer and show how batch size and CPU thread count affect the comparison.

## Pre-decoded Cache Files

Build a `.svcache` beside the slide to skip repeated JPEG and JPEG 2000
decoding. It stores zstd-compressed samples for every level, Z plane,
channel, and time point, plus associated images, ICC profiles, and
channel wavelengths.

```sh
cargo run --release --bin svcache -- build sample.svs
```

Open `sample.svs` with `SlideOpenOptions::with_svcache_policy` to control
how the reader uses `sample.svs.svcache`.

| Policy                         | Behavior                                                            |
| ------------------------------ | ------------------------------------------------------------------- |
| `SvcachePolicy::Off` (default) | Ignore cache files.                                                 |
| `SvcachePolicy::PreferFresh`   | Use a cache file that matches the slide; otherwise read the slide.  |
| `SvcachePolicy::RequireFresh`  | Use a cache file that matches the slide; otherwise return an error. |

The reader searches beside the slide and in `~/.cache/wsi-rs/svcache/`.
Freshness checks read the entire source and all companion files to compute
SHA-256 digests. This can take time on large slides.

- Schema 4 single-plane snapshots open directly. Automatic selection
  requires a single-file source.
- Schema 5 caches without display metadata are stale if the source has
  an ICC profile or channel wavelengths.

## Logging

wsi-rs logs through [`tracing`](https://docs.rs/tracing) and installs no subscriber. At debug level
it logs cache hits and misses and decode timings:

```sh
RUST_LOG=wsi_rs=debug your-app
```

## Python and C

- [Python binding](wsi-rs-python/README.md) (`pip install wsi-rs`): metadata, tile geometry,
  compressed tile bytes and tile locations. Pixel decoding uses the separate `j2k` extension.
- [OpenSlide-compatible C library](wsi-rs-openslide-shim/README.md): a shared library with
  OpenSlide's C functions, backed by wsi-rs.

## Development

```sh
cargo xtask validate   # format, lint, tests, doc tests and docs
```

[Architecture](docs/architecture.md) explains how the code is organized, and
[Testing](docs/testing.md) covers the conformance lanes, performance experiments and release checks.
Dependency rules are in [SUPPLY_CHAIN.md](SUPPLY_CHAIN.md).

## Security

Report vulnerabilities privately through GitHub. See [SECURITY.md](SECURITY.md).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
