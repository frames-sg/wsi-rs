# wsi-rs OpenSlide Shim

> A drop-in replacement for the OpenSlide C library, backed by wsi-rs

The shim exports [OpenSlide](https://openslide.org/)'s C functions under the same library names.
Programs linked against `libopenslide` can read slides through
[wsi-rs](https://github.com/frames-sg/wsi-rs) without code changes.

## Build

```sh
cargo build -p wsi-rs-openslide-shim --release
```

| Platform | Build output                                    | Installed as                                 |
| -------- | ----------------------------------------------- | -------------------------------------------- |
| macOS    | `target/release/libwsi_rs_openslide_shim.dylib` | `libopenslide.1.dylib`, `libopenslide.dylib` |
| Linux    | `target/release/libwsi_rs_openslide_shim.so`    | `libopenslide.so.1`, `libopenslide.so`       |
| Windows  | `target/release/wsi_rs_openslide_shim.dll`      | `libopenslide-1.dll`                         |

## Try It in a Scratch Folder

Install into a scratch folder and point the program's library search path at it:

```sh
cargo run -p wsi-rs-openslide-shim --bin wsi-rs-openslide-install -- \
  install --shim target/release/libwsi_rs_openslide_shim.dylib \
  --prefix /tmp/wsi-rs-openslide

DYLD_LIBRARY_PATH=/tmp/wsi-rs-openslide/lib your-program   # macOS
LD_LIBRARY_PATH=/tmp/wsi-rs-openslide/lib your-program     # Linux
```

## Replace OpenSlide

```sh
wsi-rs-openslide-install install --shim <path-to-built-library> [--prefix <folder>]
wsi-rs-openslide-install restore [--prefix <folder>]
```

- `install` rejects symlinks for the shim and its destinations. It backs up existing
  libraries in `<prefix>/lib` with the names above, installs the shim, checks that it
  loads and records the changes in `lib/.wsi-rs-openslide-shim-install.tsv`. On failure it
  restores the originals.
- `restore` puts the backed-up libraries back.

The default prefix is `/opt/homebrew` on macOS and `/usr/local` on Linux. Pass `--prefix` on
Windows.

## Compatibility

The shim implements the OpenSlide API that programs use to read slides: format detection, open and
close, errors, version, level sizes and downsamples, `read_region`, properties, associated images,
ICC profiles and the shared cache functions. Slides opened through the shim use a 32 MiB tile cache,
as OpenSlide 4.0.1 does.

It opens every format wsi-rs supports, with two differences from the Rust API:

- 12-bit DICOM images return an error, as they do in OpenSlide.
- Hamamatsu VMU images come back as 8-bit RGB, converted the way OpenSlide does (`sample >> 4`).

A cache created with `openslide_cache_create` stays valid while any slide uses it, even after
`openslide_cache_release`.

`openslide_get_version()` returns `OpenSlide 4.0.1+wsi-rs-<shim version>`: the OpenSlide version the
shim matches, then the shim's own version.
