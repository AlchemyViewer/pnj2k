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
cargo xtask c-test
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

The codec has no `unsafe` code (`#![deny(unsafe_code)]`); `unsafe` appears
only in the C API.

- Every `unsafe` block has a `// SAFETY:` comment saying why its invariant
  holds (`clippy::undocumented_unsafe_blocks`).
- No panic crosses the C API: each entry point catches it and returns an
  error status.

## SIMD kernels

The vector kernels (`crates/pnj2k/src/transform/vector.rs`) are written once
over [fearless_simd]'s vector types and compiled for each instruction set
level it has (SSE2, SSE4.2, AVX2 and AVX-512 on x86, NEON on AArch64). A
`Decoder` finds the best level when it is made and passes it to every
kernel, which runs at that level through `fearless_simd::dispatch!`.

- Every kernel has a scalar form in `transform/kernels.rs`, which is its
  reference, and finishes a line's last samples with it.
- A kernel gives exactly what its scalar form gives: the same operations in
  the same order, so that a decode is the same on every machine. Its
  property test in `transform/vector/tests.rs` checks it against the scalar
  form, bit for bit, at every level the host can run.
- Code that is scalar but gains from the instruction set's bit instructions,
  as Tier-1's passes do (`lzcnt`, BMI2's shifts), runs inside `dispatch!` the
  same way, with every function on its path `#[inline(always)]`.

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
| `PNJ2K_CORPUS` | A sample of real-world codestreams with a `manifest.tsv` | `cargo xtask corpus` |
| `PNJ2K_OPENJPEG_DIR` | An installed OpenJPEG 2.5 tree with `lib/` (a vcpkg triplet's installed directory, say), for `pnj2k-oracle`'s `openjpeg` feature | your OpenJPEG build |
| `PNJ2K_REF_DECODE` | Another decoder's command line, as a template (`pnj2k_oracle::command`) | you |
| `PNJ2K_REF_ENCODE` | Another encoder's command line, as a template (`pnj2k_oracle::command::EncodeCommand`) | you |

The tests that read them:

| Test | Needs | Checks |
|---|---|---|
| `pnj2k` `tests/conformance.rs` | `PNJ2K_CONFORMANCE` | The 15444-4 Profile 0 and 1 codestreams against their reference images, within ITU-T T.803's peak and mean squared error limits, in lenient and strict mode |
| `pnj2k-oracle` `tests/conformance.rs` | `PNJ2K_CONFORMANCE`, the `openjpeg` feature | What OpenJPEG decodes of the same codestreams |
| `pnj2k-oracle` `tests/corpus.rs` | `PNJ2K_CORPUS`, and the `openjpeg` feature or `PNJ2K_REF_DECODE` | pnj2k against OpenJPEG and against the command-line reference at every discard: reversible codestreams bit for bit, irreversible ones within 2 |
| `pnj2k` `tests/allocations.rs` | `PNJ2K_CORPUS` for one test | A warm decoder decodes into a caller's buffer with no allocation |
| `pnj2k-oracle` `tests/truncation.rs` | `PNJ2K_CORPUS`, and `PNJ2K_REF_DECODE` for one test | Every prefix decodes, reach never falls, damaged copies decode, every prefix decodes as the command-line reference decodes it, and a codestream extended prefix by prefix decodes each as one parsed afresh does |

The decoder is slow unoptimised, so run the data tests in release:

```
cargo nextest run -p pnj2k --release --run-ignored only
cargo nextest run -p pnj2k-oracle --features openjpeg --release --run-ignored only
```

## Fuzzing

`fuzz/` holds [cargo-fuzz] targets in a workspace of its own: `parse`
(parsing and probing any bytes), `decode` (decoding any bytes, cut at any
length and at any discard, within tight limits), `extend` (a codestream
extended over growing prefixes of any bytes, which must decode each as one
parsed afresh does) and `encode` (encoding any image, which must decode in
strict mode at every discard, with every layer where the encoder says, and
exactly where lossless). Fuzzing needs a nightly toolchain:

```
cd fuzz
cargo +nightly fuzz run -O decode -- -timeout=20 -rss_limit_mb=4096
```

Seed the corpus directories (`fuzz/corpus/<target>`, never committed) with
codestreams of your own; `decode` reads its first two bytes as the decode's
parameters and the rest as the codestream. On Windows the sanitizer's
runtime, `clang_rt.asan_dynamic-x86_64.dll`, ships with Visual Studio's
compilers; put its directory on `PATH`.

`cargo xtask corpus --cache <dir> --out <dir>` samples a Second Life
viewer's texture cache: the textures it holds whole, grouped by structure,
a few from each group, and every one with something unusual about it, with
a `manifest.tsv` describing each. `cargo xtask baseline <dir> --pin <core>`
times pnj2k, OpenJPEG, hayro-jpeg2000 and j2k on such a sample on one
pinned core, in release, counts their allocations, and compares every
decode, the command-line reference's too, with OpenJPEG's; `--only
OpenJPEG,pnj2k` times just those two. [docs/performance.md] describes the
method and the numbers.

`pnj2k-oracle`'s `encode_quality` (features `openjpeg` and `quality`)
compares encoders on such a sample: each texture, decoded at full quality,
encoded by pnj2k in the configurations named, by OpenJPEG as an
OpenJPEG-based Second Life viewer uploads, and by the command-line encoder
in `PNJ2K_REF_ENCODE`; each codestream cut at every layer's size and
decoded at full size and with levels discarded; each decode scored by PSNR,
SSIM and SSIMULACRA 2. `--check` decodes every pnj2k codestream in strict
mode, in OpenJPEG and with `PNJ2K_REF_DECODE`; `--time` times the encoders
on one thread:

```
cargo run -p pnj2k-oracle --features openjpeg,quality --release --bin encode_quality -- \
  target/test-data/corpus --encoders pnj2k,openjpeg-w,ref --check
```

## C API

`crates/pnj2k-capi/include/pnj2k.h` is generated. After changing the C API,
run `cargo xtask header` and commit the header with the change.

- Every entry point catches panics (`ffi::catch`), checks every pointer and
  size, and reads and writes the caller's structs by their `struct_size`
  (`ffi::read_in`, `ffi::write_out`). A struct the caller fills holds only
  integers, raw pointers and nullable function pointers, so that any bytes
  are a value of it; enumerations travel as `uint32_t`.
- A new struct's first `struct_size` is its whole size; a later field goes at
  its end, zero meaning its default. Anything that would break a program
  built against an earlier header raises `PNJ2K_ABI_VERSION`.
- The unit tests in `src/tests.rs` call each entry point as C does, with
  NULL pointers, wrong sizes, short buffers and a panic raised inside its
  guard (`tests::hook`). `cargo xtask c-test` compiles
  `ctest/pnj2k_test.c` with the platform's C compiler, warnings as errors,
  links it to the static library and runs it on a tiny codestream it writes;
  it fails if the program does not call every function the header declares.

[cargo-fuzz]: https://github.com/rust-fuzz/cargo-fuzz
[fearless_simd]: https://crates.io/crates/fearless_simd
[docs/performance.md]: docs/performance.md
