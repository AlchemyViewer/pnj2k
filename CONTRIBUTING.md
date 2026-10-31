# Contributing

pnj2k is licensed under either of MIT or Apache-2.0, and contributions are
taken under both ([README](README.md#licence)).

## Sign-off

Every commit carries a sign-off under the [Developer Certificate of Origin
1.1](https://developercertificate.org/): a `Signed-off-by:` line with your
name and email, certifying that you wrote the change or have the right to
submit it under the project's licences. `git commit -s` adds it.

## Before sending a change

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace
cargo test --workspace --doc
cargo doc --workspace --no-deps
cargo xtask header --check
cargo deny check
```

Build the docs with `RUSTDOCFLAGS="-D warnings"` set. nextest runs no
doctests, hence the separate `--doc` run; without nextest, `cargo test
--workspace` runs both.

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs the same
checks with `--locked`, the tests and clippy on Windows, Linux (x86-64 and
AArch64) and macOS, and also checks the workspace at the minimum supported
Rust version and builds the docs as docs.rs does, on nightly with `--cfg
docsrs`.

## Minimum supported Rust version

Rust 1.89, the `rust-version` in `Cargo.toml`. Check it with
`cargo +1.89 check --workspace --all-targets`. It is raised only for a feature
the code needs, in a commit of its own.

## Dependencies

Dependencies of the shipped crates (`pnj2k`, `pnj2k-capi`, `pnj2k-cli`) carry
permissive licences only: `deny.toml` lists them and `cargo deny check` holds
them. `pnj2k-oracle` and `xtask` never ship and are left out of that check.

## Unsafe code

`unsafe` appears only in the codec's SIMD kernels and in the C API.

- Every `unsafe` block has a `// SAFETY:` comment saying why its invariant
  holds (`clippy::undocumented_unsafe_blocks`).
- Every SIMD kernel has a scalar reference, and a property test checks the
  kernel against it on each instruction set the host has.
- No panic crosses the C API: each entry point catches it and returns an
  error status.

## Tests

- Unit tests sit beside the code they test; integration tests are in each
  crate's `tests/`. Property tests use proptest.
- A test that needs data from outside the repository is marked
  `#[ignore = "needs <what>: set PNJ2K_<NAME>"]` and panics when its variable
  is not set, rather than passing. `cargo nextest run --workspace
  --run-ignored all` runs them.
- The repository holds no image it may not redistribute. The ISO/IEC 15444-4
  conformance codestreams are fetched, never committed: their notice allows
  them to be used for conformance testing only. Collections of real-world
  images stay on the machine of whoever holds them.

## Test data and reference decoders

| Variable | Holds | Made by |
|---|---|---|
| `PNJ2K_CONFORMANCE` | OpenJPEG's test data, its conformance directories alone | `cargo xtask conformance` |
| `PNJ2K_OPENJPEG_DIR` | An installed OpenJPEG 2.5 tree with `lib/` (a vcpkg triplet's installed directory, say), for `pnj2k-oracle`'s `openjpeg` feature | your OpenJPEG build |
| `PNJ2K_REF_DECODE` | Another decoder's command line, as a template (`pnj2k_oracle::command`) | you |

`cargo xtask corpus --cache <dir> --out <dir>` samples a Second Life
viewer's texture cache: the textures it holds whole, grouped by structure,
a few from each group, and every one with something unusual about it, with
a `manifest.tsv` describing each. `cargo xtask baseline <dir> --pin <core>`
times OpenJPEG, hayro-jpeg2000 and j2k on such a sample on one pinned core,
in release, and compares every decode, the command-line reference's too,
with OpenJPEG's.

## C API

`crates/pnj2k-capi/include/pnj2k.h` is generated. After changing the C API,
run `cargo xtask header` and commit the header with the change.
