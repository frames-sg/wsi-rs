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
crates.io releases, starting at J2K 0.15.1 and JXR 0.6.1. Both codecs use the same
`j2k-core` types. CI builds with `--locked` from the committed lockfiles.

cargo-vet exempts the locked J2K and JXR versions in `supply-chain/config.toml`. They are reviewed
in their own repositories. The DICOM reader uses the `wsi-dicom-core` workspace member.

## Exceptions With an Expiry Date

| Dependency        | Why it is allowed                                                                                                                                                                                                        | Owner              | Review by                                                      |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------ | -------------------------------------------------------------- |
| `encoding 0.2.33` | Unmaintained. `wsi-dicom-core` uses it for DICOM character sets. The slide reader bounds encoded values before decoding, and cargo-deny still rejects known RustSec vulnerabilities. | wsi-rs maintainers | 2027-01-01 or replacement of `encoding`, whichever comes first |
