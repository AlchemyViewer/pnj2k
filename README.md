# pnj2k

pnj2k is a JPEG 2000 codec written in Rust, with a C API, JavaScript
bindings for WebAssembly and a command-line tool. It decodes and encodes Part 1 codestreams and JP2 files, as defined
by ISO/IEC 15444-1 and [ITU-T T.800], and HTJ2K codestreams and JPH files,
as defined by ISO/IEC 15444-15 and [ITU-T T.814]. The encoder includes a
preset for Second Life's texture upload profile.

The decoder includes specialised paths for common Second Life texture
layouts: one tile, 8-bit samples and a few components. These textures are
often decoded at reduced resolution from a file prefix. General decoder
paths support other Part 1 image layouts.

Version 0.3.0 is a beta. The Rust API may change in 0.4. The C API has a
separate ABI version, currently 6. pnj2k is published on crates.io as the
`pnj2k`, `pnj2k-capi` and `pnj2k-cli` crates; its repository is
<https://github.com/AlchemyViewer/pnj2k>.

## Quick start

### Rust

Depend on the `pnj2k` crate (Rust 1.89 or later):

```toml
[dependencies]
pnj2k = "0.3"
```

This example decodes a texture at half size, then encodes RGBA pixels twice:
a lossless codestream with two quality layers, and a codestream using
Second Life's upload profile.

```rust
use pnj2k::encode::Layer;
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("texture.j2c")?;
    let cs = Codestream::parse(&data, Mode::Lenient)?;
    let image = Decoder::new().decode(&cs, &data, &DecodeRequest::new().reduce(1))?;
    println!("{}x{}, {:?}", image.width(), image.height(), image.format());
    for warning in image.warnings() {
        eprintln!("worked around: {warning}");
    }

    let (width, height) = (64, 64);
    let rgba = vec![200u8; width * height * 4];
    let source = ImageRef::new(&rgba, width as u32, height as u32, width * 4, 4);
    let lossless = EncodeParams::builder()
        .reversible(true)
        .layers(&[Layer::Bytes(4000), Layer::All])
        .build()?;
    std::fs::write("lossless.j2c", Encoder::new(lossless).encode(&source)?)?;
    let bytes = Encoder::new(EncodeParams::second_life()).encode(&source)?;
    std::fs::write("upload.j2c", bytes)?;
    Ok(())
}
```

[crates/pnj2k/README.md](crates/pnj2k/README.md) covers decoding into a
caller's buffer, planes, prefixes, limits, the encoder's options and
threads.

### C

Build the static and shared libraries with
`cargo build --package pnj2k-capi --release`, or install the library as
`pnj2k`, with its header and a pkg-config file, through [cargo-c]:

    cargo cinstall --package pnj2k-capi --release --prefix /usr/local

Decode at half size into pixels allocated by the library:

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

[docs/c-api.md](docs/c-api.md) describes the C API: the ABI, ownership,
threads, allocators, warnings, cancellation, the encoder and the
transcoder.

### JavaScript

`cargo xtask wasm` builds an npm package of the codec compiled to
WebAssembly, with SIMD, into `target/wasm/pkg`. It runs in browsers,
workers, bundlers, Deno and Node, does what the C API does, transcoding
included, and decodes a stream as it arrives:

```js
import init, { Codestream, Decoder } from "pnj2k";

await init();
const codestream = new Codestream();
const decoder = new Decoder();
for await (const chunk of response.body) {
  if (codestream.append(chunk)) {
    const image = decoder.decode(codestream, { reduce: 1, format: "rgba8" });
    context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
  }
}
```

A page that only decodes imports `pnj2k/decode`, a module of the decoder
alone, about three fifths the size.
[crates/pnj2k-wasm/README.md](crates/pnj2k-wasm/README.md) covers building
and loading the package, decoding, streaming, encoding, transcoding and
errors.

### Command line

    cargo install pnj2k-cli

installs `pnj2k`, which describes JPEG 2000 files (`pnj2k info`), decodes
them to PNG or Netpbm images (`pnj2k decode`), encodes PNG, Netpbm or
PGX images as codestreams or JP2 files (`pnj2k encode`, with
`--second-life` for the upload profile), and transcodes Part 1
codestreams to HTJ2K and JP2 files to JPH files (`pnj2k transcode`).
[crates/pnj2k-cli/README.md](crates/pnj2k-cli/README.md) documents each
command, its options, exit codes and JSON output.

## What it does

- Decodes Part 1 within the limits below. Supports every progression order,
  progression changes, tiles, precincts, packed packet headers, SOP and EPH,
  every code-block style, maxshift regions of interest, both wavelets and
  both colour transforms. Components may be signed or unsigned, subsampled
  or full size, with 1 to 38 bits per sample. JP2 decoding applies palettes
  and channel definitions.
- Decodes HTJ2K: codestreams of HT code-blocks, alone or beside Part 1's
  in a tile-component, and JPH files. Encodes them with the `ht`
  code-block style: on one thread, two to three times as fast as Part 1's
  code-blocks at an eighth of the raw image and five to six times
  lossless, where it takes 8% more bytes
  ([docs/performance.md](docs/performance.md#ht-code-blocks)).
- Transcodes Part 1 codestreams to HTJ2K without decoding to pixels
  (`transcode`): each code-block's passes are decoded to their quantised
  values and coded again with the HT block coder, so the output decodes to
  the input's samples, several times as fast. It writes one quality layer,
  or keeps the input's layers and packets as T.814 8.8 transcodes, or
  keeps every layer exact in more HT sets; it holds the output to a
  decoder's magnitude bound where asked, as T.803's HTJ2K codestreams
  were made; a prefix gives the layers it holds whole; and a JP2 file
  gives a JPH file of the same header.
- Decodes truncated files once the main header is complete. Results report
  the complete quality layers at each resolution. A parsed codestream can
  accept a longer prefix and resume packet reading.
- Offers lenient and strict modes. Lenient mode works around supported
  truncation and damage and records warnings. Strict mode fails where
  lenient mode would warn. See [docs/behaviour.md](docs/behaviour.md).
- Encodes Part 1 images with 1 to 38 bits per sample, subsampling and image
  offsets. Options include tiles, tile-parts, decomposition levels,
  code-block sizes and styles, precincts, progression changes, per-component
  quantisation, optional markers, Profiles 0 and 1, ROI and JP2 output.
  Layers can target bytes, slope or PSNR, or include every pass. Byte targets
  count codestream headers and packet data. Required overhead or earlier
  layers can exceed a target. JP2 boxes are additional.
- Includes Second Life's upload preset for colour, data and normal maps.
  It uses one tile, five decomposition levels, and cumulative layer targets
  of 600 and 2000 bytes, then four times larger up to an eighth of the raw
  image. Lossy and lossless encoding are supported.
- Selects CPU vector instructions at run time through [`fearless_simd`].
  Uses SSE2 to AVX-512 on x86-64, NEON on AArch64 and simd128 on WebAssembly,
  with a scalar fallback elsewhere. Results match bit for bit.

## Compliance

[docs/compliance.md](docs/compliance.md) records the supported compliance
points and their tests using ITU-T T.803's implementation statement format.
It covers Profile-0 and Profile-1 codestreams at Cclass 0 and Cclass 1,
the 2024 edition's HiFi classes 1HF and 1HFh, JP2 conversion to sRGB
under Annex G, and HTJ2K's test codestreams and JPH reader test. Tests
run in lenient and strict mode against the ISO/IEC 15444-4 conformance
files.

## Performance

[docs/performance.md](docs/performance.md) gives the measurements, each
with its machine, commit and method. The measurements use Second Life
textures from one viewer's cache:

- Timed on one core of an AMD Zen 5 CPU at commit 26743ae, over 508
  textures, pnj2k decoded 2.21 to 2.59 times as many megapixels per
  second as OpenJPEG 2.5.4 at full resolution: 2.24 to 2.59 times on
  irreversible textures and 1.90 to 2.19 times on lossless ones. Over 16
  threads at commit 79af434, on photographs of 9.2 and 25.6 megapixels,
  it decoded 7.3 to 11.1 times as many.
- At the same commit, over every fifth of those textures, pnj2k encoded
  1.8 to 1.9 times as many megapixels per second in Second Life's upload
  profile as OpenJPEG 2.5.4 does as an OpenJPEG-based viewer uploads.
- Over every fifth texture of an earlier sample of 526 (106), at commit
  f809ad8, pnj2k's encodes cut at the 600 and 2000-byte layers a viewer
  fetches first, decoded at full size, scored 0.8 dB higher in PSNR on
  average than OpenJPEG 2.5.4's as an OpenJPEG-based viewer uploads
  them. At larger layers pnj2k's encodes came out 3 to 5% smaller under
  the quality cap the preset then had, and scored 0.2 to 1.6 dB lower in
  PSNR at full size
  and 0.03 to 0.9 dB higher with two levels discarded.

## Known limits

- Part 2 capabilities, and file types without JP2 or JPH compatibility
  are unsupported. Errors identify the unsupported feature. This includes
  Motion JPEG 2000 and incompatible JPX files. A Part 2 marker segment in
  a codestream that flags no Part 2 capability is skipped by its length,
  with a warning, as T.800 A.1 asks, and strict mode refuses it. JPIP is
  outside the project's scope.
- Blocks deeper than 62 bit-planes decode their 62 most significant planes
  and discard lower passes. Such depths require a large ROI shift. T.803
  A.1.6 permits partial decoding beyond the compliance class's guarantee,
  which is 30 planes in the highest class.
- JP2 output contains header boxes and the codestream, without XML, UUID or
  intellectual property boxes.
- Encoding fails if lossless coefficients require more than Part 1's 37
  magnitude bit-planes, an ROI shift pushes a block beyond 62 planes, or an
  all-pass layer cannot include every pass. A packet can add at most 164
  passes per block, as T.800 Table B.4 specifies.
- Coding parameters are chosen per image and component and written in the
  main header for all tiles. Tile-part headers have no separate COD, COC,
  QCD, QCC, RGN or POC. The encoder declares at most Profile 0 or Profile 1.
  Cinema, broadcast and IMF profiles describe frame sequences whose limits
  cannot be established from one image.
- The C API uses 64-bit struct layouts and builds only for 64-bit targets.
- The JavaScript bindings decode and encode on one thread: a page spreads
  its decodes over workers, a decoder to each.
- The codec, the C API and the tool build only for little-endian targets:
  the vector kernels read memory in a little-endian target's byte order,
  and a big-endian build is refused at compile time rather than left to
  give other bytes and samples.

## Safety

The codec crate and the command-line tool forbid `unsafe` code. The C API
is the only shipped crate that uses it, with a safety comment for each
block. The JavaScript bindings write none of their own; the glue
wasm-bindgen generates for them has its own. No input should cause a panic or out-of-bounds access. Fuzz targets
check parsing, decoding, extension, colour conversion, encoding and
transcoding against that requirement.

`Limits` bound allocations driven by headers and the number of progression
volumes read per tile. [SECURITY.md](SECURITY.md) defines security bugs and
explains how to report them.

## Crates

| Crate | |
|---|---|
| [`pnj2k`](crates/pnj2k) | The codec. |
| [`pnj2k-capi`](crates/pnj2k-capi) | The C API: static and shared libraries, and `pnj2k.h`. |
| [`pnj2k-cli`](crates/pnj2k-cli) | The `pnj2k` command-line tool. |
| [`pnj2k-wasm`](crates/pnj2k-wasm) | JavaScript bindings for WebAssembly, built into an npm package by `cargo xtask wasm`. |
| [`pnj2k-oracle`](crates/pnj2k-oracle) | Development only: reference decoders and encoders for differential tests and measurements. |
| [`xtask`](xtask) | Development tasks: `cargo xtask help`. |

## Minimum supported Rust version

Rust 1.89, the `rust-version` in `Cargo.toml`. It is raised only for a
feature the code needs, and only in a minor release.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and fuzz, and
what a change needs before it is sent. [CHANGELOG.md](CHANGELOG.md) lists
the changes in each release.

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
