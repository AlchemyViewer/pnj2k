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
reduced size, often before they have finished downloading. It handles
JPEG 2000 images in general too.

- **Fast.** On one core it decodes more than twice as fast as OpenJPEG
  2.5.4, and encodes 1.8 to 1.9 times as fast
  ([measurements](#performance)).
- **Progressive.** Show an image from its first few hundred bytes, then
  sharpen it as more arrive. Decode at any resolution, from a thumbnail
  to full size.
- **Safe on untrusted files.** The codec contains no `unsafe` code, is
  fuzzed throughout, and lets you cap the memory a file can ask for.
- **Thorough.** It reads and writes JPEG 2000 Part 1 and HTJ2K, and is
  tested against the official conformance suite.

> [!NOTE]
> Version 0.3 is a beta: the Rust API may change in 0.4. The C API has a
> separate ABI version, currently 6.

## Where to start

| I want to... | Go to |
|---|---|
| Convert or inspect a file | [Try it in a minute](#try-it-in-a-minute) |
| Use pnj2k from Rust | [Use it from Rust](#use-it-from-rust), then the [Rust guide](crates/pnj2k/README.md) |
| Use pnj2k from C or C++ | [Use it from C or C++](#use-it-from-c-or-c), then the [C guide](docs/c-api.md) |
| Use pnj2k from JavaScript | [Use it from JavaScript](#use-it-from-javascript), then the [JavaScript guide](crates/pnj2k-wasm/README.md) |
| Learn what JPEG 2000 is | [JPEG 2000 in five minutes](#jpeg-2000-in-five-minutes) |
| Check that my files are supported | [What pnj2k supports](docs/support.md) |
| Report a problem, or help out | [Getting help and contributing](#getting-help-and-contributing) |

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

Run `pnj2k help`, or `pnj2k help <command>`, for every option. The
[tool's guide](crates/pnj2k-cli/README.md) has more recipes.

## Use it from Rust

Add the crate to `Cargo.toml` (Rust 1.89 or later):

```toml
[dependencies]
pnj2k = "0.3"
```

Decoding takes two steps. You *parse* the file, which reads its headers,
then you *decode* it, as many times and at as many sizes as you like:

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

- The [Rust guide](crates/pnj2k/README.md) has a recipe for each common
  task: thumbnails, streaming, your own buffers, untrusted files,
  lossless and lossy encoding, and threads.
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

The [C guide](docs/c-api.md) builds on this example. The
[C reference](docs/c-api-reference.md) describes every struct, flag and
status.

## Use it from JavaScript

`cargo xtask wasm` builds an npm package into `target/wasm/pkg`. It runs
in browsers, web workers, bundlers, Deno and Node. This decodes an image
while it downloads, sharper with each chunk:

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

The [JavaScript guide](crates/pnj2k-wasm/README.md) covers building and
loading the package, a smaller decode-only module, encoding, transcoding
and errors.

## JPEG 2000 in five minutes

New to JPEG 2000? These are the ideas the rest of the documentation
builds on. The [glossary](docs/glossary.md) has every other term.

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

- **Decoding** JPEG 2000 Part 1 and HTJ2K, as codestreams or JP2 and JPH
  files. Samples may have 1 to 38 bits, and files may be incomplete.
- **Encoding** the same formats, lossless or lossy, with full control of
  quality layers, tiles and the other coding parameters. There is a
  preset for streamed textures.
- **Transcoding** Part 1 to HTJ2K without decoding to pixels, several
  times as fast as a decode and an encode.
- **Platforms:** Windows, Linux and macOS, on x86-64 (SSE2 to AVX-512)
  and AArch64 (NEON), and WebAssembly. The output is the same on all of
  them, bit for bit.

JPEG 2000 Part 2, Motion JPEG 2000 and JPIP are not supported.
[What pnj2k supports](docs/support.md) has the details and the limits.

## Performance

These figures compare pnj2k with OpenJPEG 2.5.4 on textures from a
streaming viewer's cache, on an AMD Zen 5 CPU:

| | pnj2k against OpenJPEG 2.5.4 |
|---|---|
| Decoding lossy textures, one core | 2.24 to 2.59 times as fast |
| Decoding lossless textures, one core | 1.90 to 2.19 times as fast |
| Decoding large photographs, 16 threads | 7.3 to 11.1 times as fast |
| Encoding with the streaming preset, one core | 1.8 to 1.9 times as fast |
| Quality of the first 600 and 2000 bytes | 0.8 dB higher PSNR on average |

Quality depends on the size. In the larger layers of the same test, pnj2k's
encodes were 3 to 5% smaller, because the preset then had a quality cap. They
scored 0.2 to 1.6 dB lower than OpenJPEG's at full size, and 0.03 to 0.9 dB
higher at a quarter of the width and height.

HTJ2K is faster again. On one thread, HT code-blocks encode two to three
times as fast as Part 1's at an eighth of the raw image's size. Lossless,
they encode five to six times as fast and take 8% more bytes.

[docs/performance.md](docs/performance.md) has every measurement, with
its method and the version measured.

## Compliance

pnj2k is tested against the conformance files of ISO/IEC 15444-4, in both
lenient and strict mode. [docs/compliance.md](docs/compliance.md) is the
formal compliance statement, in ITU-T T.803's format.

## Safety and security

No input should cause a crash, a panic or an out-of-bounds access. The
codec and the command-line tool forbid `unsafe` code, and fuzz targets
check that promise for parsing, decoding, encoding, transcoding and the
C API.

If you decode files from people you do not trust, set
[`Limits`](https://docs.rs/pnj2k/latest/pnj2k/struct.Limits.html) to cap
the memory a file can ask for. The Rust guide shows
[how](crates/pnj2k/README.md#decode-files-you-do-not-trust).

[SECURITY.md](SECURITY.md) says what counts as a security bug, and how to
report one privately.

## What's in the repository

| Crate | What it is |
|---|---|
| [`pnj2k`](crates/pnj2k) | The codec. |
| [`pnj2k-capi`](crates/pnj2k-capi) | The C API: static and shared libraries, and `pnj2k.h`. |
| [`pnj2k-cli`](crates/pnj2k-cli) | The `pnj2k` command-line tool. |
| [`pnj2k-wasm`](crates/pnj2k-wasm) | JavaScript bindings for WebAssembly, built into an npm package by `cargo xtask wasm`. |
| [`pnj2k-oracle`](crates/pnj2k-oracle) | Development only: reference decoders and encoders for differential tests and measurements. |
| [`xtask`](xtask) | Development tasks: `cargo xtask help`. |

Documents for people using pnj2k:

| Document | What it covers |
|---|---|
| [Rust guide](crates/pnj2k/README.md) | Recipes for common tasks in Rust |
| [C guide](docs/c-api.md) and [C reference](docs/c-api-reference.md) | The C API, by task and in full |
| [JavaScript guide](crates/pnj2k-wasm/README.md) | The npm package |
| [Command-line guide](crates/pnj2k-cli/README.md) | The `pnj2k` tool |
| [docs/support.md](docs/support.md) | What pnj2k reads and writes, and its limits |
| [docs/behaviour.md](docs/behaviour.md) | What happens with truncated, damaged and hostile files |
| [docs/glossary.md](docs/glossary.md) | The terms these documents use |
| [CHANGELOG.md](CHANGELOG.md) | What changed in each release |

Documents that go deeper:

| Document | What it covers |
|---|---|
| [docs/performance.md](docs/performance.md) | Speed and quality measurements, each with its method |
| [docs/compliance.md](docs/compliance.md) | The compliance statement, and the tests behind each claim |
| [docs/architecture.md](docs/architecture.md) | How the codec works inside, for contributors |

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
