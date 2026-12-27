# Architecture

See the [README](../README.md) and [API documentation](https://docs.rs/wsi-rs) for usage, and
[Testing](testing.md) for validation, conformance and release checks.

## Repository Layout

- `src/`: the `wsi-rs` library, plus the `svcache` command in `src/bin/`.
- `wsi-rs-openslide-shim/`: the OpenSlide-compatible C library and its installer.
- `wsi-rs-python/`: the Python binding for metadata, tile geometry, compressed tiles and tile
  locations.
- `tests/`: integration tests and fixtures. See [Test Layout](testing.md#test-layout).
- `test-support/`: helpers shared by tests, including the parity-corpus manifest and the OpenSlide
  oracle.
- `fuzz/`: parser targets and seeds. See [Fuzzing](testing.md#fuzzing).
- `perf-runner/`: benchmarks wsi-rs and OpenSlide through the same C API.
- `xtask/`: `cargo xtask` commands for checks, tests, releases and benchmarks.
- `api/`: public API snapshots checked by `cargo xtask api-check`. Refresh them with
  `WSI_RS_UPDATE_PUBLIC_API=1 cargo xtask api-check`.
- `scripts/`: corpus download, fixture generation and release scripts.
- `supply-chain/`: cargo-vet data. See [SUPPLY_CHAIN.md](../SUPPLY_CHAIN.md).

## Library Layout

| Path                                   | Responsibility                                                                                                                                                                                                                 |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `src/core/registry`                    | `Slide`, format detection, open options and read entry points. `slide/budget.rs` estimates read sizes. `managed.rs` holds `ConservativeManagedReader`, which admits reads for readers without their own encoded-size planning. |
| `src/core/registry/composition`        | Region planning, tile resolution and composition.                                                                                                                                                                              |
| `src/core/cache.rs`, `src/core/cache/` | Byte-bounded tile caches and shared in-flight decodes.                                                                                                                                                                         |
| `src/core/limits.rs`                   | `SlideLimits`, checked size arithmetic and the first-in, first-out admission queue (`SlideAdmission`).                                                                                                                         |
| `src/core/batch.rs`                    | The process-wide CPU thread pool (`process_codec_cpu_pool`, `install_codec_cpu`) and sharing a batch's work between the caller and idle pool threads.                                                                          |
| `src/core/decode_runtime.rs`           | The decode policy and the reader that runs JPEG 2000 batches on the codec pool.                                                                                                                                                |
| `src/core/read_control.rs`             | `ReadControl`: cancellation and diagnostics for controlled reads.                                                                                                                                                              |
| `src/core/file_identity.rs`            | Records a source file's identity and checks it before reads.                                                                                                                                                                   |
| `src/core/types`                       | Public data types: `Dataset`, `Level`, requests, `CpuTile` and tile locations (`locations.rs`). `pixels/ycbcr.rs` converts YCbCr to RGB with OpenSlide 4.0.1's integer lookup tables.                                          |
| `src/formats/<format>`                 | One module per file format: parse metadata, locate and read tiles.                                                                                                                                                             |
| `src/formats/tiff_family`              | Every TIFF-based format. `container` parses TIFF, `layout` maps each vendor's layout to levels (`layout/common.rs` holds shared pieces), `pixel_access` reads tiles.                                                           |
| `src/formats/svcache`                  | The `.svcache` pre-decoded cache: reader, builder and lookup paths.                                                                                                                                                            |
| `src/decode`                           | Adapters to the codec crates: `j2k-jpeg`, `j2k` (JPEG 2000) and `jxr` (JPEG XR). `jpeg/frame.rs` and `jpeg/lossless.rs` hold WSI policy over j2k-jpeg's marker parsing and lossless crop.                                      |
| `src/output`                           | GPU tile types for Metal and CUDA, and copying GPU tiles to CPU memory.                                                                                                                                                        |
| `src/properties.rs`, `src/error.rs`    | `Properties` with OpenSlide property names, and `WsiError`.                                                                                                                                                                    |

## Opening a Slide

`Slide::open` resolves the path through the `.svcache` policy, then hands it to a `FormatRegistry`.
It probes formats in registration order and stops at the first `Definite` match. Otherwise it
uses the first `Likely` match. The selected format parses the metadata and builds a `Dataset`.

Parsing draws on an `OpenBudget`, which keeps two running totals across every file in the slide
(MIRAX, VMS and VSI slides are several files): metadata bytes against
`SlideLimits::aggregate_metadata_bytes`, and index bytes against `SlideLimits::tile_index_bytes`.
Every size read from a file goes through checked arithmetic against `SlideLimits` before anything is
allocated. The TIFF-family, DICOM, CZI, ZVI, MIRAX, VMS and `.svcache` readers record each source
file's identity with `core::file_identity` and refuse to read a file that was replaced after
opening.

## Reading a Region

| Stage | Work |
| --- | --- |
| Plan | `RegionReadPlan` validates the request and finds its tiles. Whole-pixel rectangles are _integral_; the rest are _fractional_. |
| Admit | `Slide::with_admission` reserves memory. Reads wait first-in, first-out in `SlideAdmission`; a request that can never fit is rejected. |
| Resolve | `RegionTileResolver` uses cached tiles and batch-decodes misses. `core::cache::flights` lets concurrent reads share one missing-tile decode. |
| Compose | Integral reads copy rows. Fractional reads use OpenSlide/Pixman arithmetic and rounding. |

Large regions stream in memory-sized batches. Formats such as NDPI can handle a region
directly. Declined requests use the generic path.

`read_regions` groups requests by scene, series, level and plane. Each batch resolves
shared tiles once and uses each region's original tile placements for composition.
If the encoded inputs exceed the available memory, the regions stream individually.

`read_tile` and `read_tiles` skip region planning and composition. They admit,
resolve and return one ordered result per request.

## Raw Tiles and Byte Locations

`tile_location` reports the stored byte ranges and framing (`src/core/types/locations.rs`).
For a unit covering a whole tile, `EncodedUnit::assemble` normally reproduces the
[raw tile](../README.md#encoded-tiles). A bare TIFF payload that `RawCompressedTile` cannot
describe instead yields decoded samples on a raw read. Subsampled YCbCr bare payloads have locations only.
`Slide::level_tile_locations` lists every cell of a regular grid or the stored entries of an
irregular layout. Shared header and table buffers count once against the tile-index limit.

A tile that is part of a stored JPEG is cropped in the coefficient domain. j2k-jpeg does the work
and `src/decode/jpeg/lossless.rs` holds the policy around it:

- `lossless_crop_or_whole_jpeg` crops one stored JPEG with `j2k_jpeg::transcode::lossless_crop`.
  When j2k-jpeg's estimate of the crop's working set exceeds its budget, when the crop's output
  would exceed `encoded_unit_bytes`, or when the crop cannot cut the source (such as one with
  quantization values baseline JPEG cannot hold), it returns the whole standalone JPEG with
  `tile_region` locating the tile: the same bytes `tile_location` and `EncodedUnit::assemble` give.
- `lossless_crop_jpeg_stack` crops vertically stacked JPEGs such as TIFF strips. It extracts each
  part's coefficient window and re-emits the assembled image through `dct_reemit.rs`, a thin wrapper
  over j2k-jpeg's baseline encoder. With no single JPEG to fall back to, a crop that does not fit
  returns `WsiError::ResourceLimit`. The NDPI display-tile retiler uses the same re-emission.

`Slide::read_raw_compressed_tile` reserves `ManagedSlideReader::raw_tile_encoded_upper_bound`, which
defaults to the decode bound. Formats that crop raise it to the crop working set for crop tiles
only: TIFF (Ventana subtiles, JPEG strips, NDPI level JPEGs) and MIRAX, which caps its computed
reservation at the limit. CZI and ZVI are admitted by `ConservativeManagedReader` at one encoded
unit per read; their `SlideReader::raw_compressed_tile_reservation_hint` returns the crop limit for
crop tiles, and the wrapper reserves the larger of the two for raw reads only. The reservation must
fit `operation_transient_bytes`.

## Caches

Each slide has three byte-bounded caches that evict the least recently used entry.
[Memory](../README.md#memory) lists their budgets.

- **Decoded tiles**, shared by all reads of the slide.
- **Display tiles** for `read_display_tile`.
- **Format caches** for format-specific data such as DICOM frames, NDPI restart offsets, CZI source
  blocks and decoded TIFF strips. They share one budget.

A cache too small for an entry decodes without storing it.

## Threads

All decoding shares one process-wide CPU thread pool. A batch read decodes on the calling thread and
lets idle cores take the remaining tiles. The caller never waits for a helper that hasn't started,
so one slow reader can't hold up another reader's tiles.

## GPU Decoding

Reads that return tiles in CPU memory (`read_tile`, `read_tiles`, `read_region`, `read_regions` and the OpenSlide
shim) decode on the CPU in every build. `DecodeAcceleration::Auto` and `CpuOnly` behave the same;
`Auto` allows a later minor release to move a codec to the GPU where measurements show a win.

JPEG 2000 entropy decoding is serial within each code-block. Returning GPU output to the CPU
also costs a transfer. See [GPU decoding measurements](testing.md#gpu-decoding-measurements).

The [explicit Metal and CUDA reads](../README.md#feature-flags) return errors for unsupported
input. They never fall back to CPU decoding.

- **Metal** decodes compatible tiles in windows of up to 16 images and 4 MiB of output, counting 4
  bytes per pixel. Tiles must be unsigned 8-bit RGB. YCbCr-to-RGB conversion runs on the GPU with
  the CPU path's lookup tables, so colors match exactly.
- **Cooperative Metal.** `MetalBackendSessions::with_cooperative_cpu_workers` opts a session into
  J2K's cooperative batch decoder: eligible classic reversible RGB8 batches overlap CPU entropy
  decoding with Metal reconstruction. The CPU width is capped by the pool width. Clones share one
  cooperative slot; a read that finds it taken uses ordinary Metal. J2K needs at least eight
  distinct eligible images, so 512×512 tiles cannot reach it within the 4 MiB window.
  `metal_cpu_tier1_images` in route telemetry reports actual CPU participation.
- **CUDA** uses the same window, from `decode/jp2k/device.rs`, and rejects YCbCr tiles.

## Formats

**TIFF family** covers Aperio, NDPI, Leica, Ventana, Philips, Trestle, ARGOS,
Huron, OME-TIFF and generic TIFF.

- `container` reads TIFF and BigTIFF structures, including SubIFDs.
- Vendor modules under `layout` map images to pyramid levels and associated
  images.
- The generic layout accepts other tiled TIFFs. It also presents a supported
  strip-only image as 256×256 tiles when the largest image is 8-bit grayscale
  or RGB.
- Uncompressed reads touch only the requested rows. Compressed strips decode
  whole and remain in the format cache for neighboring tiles. Each strip must
  fit the decoded-image limit; the whole image need not.
- The generic layout declines strip-only `.vsi` files, which reach it only
  when the Olympus companion folder is missing.

**NDPI** stores each level as one large JPEG. When the JPEG has restart markers, wsi-rs presents it
as virtual tiles one restart interval wide and one MCU tall, and decodes only the intervals a read
needs. A level without restart markers is one tile. Levels wsi-rs generates below the stored ones
use tiles of at most 256×256.

**DICOM** slides are a folder of DICOM files. Compressed frames are located through an index built
once per image on first use, from the Extended Offset Table, the Basic Offset Table, or by scanning
item headers. `transfer_syntax` classifies each image's transfer syntax once, so tile reads don't
compare UIDs. Every count and offset in the index is checked against the file size. Tiles that a
sparse image leaves out come back black.

**MIRAX** stores tiles in data files listed in an index file. A batch read decodes each stored image
once even when several requested tiles share it.

**Hamamatsu VMS** lists JPEG files in an index. They store no per-tile offsets, so wsi-rs scans each
JPEG's restart markers to place tiles.

**Hamamatsu VMU** stores 12-bit samples in column-ordered NGR files. wsi-rs reads them as virtual
tiles of at most 256×64 pixels and returns all 16 bits. The
[C shim](../wsi-rs-openslide-shim/README.md#compatibility) converts them to 8 bits.

**Olympus VSI** keeps pixels in `.ets` companion files, one per scene. Tiles are JPEG 2000.

**Zeiss CZI** stores a mosaic of overlapping blocks. The parser is in this repository
(`formats/zeiss/container`); `formats/zeiss/preflight.rs` checks every segment's size and position
against the limits before anything else is read. Output tiles are composed from the blocks in a
fixed order, and decoded blocks are cached because neighboring tiles reuse them.

**Zeiss ZVI** is an OLE compound file of image planes. wsi-rs places the planes on a mosaic from
their stage positions and keeps channels and Z planes.

**Raw JPEG 2000** files have one image.

- Each wavelet resolution becomes a level with downsample 2, 4, 8 and so on.
  The codec decodes that resolution instead of shrinking the full image.
- A level with either side over 4096 pixels uses virtual 1024×1024 tiles.
  Each tile is a codestream region decode, so the decoded-image limit applies
  per tile. Smaller levels decode whole.
- The reader retains one prepared J2K source. CPU and Metal reads submit source
  rectangles and wavelet reductions; the reader restores request order after
  the codec groups outputs by shape.
- Metal accepts reductions through 3. Deeper reductions return
  `WsiError::Unsupported`. CUDA requires one full-resolution tile.
- A full-resolution raw read returns the whole codestream. In a tiled level,
  `tile_region` locates the tile, which has no byte location. Reduced levels
  have no raw read or byte location.

**`.svcache`** stores decoded, zstd-compressed tiles for every level and plane.
See [Pre-decoded Cache Files](../README.md#pre-decoded-cache-files) for the contents,
`src/bin/svcache.rs` commands and lookup policy.

## OpenSlide Shim

`wsi-rs-openslide-shim` forwards OpenSlide C calls to a `Slide`.

- Large `read_region` calls use horizontal bands of 262,144 pixels, or 32,768
  pixels for irregular layouts such as MIRAX. This bounds memory and keeps
  output independent of thread count.
- Irregular reads up to 256×256 use one pass. So do reads whose edges would
  change when split, or whose size exceeds the slide's read limits.
- Shim slides use a 32 MiB tile cache, matching OpenSlide 4.0.1, and no
  display cache.

## Unsafe Code

`src/lib.rs` denies `unsafe` code. The only exception is `src/output/metal/interop.rs`, which calls
the Metal API and is allowed by `#[allow(unsafe_code)] mod interop;` in `src/output/metal.rs`.
`tests/repo_policy/unsafe_syntax.rs` fails the tests if `unsafe` appears anywhere else in `src/`.
`wsi-rs-python` also denies `unsafe`. The OpenSlide shim implements a C ABI and is outside this
policy.
