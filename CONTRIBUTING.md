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
cargo xtask wasm --test
cargo deny check
```

Build the docs with `RUSTDOCFLAGS="-D warnings"` set. nextest runs no
doctests, hence the separate `--doc` run; without nextest, `cargo test
--workspace` runs both. The doctests include the examples in
`crates/pnj2k/README.md`, which `ReadmeDoctests` in `lib.rs` brings in;
the crate's rustdoc front page is `src/lib.md`.

CI runs the tests in the `ci` profile (`cargo nextest run --workspace
--cargo-profile ci`, `cargo test --workspace --doc --profile ci`):
optimised a little, with debug assertions and overflow checks on, which
runs the suite about ten times as fast. The two tests that hold an
unoptimised build's stack frames to a main thread's stack
(`fit_a_main_threads_stack`) mean something only unoptimised, and run
so as well.

Most of `pnj2k-oracle` lies behind features the commands above leave off,
since they need a reference library to build. With `PNJ2K_OPENJPEG_DIR`
naming an installed OpenJPEG, lint that code too, as CI's encoder job
does:

```
cargo clippy -p pnj2k-oracle --all-targets --features all -- -D warnings
```

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs checks
with `--locked`. Tests and clippy run on Windows, Linux x86-64 and AArch64,
and macOS. Linux x86 also runs tests that require a 32-bit address space.
Other jobs check the minimum supported Rust version, build the fuzz
targets and run each for 45 seconds, those that read codestreams over
seeds from the test data (`cargo xtask seed`) first, and build `pnj2k`
and `pnj2k-capi` docs as docs.rs does, using
nightly, `--cfg docsrs` and every feature. The checks job packages the
three crates published on crates.io and builds each from its package
(`cargo package`). Linux runs Miri and AddressSanitizer checks for the
C API, described under [Unsafe code](#unsafe-code). A Linux job builds the
JavaScript package and runs its Node tests.

Linux also runs tests that require only the public test data.
`cargo xtask testdata` fetches it. The cache key hashes the task's source,
which pins the data commit and paths. A separate Linux job builds and
caches OpenJPEG 2.5.4 at commit
`6c4a29b00211eb0430fa0e5e890f1ce5c80f409f`, named by its signed `v2.5.4`
tag. That job runs oracle unit tests, encoder parameter differentials
and JP2 writer tests with the `openjpeg` feature. Another builds and
caches OpenJPH's tools at commit
`345a8bcd1c7a3908e3870797057277660a412073`, which its tag `0.33.0` names,
and runs `tests/openjph.rs` on them. Tests requiring a private corpus or
the resilience reference run locally.

Beside CI, a pull request's commits are checked for their sign-offs
([`dco.yml`](.github/workflows/dco.yml)), CodeQL analyses the Rust code
and the workflows on `main`, on pull requests and weekly
([`codeql.yml`](.github/workflows/codeql.yml)), and each week the lock
files are checked against the RustSec advisory database
([`advisories.yml`](.github/workflows/advisories.yml)). CI runs on
pushes to `main` and on pull requests, and a new push to a pull request
cancels the run of the push before it. A branch without a pull request
is tested by running CI by hand (`gh workflow run ci.yml --ref
<branch>`).

## Lints

The lints are the workspace's, in the root `Cargo.toml`, and every crate
inherits them: clippy's `pedantic` and `cargo` groups with its default
ones, and the lints named there from its `restriction` group. A lint the
workspace opts out of is listed there with its reason.

- Override a lint for one item with `#[expect(lint, reason = "...")]`,
  which warns once the lint no longer fires there. `#[allow]`, with a
  reason too, is for code that is expanded or compiled more than one way,
  where the lint fires in some and not in others.
- An assertion says what it found: `assert!` and `debug_assert!` carry a
  message outside tests.
- A doc comment opens with one short sentence, on its own paragraph.

## Minimum supported Rust version

Rust 1.89, the `rust-version` in `Cargo.toml`. Check it with
`cargo +1.89 check --workspace --all-targets`. It is raised only for a
feature the code needs, in a commit of its own and a minor release.

## Dependencies

Dependencies of the shipped crates (`pnj2k`, `pnj2k-capi`, `pnj2k-cli`) carry
permissive licences only: `deny.toml` lists them and `cargo deny check` holds
them. `pnj2k-oracle` and `xtask` never ship and are left out of that check.

Dependabot ([`.github/dependabot.yml`](.github/dependabot.yml)) proposes
newer crates for the three lock files, and newer GitHub Actions, each
Monday: minor and patch versions together in one pull request, a major
version alone, each a week after its release. Its pull requests carry no
sign-off, and the sign-off check leaves them out. CI's MSRV job fails an
update that needs a newer Rust than the minimum supported version,
unless only one of `pnj2k-oracle`'s features takes it.

## Features

`parallel` implements `Executor` for rayon's thread pools. The ordinary
tests and clippy run both with and without it in CI.

`unstable-measure` exposes encoding reports through `Report` and
`Encoder::report`, and measurement options through
`EncodeParamsBuilder::chroma_weights` and `EncodeParamsBuilder::pass_skipping`.
The oracle and fuzz targets enable it. These interfaces are outside
semantic versioning and may change without a compatibility guarantee.

## Unsafe code

The codec crate and the command-line tool forbid `unsafe` code
(`#![forbid(unsafe_code)]`). Among the shipped crates, `unsafe` appears
only in the C API. Outside them it appears in development code: the
counting allocators of `pnj2k`'s integration tests, and the OpenJPEG
bindings, heap counting and core pinning of `pnj2k-oracle`.

- Every `unsafe` block has a `// SAFETY:` comment saying why its invariant
  holds (`clippy::undocumented_unsafe_blocks`).
- No panic crosses the C API: each entry point catches it and returns an
  error status.
- The C API's unit tests run under Miri, which fails on undefined
  behaviour in the Rust it runs: a pointer used past the bytes it may
  reach, a write through a borrow that has ended, a read of uninitialised
  memory, a data race. A test that takes minutes under it is marked
  `#[cfg_attr(miri, ignore = "minutes under Miri")]`.
- The same tests, and the C test program, run under AddressSanitizer,
  which catches the library reading or writing past what a caller gave
  it, and a C caller doing so to the library's memory; on Linux,
  LeakSanitizer fails a leak too. The library and the standard library
  are both built with it (`-Zbuild-std`).

These need a nightly toolchain with the `miri` and `rust-src` components:

```
cargo +nightly miri nextest run -p pnj2k-capi
RUSTFLAGS="-Zsanitizer=address" cargo +nightly test -Zbuild-std \
  --target x86_64-unknown-linux-gnu -p pnj2k-capi --lib --tests
cargo +nightly xtask c-test --asan
```

On Windows, name `x86_64-pc-windows-msvc` as the target; the test binary
then needs the directory of MSVC's `cl.exe`, which holds
AddressSanitizer's runtime, on `PATH`. `c-test --asan` puts it there for
the C program.

## SIMD kernels

The vector kernels are written once over [fearless_simd]'s vector types
and compiled for each instruction set level it has: SSE2, SSE4.2, AVX2 and
AVX-512 on x86-64, NEON on AArch64 and simd128 on WebAssembly, with its
scalar fallback elsewhere. The decoder's are in
`crates/pnj2k/src/transform/vector.rs` and the encoder's forward transform
in `crates/pnj2k/src/encoder/vector.rs`. A `Decoder` or an `Encoder` finds
the best level when it is made and passes it to every kernel, which runs
at that level through `fearless_simd::dispatch!`.

- Every kernel has a scalar form, in `transform/kernels.rs` or
  `encoder/kernels.rs`, which is its reference, and finishes a line's last
  samples with it.
- A kernel gives exactly what its scalar form gives: the same operations in
  the same order, so that a decode or an encode is the same on every
  machine. Its property test, in `transform/vector/tests.rs` or
  `encoder/vector/tests.rs`, checks it against the scalar form, bit for
  bit, at every level the host can run.
- Code that is scalar but gains from the instruction set's bit
  instructions, as Tier-1's passes do (`lzcnt` and BMI2's shifts, at AVX2
  and above), runs inside `dispatch!` the same way, with every function on
  its path `#[inline(always)]`.

## Tests

- Unit tests sit beside the code they test; integration tests are in each
  crate's `tests/`. Property tests use proptest.
- A test that needs data from outside the repository is marked
  `#[ignore = "needs <what>: set PNJ2K_<NAME>"]` and panics when its variable
  is not set, rather than passing. `cargo nextest run --workspace
  --run-ignored all` runs them.
- The repository holds no image it may not redistribute. The ISO/IEC 15444-4
  conformance codestreams are fetched, never committed: their notice allows
  them to be used for conformance testing only. So are OpenJPEG's
  nonregression files, which come with no licence. Collections of
  real-world images stay on the machine of whoever holds them.

## The resilience reference

Some tests and tools compare pnj2k with a proprietary command-line JPEG
2000 codec, called **the resilience reference** throughout this
repository. It serves only as a black box: its decoder as a second opinion
on every decode, and on how much of a cut or damaged file can be
recovered, and its encoder as a third encoder in the quality comparisons.
The repository never names it, holds nothing of it, and links nothing
from it: each use runs a command line taken from a `PNJ2K_REF_*` variable,
so any codec whose command line fits the template can stand in.

## Test data and reference tools

| Variable | Holds | Made by |
|---|---|---|
| `PNJ2K_CONFORMANCE` | OpenJPEG's test data at a pinned commit: its conformance directories, the JPEG 2000 files of `input/nonregression`, and the header dumps of `baseline/nonregression` | `cargo xtask testdata` |
| `PNJ2K_HTJ2K_CONFORMANCE` | ITU-T T.803's HTJ2K test codestreams, JPH files and HiFi class at a pinned commit, with the reference images they are held to; the `files` directory of T.803's 2024 electronic attachment holds the same | `cargo xtask testdata` |
| `PNJ2K_OPENJPH_DIR` | A directory holding OpenJPH's `ojph_compress` and `ojph_expand` (0.33.0 was used) | your OpenJPH build |
| `PNJ2K_CORPUS` | A sample of real-world codestreams with a `manifest.tsv` | you; see [Measuring](#measuring) |
| `PNJ2K_OPENJPEG_DIR` | An installed OpenJPEG 2.5.4 tree with `include/openjpeg-2.5` and `lib/` (a vcpkg triplet's installed directory, say), for `pnj2k-oracle`'s `openjpeg` feature; outside MSVC, a `lib/` without the static library links the shared one | your OpenJPEG build |
| `PNJ2K_REF_DECODE` | The resilience reference's decoder command line, as a template (`pnj2k_oracle::command`) | you |
| `PNJ2K_REF_ENCODE` | The resilience reference's encoder command line, as a template (`pnj2k_oracle::command::EncodeCommand`) | you |
| `PNJ2K_REF_TIME` | For `baseline`: a command line that decodes and reports its own time, as a template with `{in}` and `{reduce}`, and `{threads}` for it to be timed over threads | you |
| `PNJ2K_REF_TIME_PATTERN` | For `baseline`: the text that report puts before the seconds | you |

The tests that read them:

| Test | Needs | Checks |
|---|---|---|
| `pnj2k` `tests/conformance.rs` | `PNJ2K_CONFORMANCE` | The 15444-4 Profile 0 and 1 codestreams against their reference images, within ITU-T T.803's peak and mean squared error limits, in lenient and strict mode; and the prefixes of the files fixed point decodes, in fixed point within 2 code values of floating point |
| `pnj2k` `tests/conformance.rs` | `PNJ2K_HTJ2K_CONFORMANCE` | The 40 HTJ2K codestreams, of HT code-blocks alone and of both kinds, against the same reference images, within T.803's class 1h limits in lenient and strict mode, and each set's most precise within class 0h; and T.803 (02/2024)'s HiFi class, its Part 1 and HTJ2K codestreams of 12 bits within Table C.8's limits, by default and in floating point |
| `pnj2k` `tests/jp2_reader.rs` | `PNJ2K_HTJ2K_CONFORMANCE` | ITU-T T.803 G.5: the 20 JPH files parsed in strict mode and decoded; those of the first nine transcoded without loss converted to sRGB against the JP2 files' reference images within Table G.1's peak error, and the tenth's components against theirs exactly |
| `pnj2k` `tests/jp2_reader.rs` | `PNJ2K_CONFORMANCE` | ITU-T T.803 Annex G: the nine JP2 files decoded to sRGB against their reference images within Table G.1's peak error, in lenient and strict mode, and regions of an upsampled decode against the whole |
| `pnj2k` `tests/nonregression.rs` | `PNJ2K_CONFORMANCE` | Every nonregression file probed, parsed in both modes, decoded at several discards into pixels and planes, reached and extended over prefixes, with no panic, within the default limits and a time bound; which files decode, pinned; their headers read as OpenJPEG's dumps read them; two JP2 files' departures from Annex I refused in strict mode; and `kodak_2layers_lrcp.j2c`'s packet header with a 1 where a 0 bit is stuffed taken for damage |
| `pnj2k-oracle` `tests/conformance.rs` | `PNJ2K_CONFORMANCE`, the `openjpeg` feature | What OpenJPEG decodes of the same codestreams |
| `pnj2k-oracle` `tests/nonregression.rs` | `PNJ2K_CONFORMANCE`, the `openjpeg` feature | pnj2k against OpenJPEG on the nonregression files: the same samples where both decode, and the files they disagree on listed with the reasons |
| `pnj2k-oracle` `tests/openjph.rs` | `PNJ2K_OPENJPH_DIR` | pnj2k against OpenJPH on HTJ2K codestreams, each way: what pnj2k encodes with HT code-blocks decoded by both, and what OpenJPH encodes decoded by both; reversible codestreams bit for bit, irreversible ones within 2 |
| `pnj2k-oracle` `tests/corpus.rs` | `PNJ2K_CORPUS`, and the `openjpeg` feature or `PNJ2K_REF_DECODE` | pnj2k against OpenJPEG and against the resilience reference at every discard: reversible codestreams bit for bit, irreversible ones within 2 |
| `pnj2k` `tests/allocations.rs` | `PNJ2K_CORPUS` for one test | A warm decoder decodes into a caller's buffer with no allocation |
| `pnj2k-oracle` `tests/truncation.rs` | `PNJ2K_CORPUS`, and `PNJ2K_REF_DECODE` for one test | Every prefix decodes, reach never falls, damaged copies decode, every prefix decodes as the resilience reference decodes it, a codestream extended prefix by prefix decodes each as one parsed afresh does, and every prefix, with one every 32 bytes of a texture's first 4096, decodes in fixed point within 2 code values of the floating point the others decode in |
| `pnj2k-oracle` `tests/second_life.rs` | `PNJ2K_CORPUS` | Every fifth texture, decoded and encoded again with the Second Life preset and some of its levers, gives the codestreams whose digests `second-life-digests.tsv` beside the sample holds; `PNJ2K_SECOND_LIFE_RECORD` writes that file, only ever from the preset as verified in world |

`pnj2k`'s `tests/encode_params.rs` encodes valid combinations of the
encoder's parameters, which `tests/encode_cases` draws, and decodes each
strictly; `pnj2k-oracle`'s `tests/encode_params.rs`, with the `openjpeg`
feature, decodes the same cases in OpenJPEG and compares. CI runs both.
To run the differential locally, set `PNJ2K_OPENJPEG_DIR` to an OpenJPEG
2.5.4 installation and run:

```
cargo test -p pnj2k-oracle --release --features openjpeg --lib --test encode_params --test jp2_files
```

For a library-only installation from OpenJPEG's source, use CMake with
`BUILD_SHARED_LIBS=OFF`, `BUILD_CODEC=OFF`, `BUILD_TESTING=OFF`, and
`CMAKE_INSTALL_LIBDIR=lib`. Set `CMAKE_INSTALL_PREFIX` to the directory
that `PNJ2K_OPENJPEG_DIR` will name, then build and install. This needs a
C compiler and CMake; the codec executables' image-library dependencies
are unnecessary.

The CI tests work with stock OpenJPEG. Weighted lossy colour encodes require
the `opj_set_component_weights` extension found in patched builds. The
oracle checks the installed headers at build time and rejects weighted
lossy requests with three or more components when the extension is
unavailable. Reversible and one- or two-component encodes do not apply
these weights and work with either build.

`pnj2k`'s `tests/second_life.rs` holds the preset's codestreams for
generated images to digests in the test itself, with no data needed.
Every Second Life viewer reads those bytes, so a change to the encoder
leaves both tests passing; a change that must alter the preset's output
is a decision of its own, which records the digests again.

The decoder is slow unoptimised, so run the data tests in release; the
nonregression test's time bound assumes it. With only the test data at
hand:

```
cargo test -p pnj2k --release --test conformance --test jp2_reader --test nonregression -- --include-ignored
cargo test -p pnj2k-oracle --features openjpeg --release --test conformance --test nonregression --test encoder_floor -- --include-ignored
```

and with every variable set:

```
cargo nextest run -p pnj2k --release --run-ignored only
cargo nextest run -p pnj2k-oracle --features openjpeg --release --run-ignored only
```

## Fuzzing

`pnj2k`'s `tests/fuzz_oracles.rs` runs the extension and region targets'
checks on generated full, truncated, damaged and subsampled images in
the ordinary test suite. Extension compares incremental packet reads
with fresh packet reads, so both must meet the aggregate layout limit.
Regions compare serial and threaded outcomes as well as cropped samples,
the threads of one group or of several, which split a tile's rows into
two bands; only extra worker buffers exceeding the decoded-byte limit
may make the threaded request fail where the serial request succeeds.
`tests/transcode_lenient.rs` runs the transcode target's check on inputs
built to break what a lenient decode works around, on mutants of
encoder-made codestreams, and on the inputs under
`fuzz/regressions/transcode`; with the test data and the corpus, on those
too.

`fuzz/` holds [cargo-fuzz] targets in a workspace of its own, and
`fuzz/capi/` the C API's target in another. Fuzzing needs a nightly
toolchain:

```
cd fuzz
cargo +nightly fuzz run -O decode -- -timeout=20 -rss_limit_mb=4096
```

Both workspaces build with overflow checks and debug assertions, which
`cargo fuzz -O` otherwise turns off (their `[profile.release]`): an
overflow that wraps would leave nothing for the fuzzer to see. They cost
the decode target about a tenth of its speed.

The C API's target runs from the repository's root:

```
cargo +nightly fuzz run -O --fuzz-dir fuzz/capi capi -- -timeout=30 -rss_limit_mb=4096
```

It builds the C API with its `parallel` feature, so that a decode or an
encode the input spreads over threads runs on rayon's executors, which no
other target reaches.

On Windows add `--no-include-main-msvc` to its builds and runs: its
dependency on `pnj2k-capi` builds that crate's DLL too, which does not
link with the `/include:main` cargo fuzz hands every link there, so its
build script hands it to the fuzz binary alone.

Each target reads its input as follows:

| Target | Input | Checks |
|---|---|---|
| `parse` | Any bytes | Probing and parsing in both modes never panic; a parse, and a main header read alone (`parse_main_header`), agree with the probe on the size and components; a parse lists its markers (`Codestream::markers`); and a codestream parsed again (`parse_again`) over the first half of the bytes, then over them all, is each time what a fresh parse of them gives, or fails as it does |
| `decode` | Byte 0: bits 0-2 the levels discarded, bit 3 strict mode, bit 4 planes rather than pixels, bits 5-7 one more than the layers to decode (0 for all). Byte 1: where to cut the data, in 255ths of its length (255 keeps it whole); its bit 0 asks for fixed point, or floating-point planes. The rest: the codestream | Decoding, within tight limits, never panics or allocates past them |
| `extend` | Bytes 0 and 1: two places to cut the data, in 255ths of its length. Byte 2: bits 0-1 the levels discarded, bit 2 fixed point, bit 3 planes, bits 4-5 one less than the threads the decodes spread over. The rest: the codestream | A codestream extended over the three prefixes decodes each, on the decoder that decoded the shorter ones, as one parsed afresh does on a new decoder; its reach (`Codestream::reach`, found without a decode) is the fresh codestream's and, where the decode is of planes at full resolution, the decode's |
| `oracles` | Byte 0: bits 0-1 the check, bits 2-4 the levels discarded, bit 5 fixed point (floating-point planes where it is clear), bit 6 16-bit pixels, bit 7 strict mode. Byte 1: where to cut the data, as `decode`'s. Byte 2: for check 0, bit 0 rows flipped and bits 1-3 the pixels a row's stride runs past it; for checks 1 and 2, where the first codestream or the prefix ends, in 255ths of the data. The rest: the codestream | 0: a decode into a caller's buffer of the least length it may have, made twice by one decoder, writes the pixels, reach and warnings `decode` gives, or fails as it does; 1: a decoder that decoded another codestream first (or, where byte 2 is 0, the same one with another request) decodes into pixels and planes as a new decoder does; 2: a codestream parsed from a prefix and decoded, then parsed again (`parse_again`) or extended over more of the data and decoded by the same decoder, decodes as a fresh parse on a new decoder does; 3: of a codestream that parses strictly, whole and with no warning, each layer's end (`layer_ends`) cuts the shortest prefix holding the layer, or under packed packet headers one that holds it |
| `region` | Bytes 0 and 1: as `decode`'s. Bytes 2 to 5: the region's left edge, top edge, width and height, in 255ths of the image's as decoded. Byte 6: bits 0-1 one less than the threads the region's decode spreads over, bit 2 those threads in two groups (`Executor::groups`), or three where bit 3 says, bit 4 the groups' jobs run in turn on the caller's thread. The rest: the codestream | A region decodes, over any threads, of one group or of several, which split a tile's rows into two bands, to the pixels, or the samples of each plane, that a decode of the whole image on one thread has there |
| `transcode` | Byte 0: bits 0-1 the layers written (0 one, 1 the input's, 2 the input's exactly, 3 all three forms), bit 2 a magnitude bound of 8 and four times bits 3-5, bits 6-7 one less than the threads. Byte 1: where to cut the data, as `decode`'s, but 254 keeps it whole too. The rest: the Part 1 codestream or JP2 file | Transcoding, within tight limits, never panics, and `fuzz_targets/transcode_check.rs` holds it to what a lenient decode gives: parsed leniently, the data transcodes wherever a lenient decode of it succeeds (but for a limit, a prefix that holds no layer whole and a code-block deeper than the decoder holds), and an HTJ2K codestream (one of whose tile-components codes HT code-blocks) or a JPH file passes through as it is; the output decodes, as floating-point planes, at every discard and every layer it keeps, to the samples a lenient decode of the input gives there, bit for bit, unless passes were dropped to the bound; it parses and decodes strictly with no warning, but where it carries a colour transform over components of other bit depths or a region shift past 37, which a strict decode refuses with that flaw's warning alone; the report's warnings are the decode's, each tile's code-block warnings in any order; on threads it writes the bytes one thread writes; and parsed strictly, the data transcodes where a strict decode succeeds, to the bytes it transcodes to parsed leniently, and is refused where one fails |
| `icc` | Byte 0: bits 0-1 the image's channels less 1 (grey, grey and alpha, RGB, RGBA), bit 2 16-bit output, bit 3 strict mode, bit 4 an enumerated colour space (the next four bytes) rather than an ICC profile, bit 5 a JPH file around an HTJ2K codestream, in which bit 4 asks for a parameterised colour space (method 5: H.273's colour primaries, transfer characteristics and matrix coefficients, two bytes each, then the range byte) rather than any profile (method 3), bit 6 channel definitions that make the last channel opacity. The rest: the profile or colour space, in the colour specification box of a JP2 or JPH file around a small lossless codestream of that many channels | A conversion to sRGB never panics, gives the shape `decoded_shape` gives or fails as it does, and gives the same pixels again; a conversion of planes never panics |
| `capi` (`fuzz/capi`) | Byte 0: twice it, the bytes after it that choose the calls, every choice its first value once they run out. The choices: whether the caller's allocator refuses and when, and when it raises the decode's cancellation token; whether the run makes a pool, of how many threads, and which of its decodes, encodes and transcodes name it; decoding (parse, or parse the main header alone, describe, extend, decode into the caller's buffer or the library's, or into planes, by codestream or by bytes, with a cancellation token), encoding (interleaved rows or planar components, with or without parameters, codestream parameters and JP2 parameters), resizing, probing, or transcoding (a parse of the data or a prefix, now and then strict, then a transcode with or without parameters and a report, its output decoded back, whatever the transcode repaired, carried or passed through); and every struct's size (now and then not whole words), buffer's size and stride (a component's to its last sample), flag and parameter array, now and then a pointer NULL where its count, size or `fields` bit says it holds something. The rest: the codestream, or the samples, repeated | Under AddressSanitizer, no call reads or writes past what a pointer claims, on either side; every call returns a status the library names, never `PNJ2K_INTERNAL`, and fails where a struct it is given alone claims a size that is not whole words; a call that reads such a NULL pointer refuses it as `PNJ2K_INVALID_ARGUMENT`, or for an image's, read after the parameters, as `PNJ2K_INVALID_REQUEST` where those are refused; a pool has the threads asked for, no more than the machine runs; a decoder's, encoder's or transcoder's message is set exactly where a call on it failed, and a transcoder keeps no warning of a call that failed, nor of a strict one; a transcode's report sets none but the flags the header names, and one that passed its input through gives it as it was; a call that succeeds zeroes a struct it fills past the fields it knows, and one that fails leaves its image, buffer or report as it was and its out pointer NULL; a token is raised exactly where the caller or its allocator raised it; the library gives back through the caller's allocator, with the size and alignment it took, all it took from it |
| `encode` | Byte 0: even for Second Life's upload profile, odd for Part 1's parameters. For the profile, bytes 1 and 2: width and height less 1, modulo 128; byte 3: channels less 1, modulo 5; bytes 4 and 5: flags for the wavelet, content, weighting, packet lengths, fill, row flip, quality cap and resize. For Part 1, bytes 1 to 12: the image's size, components, precision, sign and origin, and the levels, code-blocks and style, progression and tile-parts, markers, layers, quantisation, tiles, region of interest, profile and JP2 output. The rest: samples, repeated to fill the image | The codestream parses and decodes in strict mode at every discard (and, for Part 1, with every number of layers), each of the profile's layers ends where the encoder reports, and a lossless encode decodes to the image; Part 1's parameters the encoder refuses as such are passed over |
| `cli_read` | Any bytes: the image file | The command-line tool's readers of the images it encodes, PNG, PGM, PPM, PAM and PGX, never panic, and give width by height pixels of their channels, each sample within its bits, and of a PNG no more bytes of samples than 1100 times the file's and 64 MiB more; the target compiles the tool's own modules, which it keeps to its binary |
| `encode_params` | Bytes 0 to 21: the image's size, origin, components, precision and sign, each component's separation and parameters of its own, the progression and its changes, the colour transform, tiles and how bytes are shared out among them, layers, wavelet, levels, HT code-blocks and threads. Byte 22: what the encoder encodes first, and the side of that image. The rest: samples, repeated to fill each component | With what `encode` leaves alone (subsampled components, a component's own parameters in COC and QCC, progression changes in POC, tiles each allocated on its own, the colour transform asked on or off), the codestream parses and decodes in strict mode at every discard and with every number of layers, and a lossless encode decodes to the image; an encoder that encoded another image with other parameters (`set_params`), or this one, writes the bytes a new encoder writes, and so it does on threads, unless it refuses the memory they take; parameters the encoder refuses as such are passed over |

Corpus directories (`fuzz/corpus/<target>`) are never committed. An
input that made the `transcode` target fail is, once fixed, shrunk (for
example with `cargo fuzz tmin`) and kept under
`fuzz/regressions/transcode`, named after what it holds, where
`tests/transcode_lenient.rs` checks it as the target reads it. Seed
`parse` with codestreams as they are; `decode`, `extend`, `region`,
`transcode` and `oracles` with the same codestreams behind their
parameter bytes; `icc` with ICC profiles behind its byte (`\000` for
grey, `\002` for RGB); `capi` with the same codestreams behind a `\000`,
which decodes each with every default; `cli_read` with PNG, PGM, PPM,
PAM and PGX files; `encode` and `encode_params` need no seeds.
`cargo xtask seed` seeds `parse`, `decode`, `extend`, `region`,
`transcode` and `oracles` from the JPEG 2000 files of the test data
(`cargo xtask testdata`): the conformance files, the nonregression files,
and the HTJ2K test codestreams, HiFi codestreams and JPH files, each
behind parameter bytes that decode it at full resolution in lenient mode:
`decode` and `region` on the whole data, with the 9/7 in fixed point
(`region` a third of the image wide and half of it high, on two threads),
`extend` cut at a third and two thirds, and `oracles` into a caller's
buffer; `transcode` takes the whole data to one layer on one thread. It
skips files over 1 MiB; `--data`, `--htj2k-data`, `--out` and
`--max-bytes` change where it reads the two sets of test data, where it
writes and that size. A seed is named after its directory and file, so
seeding again keeps the rest of a corpus.

The conformance data's JP2 files hold three profiles: file5's and
file7's are three-component, file8's monochrome. The profile is the
colour specification box's contents past its first three bytes.

On Windows the sanitizer's runtime, `clang_rt.asan_dynamic-x86_64.dll`,
ships with Visual Studio's compilers; put its directory on `PATH`. A panic
there aborts past libFuzzer's handlers, so each target saves the input it
was running itself, as `panic-<hash>` beside libFuzzer's artifacts
(`fuzz_targets/held.rs`).

What the corpora reach:

```
cargo +nightly xtask fuzz-coverage
```

builds every target of both workspaces with coverage instrumentation,
runs each corpus once, one after another, and reports by file which of
the library's, the C API's and the command-line tool's readers' lines the
targets reached together, as text and as HTML under
`target/fuzz-coverage/html`. A file the corpora barely reach wants seeds
or a target. `--corpus <dir>` reads `<dir>/<target>` in place of each
workspace's `corpus/<target>`, `--jobs <n>` runs `n` corpora at once (a
corpus run can hold a gigabyte and a core for many minutes), and naming
targets covers those alone. It needs nightly's `llvm-tools` component.
(`cargo fuzz coverage` names every corpus file on one command line,
which is too long for Windows.)

## Measuring

A corpus sample contains codestreams (`.j2c`) and a tab-separated
`manifest.tsv` with a header row and one row per file. Corpus tests read
`file`, `wavelet`, `levels` and `oddities`. The `wavelet` column uses COD's
transformation values: 1 for 5/3 and 0 for 9/7. `oddities` is a
comma-separated list, where `psot` marks a tile-part longer than the data.
`encode_quality` uses the first column as the file name.

`cargo xtask baseline <dir> --pin <core>` times pnj2k, OpenJPEG,
hayro-jpeg2000 and j2k in release mode on one pinned core. It counts
allocations and compares decodes with the resilience reference when
configured, otherwise with OpenJPEG. `--only OpenJPEG,pnj2k` times those
two decoders. `--threads 1,2,4,8` times pnj2k, OpenJPEG and a
`PNJ2K_REF_TIME` template with `{threads}` over each of those thread
counts, with `--pin` given a core for each thread. `--only` can also
name `pnj2k-fresh`, pnj2k with a decoder and buffers made anew for each
decode, and `cargo xtask baseline --mimalloc <dir>` builds the harness
with mimalloc as its Rust code's allocator; OpenJPEG's heap is then not
counted. [docs/performance.md] describes the method and results.

`pnj2k-oracle`'s `encode_quality` (features `openjpeg` and `quality`)
compares encoders on such a sample: each texture, decoded at full quality,
encoded by pnj2k in the configurations named, by OpenJPEG as an
OpenJPEG-based Second Life viewer uploads, and by the resilience
reference's encoder in `PNJ2K_REF_ENCODE`; each codestream cut at every
layer's size and decoded at full size and with levels discarded; each
decode scored by PSNR, SSIM and SSIMULACRA 2. `--every 5` takes every
fifth texture. `--check` decodes every pnj2k codestream in strict mode, in
OpenJPEG and with `PNJ2K_REF_DECODE`; `--time` times the encoders on one
thread:

```
cargo run -p pnj2k-oracle --features openjpeg,quality --release --bin encode_quality -- \
  target/test-data/corpus --encoders pnj2k,openjpeg-w,ref --check
```

## C API

`crates/pnj2k-capi/include/pnj2k.h` is generated. After changing the C API,
run `cargo xtask header` and commit the header with the change.

- Every entry point runs inside a guard (`ffi::with` for one that takes a
  decoder or an encoder, `ffi::guard` otherwise) that catches panics,
  checks every pointer and size with checked arithmetic, and reads and
  writes the caller's structs by their `struct_size` (`ffi::read_in`,
  `ffi::write_out`). A struct the caller fills holds only integers, raw
  pointers and nullable function pointers, so that any bytes are a value
  of it; enumerations and statuses travel as `uint32_t`.
- Every struct's padding is a field named `reserved`, which callers zero
  and the library refuses otherwise. A struct's smallest `struct_size`
  (`Versioned::MIN_SIZE`) is its size in the first ABI that had it,
  written out; a later field goes at its end, zero meaning its default.
  `ffi::caller_size` takes sizes from that up to 4096 that are a multiple
  of the struct's alignment, as `sizeof` is, so that no field is read in
  part. Anything that would break a program built against an earlier header
  raises `PNJ2K_ABI_VERSION`.
- The unit tests in `src/tests.rs` call each entry point as C does, with
  NULL pointers, wrong sizes, short buffers and a panic raised inside its
  guard (`tests::hook`), and check every struct's layout. `cargo xtask
  c-test` compiles `ctest/pnj2k_test.c` as C99 and as C++11 with the
  platform's compiler, warnings as errors, links each to the static
  library and runs both on a tiny codestream it writes; the program checks
  every struct's layout too, and the task fails if it does not call every
  function the header declares. Unit tests also run under Miri and
  AddressSanitizer. The C and C++ programs run under AddressSanitizer
  (see [Unsafe code](#unsafe-code)). `cargo nextest run -p pnj2k-capi
  --features mimalloc` and `cargo xtask c-test --mimalloc` run the unit
  tests and the programs on a library whose memory comes from mimalloc.

## JavaScript bindings

`crates/pnj2k-wasm` binds the codec for JavaScript with [wasm-bindgen].
`cargo xtask wasm` builds it for `wasm32-unknown-unknown` with simd128 on,
which fearless_simd picks at build time on WebAssembly rather than at run
time, in the `wasm` profile (release with fat LTO), then writes the
package into `target/wasm/pkg` with wasm-bindgen's `--target web`, the
name and producers sections left out. It builds the crate twice: with its
default features, `encode` and `transcode`, as `pnj2k.js`, and with none,
as `decode.js`, the decode-only module, whose features the linker leaves
the encoder and the transcoder out of. `Cargo.toml`'s `wasm` profile says
why the modules are not optimised for size. `cargo xtask wasm --test`
runs `tests/*.test.mjs` on the
package with Node's test runner. The task needs the target (`rustup target
add wasm32-unknown-unknown`), Node 20 or later, and `wasm-bindgen-cli` at
the version of `wasm-bindgen` that Cargo.lock holds, which it checks:

```
cargo install wasm-bindgen-cli --version <that version> --locked
```

The crate also builds for the host, so that the workspace's clippy runs
cover it, but it binds nothing there. Lint the wasm builds too, whole and
decoding alone, as CI does:

```
cargo clippy -p pnj2k-wasm --target wasm32-unknown-unknown -- -D warnings
cargo clippy -p pnj2k-wasm --target wasm32-unknown-unknown --no-default-features -- -D warnings
```

Code that only the encoder or the transcoder uses goes behind
`#[cfg(feature = "encode")]` or `#[cfg(feature = "transcode")]`, and its
TypeScript in that feature's section of `src/types.rs`.

- An option object is read by `js::Options`, which refuses keys it does
  not know and values of the wrong type (`TypeError`) or range
  (`RangeError`) before anything is decoded or encoded. A new option goes
  in the crate's key list, its TypeScript interface in `src/types.rs`,
  and the README.
- Results are plain objects, built in `src/js.rs`, whose TypeScript
  interfaces `src/types.rs` declares; only `Codestream`, `Decoder`,
  `Encoder` and `Transcoder`, which keep memory between calls, are
  classes. pnj2k's errors become `Pnj2kError`s whose `code` names the
  `Error` variant.

[wasm-bindgen]: https://github.com/wasm-bindgen/wasm-bindgen

## Releasing

`pnj2k`, `pnj2k-capi` and `pnj2k-cli` are published on crates.io, all at
the workspace's version; `pnj2k-oracle` and `xtask` are not. A version
starts with a commit of its own that raises `version` in `Cargo.toml`,
and `pnj2k`'s in `[workspace.dependencies]`, with the three lock files
(the workspace's and the two fuzz targets'), the versions that the
READMEs, `crates/pnj2k/src/lib.md`, `SECURITY.md` and `docs/c-api.md`
name, and a CHANGELOG section headed `## [X.Y.Z] - Unreleased`. To
release it:

1. Date the CHANGELOG section, add its link,
   `[X.Y.Z]: https://github.com/AlchemyViewer/pnj2k/releases/tag/vX.Y.Z`,
   at the end of the file, and commit.
2. Once CI has passed on that commit, tag it `vX.Y.Z`, an annotated tag,
   and push the tag.
3. From a clean checkout of the tag,
   `cargo publish --dry-run --locked -p pnj2k -p pnj2k-capi -p pnj2k-cli`
   and then the same without `--dry-run` publish the three crates, `pnj2k`
   first.
4. Make the GitHub release from the tag, its notes a summary of the
   CHANGELOG section with a link to it. Publishing it starts
   [`release.yml`](.github/workflows/release.yml), which builds the
   command-line tool and the C library for Linux, Windows and macOS on
   x86-64 and AArch64 and attaches them to the release, each archive
   with a SHA-256 file and a build provenance attestation.

[cargo-fuzz]: https://github.com/rust-fuzz/cargo-fuzz
[fearless_simd]: https://crates.io/crates/fearless_simd
[docs/performance.md]: docs/performance.md
