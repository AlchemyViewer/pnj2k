# pnj2k

pnj2k is a JPEG 2000 codec written in Rust, with a C API and a command-line
tool. It decodes and encodes JPEG 2000 Part 1 (ISO/IEC 15444-1,
[ITU-T T.800]) codestreams and JP2 files. The profile Second Life viewers
upload textures in is a preset of the encoder.

It is built for images like Second Life's textures: one tile, 8 bits per
sample, a few components, often decoded at reduced resolution from a
prefix of the file. Those take code paths written for them. Every other
Part 1 image decodes through the general paths.

**Status:** 0.1.0 is a beta. The Rust API may still change in 0.2; the C
API is versioned by its ABI number (now 3). pnj2k is not published on
crates.io yet, and the project has no public repository URL yet.

## Quick start

### Rust

Depend on the `pnj2k` crate from a checkout of this repository (Rust 1.89
or later):

```toml
[dependencies]
pnj2k = { path = "path/to/pnj2k/crates/pnj2k" }
```

Decode a texture at half size, and encode RGBA pixels, losslessly in two
quality layers and in Second Life's upload profile:

```rust
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Layer, Mode};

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
    let lossless = EncodeParams::new()
        .reversible(true)
        .layers(&[Layer::Bytes(4000), Layer::All]);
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

Then decode, here at half size into pixels the library allocates:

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
threads, allocators, warnings, cancellation and the encoder.

### Command line

    cargo install --path crates/pnj2k-cli

installs `pnj2k`, which describes JPEG 2000 files (`pnj2k info`), decodes
them to PNG or Netpbm images (`pnj2k decode`), and encodes PNG, Netpbm or
PGX images as codestreams or JP2 files (`pnj2k encode`, with
`--second-life` for the upload profile).
[crates/pnj2k-cli/README.md](crates/pnj2k-cli/README.md) documents each
command, its options, exit codes and JSON output.

## What it does

- **Decodes all of Part 1**, with the limits below: every progression
  order, progression order changes, tiles, precincts, packed packet
  headers, SOP and EPH markers, every code-block style, regions of
  interest, both wavelets and both colour transforms, at 1 to 38 bits per
  sample, signed or unsigned, subsampled or not. JP2 files decode with
  their palettes and channel definitions.
- **Decodes prefixes.** A file cut short decodes to the best image its
  whole packets give, and the result says how many quality layers the data
  held at each resolution. A parsed codestream can take a longer prefix of
  the same data, reading only the new packets.
- **Two modes.** The default, lenient mode decodes every conforming
  codestream and works around truncation and damage where it can, listing
  each workaround as a warning. Strict mode fails at the first departure
  from the standard instead. [docs/behaviour.md](docs/behaviour.md) is the
  contract.
- **Encodes all of Part 1's parameters**: images of 1 to 38 bits per
  sample, subsampled and anywhere on the reference grid; tiles and
  tile-parts, any decomposition levels, code-block sizes and styles,
  precincts, every progression and progression changes, expounded or
  derived quantisation, per component; quality layers by bytes, slope,
  PSNR or every pass, byte targets counting codestream headers and packet
  data. Required headers, empty packets or earlier layers can exceed a
  target; JP2 boxes are additional. It writes every
  optional marker segment, Profiles 0 and 1, regions of interest, and JP2
  files.
- **Encodes Second Life textures** through a preset: one tile, five
  decomposition levels, quality layers whose sizes are 600 and 2000 bytes,
  then four times larger up to an eighth of the raw image; lossy or
  lossless, for colour, data or normal maps.
- **Uses the CPU's vector instructions**, chosen at run time through
  [`fearless_simd`]: SSE2 to AVX-512 on x86-64, NEON on AArch64, simd128 on
  WebAssembly, with a scalar form elsewhere, every one giving the same
  result bit for bit.

## Compliance

[docs/compliance.md](docs/compliance.md) states which compliance points
of ITU-T T.803 (ISO/IEC 15444-4) pnj2k meets, in the shape of its
implementation compliance statement: Profile-0 and Profile-1 codestreams
at Cclass 0 and Cclass 1, tested against T.803's conformance codestreams,
and JP2 files read to sRGB, tested by its Annex G, in lenient and strict
mode, and the tests behind each entry.

## Performance

[docs/performance.md](docs/performance.md) gives the measurements, each
with its machine, commit and method. In short, on a sample of 526 Second
Life textures drawn from one viewer's cache:

- Timed on one core of an AMD Zen 5 CPU, pnj2k decoded 1.46 to 1.78 times
  as many megapixels per second as OpenJPEG 2.5.4 at full resolution,
  measured at commit 29ed3c5, before the 0.1.0 review fixes.
- Over every fifth texture of that sample (106), at commit f809ad8,
  pnj2k's encodes cut at the 600 and 2000-byte layers a viewer fetches
  first, decoded at full size, scored 0.8 dB higher in PSNR on average
  than OpenJPEG 2.5.4's as an OpenJPEG-based viewer uploads them. At
  larger layers pnj2k's encodes came out 3 to 5% smaller under its
  quality cap, and scored 0.2 to 1.6 dB lower in PSNR at full size and
  0.03 to 0.9 dB higher with two levels discarded.

## Known limits

- Part 2 marker segments and capabilities, HTJ2K (Part 15) code-blocks,
  and JPEG 2000 files whose file type box does not list JP2 (Motion JPEG
  2000, JPX files that are not JP2 compatible) are refused with an error
  that names what the data needs. JPIP is out of scope.
- A code-block of more than 62 bit-planes, which only a large
  region-of-interest shift can give, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows: its
  highest compliance class asks a decoder for 30.
- The encoder's JP2 files hold the header boxes and the codestream, and
  no XML, UUID or intellectual property box. A lossless encode
  needing more than Part 1's 37 magnitude bit-planes, a region of interest
  shifting a code-block past the 62 bit-planes pnj2k decodes, and a layer
  of every pass that would leave a code-block passes short, a packet
  adding at most 164 (T.800 Table B.4), are refused with an error. The encoder
  chooses its parameters per image and per component, which the main
  header carries for every tile, so its tile-part headers hold no COD,
  COC, QCD, QCC, RGN or POC of their own; and it declares Profile 0 or
  Profile 1 at most, the profiles past them (Rsiz's cinema, broadcast and
  IMF values) being for sequences of frames, whose limits one image does
  not carry.
- The C API's structs have 64-bit layouts, and the C library builds only
  for 64-bit targets.

## Safety

The codec crate forbids `unsafe` code. Among the crates that ship, only
the C API has any, each block with the reason it holds. No input should
make any of them panic or read outside a buffer; fuzzing of parsing,
decoding, extending, converting colour and encoding holds the codec to
that. `Limits` bound what hostile headers can make a parse or decode
allocate, and how many progression volumes a tile's walk takes.
[SECURITY.md](SECURITY.md) says what counts as a security bug and how to
report one.

## Crates

| Crate | |
|---|---|
| [`pnj2k`](crates/pnj2k) | The codec. |
| [`pnj2k-capi`](crates/pnj2k-capi) | The C API: static and shared libraries, and `pnj2k.h`. |
| [`pnj2k-cli`](crates/pnj2k-cli) | The `pnj2k` command-line tool. |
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
[cargo-c]: https://github.com/lu-zero/cargo-c
[`fearless_simd`]: https://crates.io/crates/fearless_simd
