# Dependency Policy

`cargo xtask deps` checks every dependency with locked versions:

- [cargo-deny](https://embarkstudios.github.io/cargo-deny/): known vulnerabilities, licenses and
  allowed sources.
- cargo-machete: unused dependencies.
- [cargo-vet](https://mozilla.github.io/cargo-vet/): every dependency must be audited or exempted.

CI installs pinned versions of all three tools. Git dependencies are limited to the first-party
repository listed in `deny.toml`.

## Audits

`supply-chain/audits.toml` records local source reviews and the violation for the published
`j2k-cuda-j2k-engine 0.13.0` CUDA data race. cargo-vet also imports audits from the Bytecode
Alliance, Google and Mozilla. Versions without a complete audit path need an explicit exemption
in `supply-chain/config.toml`. Any dependency change must pass `cargo vet --locked`, and a new
exemption is reviewed in the same change.

On Apple Silicon, `sha2` uses its `asm` feature (locally audited `sha2-asm`) so slide fingerprints
(dataset IDs and `.svcache` checks) use the CPU's SHA-256 instructions. Tests check that the
hardware and software paths agree. Building on macOS needs the system C toolchain.

## First-Party Crates

J2K ([frames-sg/j2k](https://github.com/frames-sg/j2k)) and JXR
([frames-sg/jxr](https://github.com/frames-sg/jxr)) are first-party. wsi-rs depends on their
crates.io releases, J2K 0.15 and JXR 0.5.3, and `Cargo.lock` pins them like every other dependency:
every CI job builds with `--locked` from the committed lockfile. JXR 0.5.3 is built on `j2k-core`
0.14, so a build compiles `j2k-core` twice, 0.14 for JXR and 0.15 for everything else, until JXR
moves to J2K 0.15. wsi-rs reaches JXR's copy only through JXR's own re-exports, so the two never
meet in one type, and cargo-deny reports the duplicate as a warning.

cargo-vet exempts the locked J2K and JXR versions in `supply-chain/config.toml`; they are reviewed
in their own repositories.

## Git Dependencies

The DICOM crates are the only Git dependency. They come from
[frames-sg/dicom-rs](https://github.com/frames-sg/dicom-rs), branch `frames/core-0.9.1`: dicom-rs
0.9 with its date and time types moved from Chrono, which is unmaintained, to Jiff. wsi-rs uses no
DICOM date or time API, so it builds against the fork and the crates.io release alike. The
published crate resolves the crates.io release, which still depends on Chrono. cargo-vet checks the
fork's packages as crates.io packages, exempted at the locked commit like the crates.io release
before them.

To identify the Git revision in a released C library, use its accompanying SBOM. SPDX records the
revision in the package's `downloadLocation`, and CycloneDX records it in the package URL's
`vcs_url`.

## Exceptions With an Expiry Date

| Dependency        | Why it is allowed                                                                                                                                                                                                        | Owner              | Review by                                                      |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------ | -------------------------------------------------------------- |
| `encoding 0.2.33` | Unmaintained, pulled in by `dicom-encoding 0.9.1`. The DICOM parsers bound all text they decode, and cargo-deny still rejects any known RustSec vulnerability. dicom-rs 0.10.1 still depends on it (checked 2026-11-20). | wsi-rs maintainers | 2027-01-01 or the next dicom-rs release, whichever comes first |
