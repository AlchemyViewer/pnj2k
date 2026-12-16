# pnj2k

[![CI](https://github.com/AlchemyViewer/pnj2k/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/AlchemyViewer/pnj2k/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/pnj2k.svg)](https://crates.io/crates/pnj2k)
[![docs.rs](https://img.shields.io/docsrs/pnj2k)](https://docs.rs/pnj2k)
[![MSRV 1.89](https://img.shields.io/badge/rustc-1.89+-orange.svg)](#minimum-supported-rust-version)
[![Licence: MIT OR Apache-2.0](https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0-blue.svg)](#licence)

**A fast, memory-safe JPEG 2000 codec written in Rust.** Use it to read
and write JPEG 2000 and HTJ2K images from Rust, C or C++, JavaScript or
the command line.

pnj2k was built for streaming: decoding thousands of images, often at
reduced size, often from files that have not finished downloading. It is
fast at that job, and it handles JPEG 2000 images in general too.

- **Fast.** On one core it decodes 2.2 to 2.6 times as many megapixels a
  second as OpenJPEG 2.5.4, and encodes 1.8 to 1.9 times as many
  ([measurements](docs/performance.md)). It picks SSE2 up to AVX-512,
  NEON or WebAssembly SIMD at run time, and gives the same output on
  every one of them.
- **Progressive.** It decodes a file before the whole file has arrived,
  and at any resolution: from a thumbnail made of the first few hundred
  bytes up to the full image.
- **Safe on untrusted input.** The codec and the command-line tool
  contain no `unsafe` code. Fuzz targets cover parsing, decoding,
  encoding, transcoding and the C API, and
  [`Limits`](https://docs.rs/pnj2k/latest/pnj2k/struct.Limits.html) caps
  the memory a hostile file can make it ask for.
- **Thorough.** It decodes and encodes JPEG 2000 Part 1 and HTJ2K, and
  turns Part 1 files into HTJ2K without decoding them to pixels. It is
  tested against the ISO/IEC 15444-4 conformance suite
  ([compliance statement](docs/compliance.md)).
- **Usable from many languages.** It ships as a Rust crate, a C library
  with a stable ABI, an npm package compiled to WebAssembly, and a
  command-line tool.

> [!NOTE]
> Version 0.3 is a beta: the Rust API may change in 0.4. The C API has a
> separate ABI version, currently 6.

## Contents

- [Try it in a minute](#try-it-in-a-minute)
- [Use it from Rust](#use-it-from-rust)
- [Use it from C or C++](#use-it-from-c-or-c)
- [Use it from JavaScript](#use-it-from-javascript)
- [JPEG 2000 in five minutes](#jpeg-2000-in-five-minutes)
- [What it supports](#what-it-supports)
- [Performance](#performance)
- [Compliance](#compliance)
- [Known limits](#known-limits)
- [Safety and security](#safety-and-security)
- [What's in the repository](#whats-in-the-repository)
- [Getting help and contributing](#getting-help-and-contributing)
- [Licence](#licence)

## Try it in a minute

You need a Rust toolchain ([rustup.rs](https://rustup.rs)). Install the
command-line tool from crates.io:

```sh
cargo install pnj2k-cli
```

This installs a program called `pnj2k`. Give it any `.jp2`, `.j2k` or
`.j2c` file:

```sh
# What is in this file? (size, components, tiles, layers, ...)
pnj2k info photo.jp2

# Decode it to PNG, at full size and at one eighth of the size.
# Small decodes skip most of the work, so they are much faster.
pnj2k decode photo.jp2 -o photo.png
pnj2k decode photo.jp2 -o thumbnail.png --reduce 3

# Encode a PNG losslessly, or lossy in quality layers for streaming:
# the first 600 bytes, the first 2000, then up to a PSNR of 40 dB.
pnj2k encode photo.png -o photo.j2c --lossless
pnj2k encode photo.png -o layered.j2c --layers 600,2000,psnr:40

# Rewrite a codestream as HTJ2K without decoding it to pixels, and
# check that the result decodes to the same samples.
pnj2k transcode photo.j2c -o photo.jhc --check
```

Run `pnj2k help`, or `pnj2k help <command>`, for every option.
[crates/pnj2k-cli/README.md](crates/pnj2k-cli/README.md) documents each
command in full, with its exit codes and JSON output.

## Use it from Rust

Add the crate to `Cargo.toml` (Rust 1.89 or later):

```toml
[dependencies]
pnj2k = "0.3"
```

To decode a file, parse it, then hand it to a `Decoder`:

```rust
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("texture.j2c")?;

    // Lenient mode works around damaged or truncated files and reports
    // what it worked around as warnings; strict mode fails on them.
    let codestream = Codestream::parse(&data, Mode::Lenient)?;

    // reduce(1) discards one resolution level: half the width and height.
    let request = DecodeRequest::new().reduce(1);
    let image = Decoder::new().decode(&codestream, &data, &request)?;

    println!("{}x{}, {:?}", image.width(), image.height(), image.format());
    for warning in image.warnings() {
        eprintln!("worked around: {warning}");
    }
    let _pixels: Option<&[u8]> = image.as_u8(); // interleaved, 8 bits a sample
    Ok(())
}
```

To encode, describe your pixels with an `ImageRef` and choose the
parameters:

```rust
use pnj2k::encode::Layer;
use pnj2k::{EncodeParams, Encoder, ImageRef};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (width, height) = (64, 64);
    let rgba = vec![200u8; width * height * 4];
    // The pixels, width, height, bytes from one row to the next, channels.
    let source = ImageRef::new(&rgba, width as u32, height as u32, width * 4, 4);

    // Lossless, in two quality layers: a preview of about 4000 bytes,
    // then everything else.
    let lossless = EncodeParams::builder()
        .reversible(true)
        .layers(&[Layer::Bytes(4000), Layer::All])
        .build()?;
    std::fs::write("lossless.j2c", Encoder::new(lossless).encode(&source)?)?;

    // Lossy, in layers a streaming client can fetch one after another:
    // the first 600 bytes, the first 2000, then up to a PSNR of 40 dB.
    let streamed = EncodeParams::builder()
        .layers(&[Layer::Bytes(600), Layer::Bytes(2000), Layer::Psnr(40.0)])
        .build()?;
    std::fs::write("streamed.j2c", Encoder::new(streamed).encode(&source)?)?;
    Ok(())
}
```

Where to go next:

- [crates/pnj2k/README.md](crates/pnj2k/README.md) is the guide to the
  crate. It covers decoding into your own buffer, component planes,
  decoding a file that is still arriving, limits, the encoder's options
  and threads.
- [docs.rs/pnj2k](https://docs.rs/pnj2k) is the API reference.
- [crates/pnj2k/examples](crates/pnj2k/examples) holds small programs
  you can run, for example
  `cargo run --release --example decode -- image.j2c out.ppm 1`.

## Use it from C or C++

Build the static and shared libraries with
`cargo build --package pnj2k-capi --release`. Or install the library as
`pnj2k`, with its header and a pkg-config file, through [cargo-c]:

```sh
cargo cinstall --package pnj2k-capi --release --prefix /usr/local
```

This decodes at half size, into pixels the library allocates:

```c
#include <pnj2k.h>
#include <stdio.h>
#include <string.h>

int decode_half(const uint8_t *data, size_t len) {
    if (pnj2k_abi_version() != PNJ2K_ABI_VERSION) {
        return -1; /* built against another pnj2k */
    }
    pnj2k_decoder *dec = pnj2k_decoder_new(NULL);
    if (!dec) {
        return -1;
    }

    pnj2k_decode_params params;
    memset(&params, 0, sizeof params);
    params.struct_size = sizeof params;
    params.reduce = 1;

    pnj2k_image image;
    memset(&image, 0, sizeof image);
    image.struct_size = sizeof image; /* pixels NULL: the library allocates */

    int result = -1;
    if (pnj2k_decode(dec, data, len, &params, &image) == PNJ2K_OK) {
        printf("%ux%u, %zu bytes\n", image.width, image.height, image.size);
        pnj2k_image_free(&image);
        result = 0;
    } else {
        fprintf(stderr, "pnj2k: %s\n", pnj2k_decoder_last_error(dec));
    }
    pnj2k_decoder_free(dec);
    return result;
}
```

[docs/c-api.md](docs/c-api.md) describes the whole C API. It covers the
ABI, who owns what, threads, custom allocators, warnings, cancellation,
the encoder and the transcoder.

## Use it from JavaScript

`cargo xtask wasm` builds an npm package into `target/wasm/pkg`. The
package holds the codec compiled to WebAssembly with SIMD. It runs in
browsers, web workers, bundlers, Deno and Node. It decodes, encodes,
resizes and transcodes as the C API does, and it can decode a stream as
the stream arrives. It runs on one thread, so it has no thread pools and
no cancellation: spread decodes over workers instead.

```js
import init, { Codestream, Decoder } from "pnj2k";

await init();
const codestream = new Codestream();
const decoder = new Decoder();
for await (const chunk of response.body) {
  // append() returns true once the main header is whole; each decode
  // after that is sharper than the one before.
  if (codestream.append(chunk)) {
    const image = decoder.decode(codestream, { reduce: 1, format: "rgba8" });
    context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
  }
}
```

A page that only decodes can import `pnj2k/decode` instead: the decoder
alone, at about three fifths of the size.
[crates/pnj2k-wasm/README.md](crates/pnj2k-wasm/README.md) covers
building and loading the package, decoding, streaming, encoding,
transcoding and errors.

## JPEG 2000 in five minutes

New to JPEG 2000? These are the terms the rest of the documentation uses.

- **Codestream or file.** A *codestream* (`.j2c`, `.j2k`) is the
  compressed image alone. A *JP2 file* (`.jp2`) wraps a codestream in
  boxes that add a colour space, a palette, a resolution and other
  metadata. pnj2k reads and writes both.
- **Lossless or lossy.** A *reversible* encode (the 5/3 wavelet) gives
  back exactly the pixels you put in. An *irreversible* encode (the 9/7
  wavelet) discards detail you are unlikely to see, which makes files
  much smaller.
- **Resolution levels.** The wavelet stores an image as a small version
  of itself plus the detail needed to double its size, several times
  over. Each time you discard a level (`reduce`), the width and height
  halve, and the decode skips that level's work. That is why thumbnails
  and mipmaps decode quickly.
- **Quality layers.** An encoder can order the bytes so that the start
  of a file holds a coarse image and each later *layer* refines it. A
  viewer can fetch the first 600 bytes, show something at once, and
  sharpen the image as more bytes arrive. pnj2k decodes such *prefixes*
  directly, and reports which layers are complete at each resolution.
- **Tiles.** A large image can be cut into tiles that are coded
  independently, so a decoder can decode one region without the rest.
- **HTJ2K.** Part 15 of the standard (High-Throughput JPEG 2000) swaps in
  a much faster block coder at a slightly larger size. Its files are
  `.jph`, and its codestreams are often named `.jhc`. pnj2k decodes and
  encodes HTJ2K, and *transcodes* ordinary JPEG 2000 into it without
  decoding to pixels.
- **Lenient or strict.** Real-world files often bend the standard.
  Lenient mode works around what it safely can and reports a warning.
  Strict mode refuses anything that is not to the letter. See
  [docs/behaviour.md](docs/behaviour.md).

## What it supports

### Decoding

- JPEG 2000 Part 1 (ISO/IEC 15444-1, [ITU-T T.800]), within the
  [known limits](#known-limits): every progression order, progression
  changes, tiles, precincts, packed packet headers, SOP and EPH markers,
  every code-block style, maxshift regions of interest, both wavelets and
  both colour transforms. Components may be signed or unsigned,
  subsampled or full size, with 1 to 38 bits per sample. JP2 decoding
  applies palettes and channel definitions.
- HTJ2K (ISO/IEC 15444-15, [ITU-T T.814]): codestreams of HT
  code-blocks, alone or mixed with Part 1 code-blocks in one
  tile-component, and JPH files.
- Truncated files, once the main header is complete. Each result reports
  which quality layers were complete at each resolution. A parsed
  codestream can take a longer prefix and carry on reading packets from
  where it stopped.
- Lenient and strict modes, as described above.

### Encoding

- Part 1 images of 1 to 38 bits per sample, with subsampling and image
  offsets. Options include tiles, tile-parts, decomposition levels,
  code-block sizes and styles, precincts, progression changes,
  per-component quantisation, optional markers, Profiles 0 and 1, ROI
  and JP2 output.
- Quality layers that target a size in bytes, a slope or a PSNR, or that
  include every pass. Byte targets count codestream headers and packet
  data. Required overhead, or earlier layers, can exceed a target. JP2
  boxes are on top.
- HTJ2K code-blocks (the `ht` code-block style). On one thread they
  encode two to three times as fast as Part 1 code-blocks at an eighth of
  the raw image's size. Lossless, they encode five to six times as fast
  and take 8% more bytes
  ([measurements](docs/performance.md#ht-code-blocks)).
- A preset for streamed textures (colour, data and normal maps), lossy
  or lossless. It uses one tile, five decomposition levels, and
  cumulative layer targets of 600 and 2000 bytes, then four times larger
  up to an eighth of the raw image.

### Transcoding to HTJ2K

- `transcode` turns a Part 1 codestream into an HTJ2K codestream, and a
  JP2 file into a JPH file with the same header. Each code-block's
  passes are decoded to their quantised values and coded again with the
  HT block coder, so the output decodes to the input's samples. This is
  several times as fast as a decode and an encode.
- It writes one quality layer, or keeps the input's layers and packets
  as T.814 8.8 transcodes do, or keeps every layer exact in more HT sets.
  It can hold the output to a decoder's magnitude bound, as T.803's HTJ2K
  codestreams were made. A prefix gives the layers it holds whole.

### Platforms

- SSE2 to AVX-512 on x86-64, NEON on AArch64 and simd128 on WebAssembly,
  chosen at run time through [`fearless_simd`], with a scalar fallback
  elsewhere. Every path gives the same results, bit for bit.
- CI tests Windows, Linux on x86-64 and AArch64, and macOS.

## Performance

[docs/performance.md](docs/performance.md) gives every measurement with
its machine, commit and method. The measurements use streamed textures
from one viewer's cache:

- **Decoding.** Timed on one core of an AMD Zen 5 CPU at commit 26743ae,
  over 508 textures, pnj2k decoded 2.21 to 2.59 times as many megapixels
  per second as OpenJPEG 2.5.4 at full resolution: 2.24 to 2.59 times on
  irreversible textures, and 1.90 to 2.19 times on lossless ones. Over
  16 threads at commit 79af434, on photographs of 9.2 and 25.6
  megapixels, it decoded 7.3 to 11.1 times as many.
- **Encoding.** At the same commit, over every fifth of those textures,
  pnj2k encoded 1.8 to 1.9 times as many megapixels per second with its
  streaming preset as OpenJPEG 2.5.4 does with the settings an
  OpenJPEG-based viewer uses.
- **Quality.** Over every fifth texture of an earlier sample of 526
  (106), at commit f809ad8, both encodes were cut at the 600 and
  2000-byte layers a streaming client fetches first and decoded at full
  size. pnj2k's scored 0.8 dB higher in PSNR on average than OpenJPEG
  2.5.4's. At larger layers pnj2k's encodes came out 3 to 5% smaller
  under the quality cap the preset then had. They scored 0.2 to 1.6 dB
  lower in PSNR at full size, and 0.03 to 0.9 dB higher with two levels
  discarded.

## Compliance

[docs/compliance.md](docs/compliance.md) records the supported compliance
points and their tests, in ITU-T T.803's implementation statement format.
It covers Profile-0 and Profile-1 codestreams at Cclass 0 and Cclass 1,
the 2024 edition's HiFi classes 1HF and 1HFh, JP2 conversion to sRGB
under Annex G, and HTJ2K's test codestreams and JPH reader test. The
tests run in lenient and strict mode against the ISO/IEC 15444-4
conformance files.

## Known limits

- Part 2 capabilities, and file types without JP2 or JPH compatibility,
  are unsupported. Errors name the unsupported feature. This includes
  Motion JPEG 2000 and incompatible JPX files. A Part 2 marker segment in
  a codestream that flags no Part 2 capability is skipped by its length,
  with a warning, as T.800 A.1 asks, and strict mode refuses it. JPIP is
  outside the project's scope.
- Blocks deeper than 62 bit-planes decode their 62 most significant
  planes and discard lower passes. Such depths require a large ROI shift.
  T.803 A.1.6 permits partial decoding beyond the compliance class's
  guarantee, which is 30 planes in the highest class.
- JP2 output contains header boxes and the codestream, without XML, UUID
  or intellectual property boxes.
- Encoding fails if lossless coefficients require more than Part 1's 37
  magnitude bit-planes, if an ROI shift pushes a block beyond 62 planes,
  or if an all-pass layer cannot include every pass. A packet can add at
  most 164 passes per block, as T.800 Table B.4 specifies.
- Coding parameters are chosen per image and component, and written in
  the main header for all tiles. Tile-part headers have no separate COD,
  COC, QCD, QCC, RGN or POC. The encoder declares at most Profile 0 or
  Profile 1. Cinema, broadcast and IMF profiles describe frame sequences
  whose limits cannot be established from one image.
- The C API uses 64-bit struct layouts and builds only for 64-bit
  targets.
- The JavaScript bindings decode and encode on one thread: a page spreads
  its decodes over workers, one decoder in each.
- The codec, the C API and the tool build only for little-endian
  targets. The vector kernels read memory in a little-endian target's
  byte order, so a big-endian build is refused at compile time, rather
  than left to give other bytes and samples.

## Safety and security

The codec crate and the command-line tool forbid `unsafe` code. The C API
is the only shipped crate that uses it, with a safety comment for each
block. The JavaScript bindings write none of their own; the glue that
wasm-bindgen generates for them has its own. No input should cause a
panic or an out-of-bounds access. Fuzz targets check parsing, decoding,
extension, colour conversion, encoding and transcoding against that
requirement.

`Limits` bounds the allocations that headers drive, and the number of
progression volumes read per tile. [SECURITY.md](SECURITY.md) says what
counts as a security bug, and how to report one privately.

## What's in the repository

| Crate | What it is |
|---|---|
| [`pnj2k`](crates/pnj2k) | The codec. |
| [`pnj2k-capi`](crates/pnj2k-capi) | The C API: static and shared libraries, and `pnj2k.h`. |
| [`pnj2k-cli`](crates/pnj2k-cli) | The `pnj2k` command-line tool. |
| [`pnj2k-wasm`](crates/pnj2k-wasm) | JavaScript bindings for WebAssembly, built into an npm package by `cargo xtask wasm`. |
| [`pnj2k-oracle`](crates/pnj2k-oracle) | Development only: reference decoders and encoders for differential tests and measurements. |
| [`xtask`](xtask) | Development tasks: `cargo xtask help`. |

| Document | What it covers |
|---|---|
| [docs/architecture.md](docs/architecture.md) | How a decode, an encode and a transcode work, stage by stage, and where each stage lives in the source. |
| [docs/behaviour.md](docs/behaviour.md) | What happens with truncated, damaged and hostile input, and with requests past the caller's limits. |
| [docs/c-api.md](docs/c-api.md) | The C API in full. |
| [docs/compliance.md](docs/compliance.md) | The compliance statement and the tests behind each claim. |
| [docs/performance.md](docs/performance.md) | Speed and quality measurements, each with its method. |
| [CHANGELOG.md](CHANGELOG.md) | What changed in each release. |

## Getting help and contributing

- **Questions, bugs and ideas:** open an
  [issue](https://github.com/AlchemyViewer/pnj2k/issues/new/choose). For
  a file that fails to decode, attach the file if you can, or the output
  of `pnj2k info --json` for it.
- **Security bugs:** please do not open a public issue. Follow
  [SECURITY.md](SECURITY.md) instead.
- **Contributing:** pull requests are welcome.
  [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and fuzz,
  and what a change needs before you send it. In short, from a checkout:

  ```sh
  cargo test --workspace     # build and run the tests
  cargo xtask help           # list the development tasks
  ```

  Every commit needs a `Signed-off-by:` line under the
  [Developer Certificate of Origin](https://developercertificate.org/).
  `git commit -s` adds it.

## Minimum supported Rust version

Rust 1.89, the `rust-version` in `Cargo.toml`. It is raised only for a
feature the code needs, and only in a minor release.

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
[ITU-T T.814]: https://www.itu.int/rec/T-REC-T.814
[cargo-c]: https://github.com/lu-zero/cargo-c
[`fearless_simd`]: https://crates.io/crates/fearless_simd
