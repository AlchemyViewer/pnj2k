# pnj2k

Paranoid J2K: a JPEG 2000 codec in Rust, with a C API.

> **Status:** early development. The decoder handles all of Part 1, with
> fast paths for single-tile 8-bit images, from Rust and from C; the encoder
> writes Second Life's upload profile; no API is stable.

pnj2k decodes and encodes JPEG 2000 Part 1 (ISO/IEC 15444-1, [ITU-T T.800])
codestreams and JP2 files. It is built for images like Second Life's
textures: one tile, 8 bits a sample, a few components, decoded at a reduced
resolution from a prefix of the file. Those take paths written for them;
every other Part 1 image decodes by the general ones.

## Goals

- **All of Part 1 by default.** Every progression order, precincts, tiles,
  regions of interest, both wavelets and both colour transforms, at any
  precision Part 1 allows. A strict mode reports every departure from the
  standard; the default mode decodes what it can and lists what it worked
  around.
- **A prefix decodes.** A file cut short decodes to the best image its whole
  packets give, and the result says how much of each resolution that was.
- **Fast.** SSE4.2, AVX2, AVX-512 and NEON kernels chosen at run time,
  through [`fearless_simd`], no work for samples a request does not need, and
  no allocation when a decoder decodes a texture into a caller's buffer
  again. [docs/performance.md] has the numbers.
- **An encoder for Second Life's uploads** that every viewer streams, with
  better quality for its bytes than OpenJPEG's at every layer.
- **Safe on hostile input.** No panic on any input, held by fuzzing. The
  codec has no `unsafe` code; the C API's lives in its own crate.

Not covered: Part 2 extensions, Motion JPEG 2000, JPIP, JPX and HTJ2K (Part
15). A codestream that needs them is refused with an error naming what it
needs.

## Crates

| Crate | |
|---|---|
| [`pnj2k`](crates/pnj2k) | The codec. |
| [`pnj2k-capi`](crates/pnj2k-capi) | The C API: static and shared libraries, and `pnj2k.h`. |
| [`pnj2k-cli`](crates/pnj2k-cli) | The `pnj2k` command-line tool. |
| [`pnj2k-oracle`](crates/pnj2k-oracle) | Development only: reference implementations for differential tests. |
| [`xtask`](xtask) | Development tasks: `cargo xtask help`. |

## Building

Rust 1.89 or later.

    cargo build --workspace --release

For other applications, [cargo-c] builds and installs the C library as
`pnj2k`, with its header and a pkg-config file:

    cargo cinstall --package pnj2k-capi --release --prefix /usr/local

[docs/c-api.md](docs/c-api.md) describes the C API.

How to test and what a change needs before it is sent are in
[CONTRIBUTING.md](CONTRIBUTING.md); how to report a security problem is in
[SECURITY.md](SECURITY.md).

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <https://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in the work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
[cargo-c]: https://github.com/lu-zero/cargo-c
[`fearless_simd`]: https://crates.io/crates/fearless_simd
[docs/performance.md]: docs/performance.md
