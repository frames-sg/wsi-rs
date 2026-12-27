# Testing

See [Architecture](architecture.md) for the code layout.

## Validation

Run these from the repository root:

```sh
cargo xtask validate      # format, clippy, nextest, doc tests and docs (alias: cargo run-checks)
cargo xtask bench-check   # build the release performance worker and OpenSlide shim
cargo xtask fuzz-check    # type-check every fuzz target
cargo xtask feature-check # check the feature powerset, except metal and parity-metal
cargo xtask api-check     # compare the public API with the snapshots in api/
cargo xtask deps          # cargo-deny, cargo-machete and cargo-vet
```

`cargo xtask help` lists every task.

`validate` runs the library and integration tests, then the OpenSlide oracle
tests with `parity-openslide`. macOS also runs the library suite and Metal
surface check with `parity-metal`. Real-slide and timing tests run only in the
lanes below. A lane fails if it selects no ignored tests. An xtask unit test run by
`cargo xtask coverage` checks that every ignored test has a lane.

## Test Layout

- **Unit tests** live in each module's `tests` module or `tests/` folder.
- **Integration tests** in `tests/` read synthetic fixtures and real slides.
- **Repository policy** tests in `tests/repo_policy/` check the unsafe-code policy, doc language and
  tracked files.
- **Test hooks.** `core::execution_telemetry` counts events such as tiles decoded on each path, and
  `core::test_hooks` pauses work at fixed points to force races. Both compile to nothing in normal
  builds. The `route-telemetry` feature exports the counts for benchmarks.

## OpenSlide Comparison

`scripts/parity-corpus-fetch.sh` downloads a public corpus of real slides into
`~/.cache/wsi-rs/parity-corpus` (or `WSI_RS_PARITY_CORPUS_CACHE`). `cargo xtask parity-corpus-test`
reads every slide with wsi-rs and compares pixels with OpenSlide where it supports the format. It
also covers DICOM folder opening, Olympus VSI reading, and SVS, NDPI and DICOM color checks, which
require every selected sample.

`WSI_RS_PARITY_ALIASES` limits the run to the manifest aliases it lists, separated by commas,
semicolons or whitespace; unset or empty selects the whole corpus.

Run `cargo xtask parity-corpus-test` locally before pushing. A manual CI run also
executes the corpus and coverage jobs. Pushes and pull requests use the local test fixtures.

When Olympus VSI or Zeiss ZVI is selected, the run also compares native pixels with probes decoded
by the independent SlideIO 2.9.0 reader. Generate them after fetching the two samples:

```sh
scripts/parity-corpus-fetch.sh olympus-vsi-001 zeiss-zvi-001
uv run --python 3.13 --with slideio==2.9.0 scripts/prepare-vendor-reference.py \
  --output target/vendor-reference
WSI_RS_VENDOR_REFERENCE_ROOT=target/vendor-reference cargo xtask conformance-test vendor
```

The script finds both samples in the corpus cache; `--vsi` and `--zvi` override the paths. ZVI
references must cover all three native 16-bit channels. Corpus CI and source release preflight
create a pinned SlideIO environment and run this comparison. Hamamatsu VMU has synthetic coverage
only.

## Conformance Lanes

`cargo xtask conformance-test <suite>` runs ignored tests that need fixtures or hardware. Missing
inputs or hardware fail the run.

| Suite           | Required input and checks                                                                                                                                                                                                                                                                                            |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `czi`           | `WSI_RS_ZEISS_CZI_PATH` (Zeiss-5-Uncompressed.czi) and `WSI_RS_CZI_JXR_PATH` (Zeiss-5-JXR.czi): canvas and cache regressions and JPEG XR readback.                                                                                                                                                                   |
| `vendor`        | `WSI_RS_VENDOR_REFERENCE_ROOT` from the generator above: VSI RGB and ZVI 16-bit pixels.                                                                                                                                                                                                                              |
| `zvi-variants`  | `WSI_RS_ZVI_ROOT` holding the six files named in `tests/zeiss_zvi.rs`: channels, Z planes, mosaic geometry, thumbnails and tile locations.                                                                                                                                                                           |
| `vmu`           | libopenslide. The lane builds the shim and sets `WSI_RS_VMU_SHIM_LIBRARY`: generated RGB12 geometry and C ABI pixel parity.                                                                                                                                                                                          |
| `openslide`     | libopenslide, `WSI_RS_OPENSLIDE_COMPARE_PATHS` and `WSI_RS_APERIO_JPEG_RGB_PATH`: region and reduced-level RGBA comparisons of the native API. Leave out Leica slides, whose native levels cover each scene rather than the whole collection, and Ventana slides, whose native reads are opaque at fractional edges. |
| `metal-color`   | macOS Metal: exhaustive YCbCr8 parity for both addressing kernels.                                                                                                                                                                                                                                                   |
| `metal-edges`   | macOS Metal and `WSI_RS_METAL_EDGE_PATHS`; each source must have a regular eligible edge tile.                                                                                                                                                                                                                       |
| `local-htj2k`   | macOS Metal and `WSI_RS_LOCAL_HTJ2K_DICOM`: HTJ2K device pixel parity.                                                                                                                                                                                                                                               |
| `legacy-slides` | `WSI_RS_NDPI_WRAPPED_FIXTURE` (Hamamatsu-1.ndpi), `WSI_RS_LEICA_MULTI_SCENE_FIXTURE` (Leica-3.scn), `WSI_RS_LEICA_FLUORESCENCE_FIXTURE` (Leica-Fluorescence-1.scn) and `WSI_RS_DICOM_SPLIT_FIXTURE` (3DHISTECH-2 split-level folder): format regressions.                                                            |
| `ome-tiff`      | `WSI_RS_OME_TIFF_FIXTURE`, a single-file OME-TIFF: SubIFD pyramid levels and full- and lowest-resolution tiles of every channel.                                                                                                                                                                                     |

## Performance Experiments

`cargo xtask perf-experiment <name>` builds the test in release mode with route telemetry and runs
only that experiment. Use a separate output file for each run, and compare captures only under the
same corpus, cache and thread conditions.

| Experiment                                                     | Required environment                                                                    |
| -------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| `metal_window_performance`, `metal_cooperative_performance`    | macOS Metal, `WSI_RS_PREPARE_PATH` (a JPEG 2000 slide), `WSI_RS_PREPARE_OUTPUT`         |
| `pooled_cpu_scheduling_performance`                            | `WSI_RS_PREPARE_PATH`, `WSI_RS_PREPARE_OUTPUT`                                          |
| `ycbcr_selected_u32_stays_within_five_percent_of_reference`    | macOS Metal; five-run YCbCr conversion check                                            |
| `composition_performance`                                      | `WSI_RS_COMPOSITION_OUTPUT`                                                             |
| `native_decode_matrix`                                         | `WSI_RS_DECODE_PATH`, `WSI_RS_DECODE_OUTPUT`; optional modes are documented in the test |
| `native_decode_revisits`, `native_decode_fresh_readers`        | `WSI_RS_DECODE_STEADY_INPUT`, `WSI_RS_DECODE_OUTPUT`                                    |
| `panning_matrix`                                               | `WSI_RS_PAN_PATH`, `WSI_RS_PAN_OUTPUT`                                                  |
| `warm_region_revisits`                                         | `WSI_RS_PAN_WARM_INPUT`, `WSI_RS_PAN_WARM_OUTPUT`                                       |
| `czi_reader_workloads`                                         | `WSI_RS_CZI_JXR_PATH`, `WSI_RS_CZI_PERF_OUTPUT`                                         |
| `local_htj2k_dicom_level_preparation_meets_interactive_budget` | macOS and `WSI_RS_LOCAL_HTJ2K_DICOM`; 75 ms preparation budget                          |

`metal_cooperative_performance` alternates ordinary and cooperative Metal over five pairs for 4, 8
and 16 tiles, 4, 8 and 16 MiB windows, and several worker budgets. It checks pixels against the CPU
outside the timed interval. A report with `cooperative_was_exercised: false` measured the GPU
fallback, not cooperative decoding.

`ycbcr_selected_u32_stays_within_five_percent_of_reference` times full YCbCr-to-RGB conversion of a
2048×2048 RGB8 buffer, with 512 dispatches per sample. The production `u32` kernel's median over
five samples must stay within 1.05× that of the frozen kernel in `src/output/metal/ycbcr_perf.metal`,
which has its own `u32` addressing and color arithmetic. Change the frozen kernel only when the
expected pixels change. The `u64` ratio is reported but not gated. Before timing, each kernel writes
a fresh buffer that must match the CPU output exactly.

Samples are wall-clock times that include command encoding and submission. All kernels share the
lookup tables, buffers and dispatch code, so the ratio cannot reveal a slowdown there. It also does
not separate addressing cost from color cost. The generated pixels cover few color combinations;
`metal-color` checks every combination, but only for the production kernels.

### GPU Decoding Measurements

On 2026-11-14, an M4 Pro (8 performance and 4 efficiency cores) decoded the densest 256×256
JPEG 2000 tiles in `svs-jp2k-001`. Times are CPU / Metal in milliseconds, including Metal readback.
Entropy decoding accounted for about 85% of CPU time.

| CPU decode threads | 1 tile, CPU / Metal | 16 tiles | 256 tiles |
| -----------------: | ------------------- | -------- | --------- |
|                  1 | 0.7 / 4.7           | 20 / 12  | 340 / 67  |
|                  2 | 0.7 / 4.7           | 13 / 12  | 175 / 67  |
|                  4 | 0.7 / 4.7           | 7.3 / 12 | 91 / 67   |
|                 12 | 0.7 / 4.7           | 3.8 / 12 | 43 / 67   |

The table uses one Metal batch. With wsi-rs submitting [device windows](architecture.md#gpu-decoding)
sequentially, 256 tiles took about 200 ms.

### Other Benchmark Observations

These earlier measurements lack a complete record of hardware and run settings.

- **Regions.** Wider streamed batches raised RSS by 15–22%. Small concurrent reads still exceeded
  the RSS ceiling without limiting staging to half the output allowance.
- **Cached reads.** At 12 concurrent handles, a pool round trip for a declined or cached fast path
  increased median single-tile latency by a factor of 3–4 on MIRAX and VMS.
- **JPEG 2000.** Applying the two-job Rayon path to concurrent singletons with a constrained cache
  regressed performance by 5–6%. Larger device windows raised process RSS above the 10% gate.
- **Raw JPEG 2000.** On an 18000×12000 codestream, decoding a whole 2250×1500 level beat decoding
  its tiles. At 4500×3000 it was no faster. Whole levels from 9000×6000 exceeded J2K's allocation cap.
  A viewport's 1024-pixel tiles decoded in one parallel round.
- **Display.** Inlining `window_samples` slowed the `f32` grayscale loop by 12%.
- **Metal YCbCr.** Millisecond samples varied by 40% even between equivalent `u32` kernels.

## Fuzzing

`cargo xtask release-fuzz` runs each target in `fuzz/fuzz_targets` under AddressSanitizer for five
minutes. CI runs it with `--seconds 15 --timeout 5`.

## Coverage

Before pushing, run `cargo xtask coverage` with `WSI_RS_PARITY_ALIASES` set to the
selected slides. The minimums are 80% line coverage across the workspace and
70% in each major component. Run `cargo xtask coverage-changed --base origin/main`
to check the 80% minimum on changed lines.

## Release Checks

`cargo xtask rc-preflight` runs, in order: the configured artifact smoke test, `api-check`, `deps`,
`fuzz-check`, five-minute fuzz runs, `feature-check`, `validate`, `bench-check`, release-mode tests,
the OpenSlide corpus comparison, coverage with the corpus, the performance gate and a package dry
run.

Releases with the `cuda` feature also need the `CUDA validation` workflow on the CUDA runner. The
`RC Preflight` workflow takes `performance_release_tag`, a GitHub release holding `current.json.gz`,
`previous.json.gz` and `openslide.json.gz` from a reviewed paired capture; the current capture must
name the same commit and a clean checkout. To rebuild only the C artifacts, dispatch it with
`artifacts_only` and `source_preflight_run_id` set to a run whose source checks passed on the same
commit.

## Performance Gate

The gate compares OpenSlide 4.0.1, the previous wsi-rs release and the current
code on one machine with identical corpus, workloads, cache and thread limits.
Build both wsi-rs versions with the same Rust toolchain and release profile.
For a prebuilt `WSI_RS_BENCH_WSI_RS_LIBRARY`, verify its settings separately;
capture metadata describes the runtime, not that library.

1. **Configure the host.** Set `WSI_RS_OPENSLIDE_LIBRARY` to libopenslide
   4.0.1 and give the machine a stable `WSI_RS_PERF_PINNED_HOST_ID`. For the
   current shim, `WSI_RS_PERF_GPU_FEATURE` may be `metal` or `cuda`.
   `WSI_RS_PERF_MANIFEST` and `WSI_RS_PERF_RESULTS_DIR` override the workload
   manifest and output directory.
2. **Capture all implementations.** Point `WSI_RS_BENCH_PREVIOUS_LIBRARY` at
   the previous release's shim, then run
   `cargo xtask perf-capture-pair <label>`. It interleaves the three libraries
   for every sample, worker count and repeat, reversing alternate repeats. It
   writes:
   - `<label>-openslide.json`
   - `<label>-previous.json`
   - `<label>-wsi_rs.json`

   Each capture records execution order. The previous-release capture also
   records its library path, SHA-256 and version. Without
   `WSI_RS_BENCH_PREVIOUS_LIBRARY`, the command captures only OpenSlide and
   the current code. Captures require exactly five repeats, so
   `WSI_RS_PERF_REPEATS` must be unset or `5`.
3. **Run the gate.** Set `WSI_RS_RC_OPENSLIDE_CAPTURE`,
   `WSI_RS_RC_PREVIOUS_CAPTURE` and `WSI_RS_RC_CURRENT_CAPTURE` to those
   files. In the workflow, publish them as `openslide.json.gz`,
   `previous.json.gz` and `current.json.gz` on the
   `performance_release_tag` release.

The gate fails when:

- the viewer p50 geometric-mean ratio against OpenSlide exceeds 1.00, or any viewer p50, p95 or p99
  cell exceeds 1.05;
- peak RSS exceeds 1.20× OpenSlide's in any cell;
- against the previous release, in at least 3 of 5 repeats, a latency (p50, p95, p99) grows more
  than 5%, throughput drops more than 5% or peak RSS grows more than 10%;
- pixels differ from OpenSlide beyond the corpus color tolerances;
- any wsi-rs cell decoded on a GPU: every run must report `device_decode` counters, all zero;
- the captures were made by different worker versions, so capture all three in one run.
