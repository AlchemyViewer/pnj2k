# pnj2k

A JPEG 2000 codec in Rust: a decoder and an encoder for Part 1 (ISO/IEC
15444-1, [ITU-T T.800]) codestreams and JP2 files, with Second Life's
texture upload profile a preset of the encoder.

**Status:** 0.1.0 is a beta. The API may still change in 0.2. Known limits
are listed [below](#known-limits).

## Installing

pnj2k is not published on crates.io yet. Depend on it from a checkout of
its repository:

```toml
[dependencies]
pnj2k = { path = "path/to/pnj2k/crates/pnj2k" }
```

It needs Rust 1.89 or later. Its one cargo feature for ordinary use,
`parallel`, implements `Executor` for rayon's thread pools;
`unstable-measure` exposes the encoder's measurement hooks for the
repository's own tools, outside semantic versioning.

## Decoding

`probe` reads a codestream's size and structure from its main header
without allocating. `Codestream::parse` reads every header and records
where the packet data lies. A `Decoder` then decodes the parsed
codestream, as often as wanted, at any reduced resolution, whole or a
rectangle of it (`DecodeRequest::region`), into interleaved pixels or into
one plane per component:

```rust
fn main() -> Result<(), pnj2k::Error> {
    // An 8x8 mid-grey texture, encoded as Second Life uploads it, gives
    // the example a codestream to decode.
    let grey = vec![128u8; 8 * 8];
    let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
        .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

    let info = pnj2k::probe(&bytes)?;
    println!("{}x{}, {} components", info.width, info.height, info.components);

    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    let mut decoder = pnj2k::Decoder::new();
    let req = pnj2k::DecodeRequest::new()
        .reduce(1)
        .format(pnj2k::PixelFormat::Gray8);
    let image = decoder.decode(&cs, &bytes, &req)?;
    assert_eq!((image.width(), image.height()), (4, 4));
    assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
    Ok(())
}
```

`Decoder::decode_into` writes into the caller's buffer instead, with a
stride, and with its rows flipped where the request asks, as images stored
bottom-up want. `Codestream::decoded_shape` gives the buffer's format and
size from the headers. `Decoder::decode_planes` gives every requested
component exactly, each at its own size, precision and signedness, which
interleaved pixels cannot hold for subsampled, signed or deep components.

A decoder reuses working memory between decodes, releasing retained
buffers when keeping them would exceed a subsequent decode's limits.
Consecutive successful decodes using the same parsed `Codestream`, the
data it was parsed from and the same request reuse those buffers. Writing
those decodes into a caller's buffer allocates nothing where the lines go
straight into its pixels, no tile is decoded whole and nothing is warned
of.

## Prefixes and reach

A file cut short decodes, in lenient mode, to the best image its whole
packets give, once its main header is whole. The result's `Reach` says
how many quality layers the data held for each number of discarded
resolution levels, so that a caller fetching byte ranges knows what its
bytes decode to. `Codestream::extend` takes a longer prefix of the same
data and reads only the packets the new bytes hold, and
`Codestream::reach` says what a prefix holds without decoding it:

```rust
fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 8 * 8];
    let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
        .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

    let short = &bytes[..bytes.len() - 6];
    let mut cs = pnj2k::Codestream::parse(short, pnj2k::Mode::Lenient)?;
    let image = pnj2k::Decoder::new().decode(&cs, short, &pnj2k::DecodeRequest::new())?;
    assert!(image.warnings().contains(&pnj2k::Warning::Truncated));
    assert!(!image.reach().is_complete());

    cs.extend(&bytes)?;
    assert!(cs.reach(&bytes)?.is_complete());
    Ok(())
}
```

## Modes, warnings and limits

In the default mode, `Mode::Lenient`, a parse or decode works around
truncation and damage where it can and reports each workaround as a
`Warning`, at most 256 distinct ones per parse or decode. `Mode::Strict`
fails with `Error::Strict` at the first instead, truncation included.
[docs/behaviour.md](../../docs/behaviour.md) gives the whole contract.

`Limits` bound what hostile headers can make a parse or decode allocate:
the image's width, height and area, its components and tiles, the
code-blocks and precincts per tile, the memory a tile's layout takes, and
the bytes of samples a decode holds. Each is checked before what it bounds
is allocated. `max_progression_volumes` bounds instead the progression
volumes a tile's walk takes from its POC segments, and past it a decode
warns rather than fails. `probe` checks an image against the default
limits, and `probe_with_limits` against those a parse is given. The defaults take any image up to 65,535 samples
per side, 256 MiB of layout and 1 GiB of samples; a caller that knows its
images are small sets smaller limits:

```rust
fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 8 * 8];
    let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
        .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

    let limits = pnj2k::Limits::default()
        .max_width(4096)
        .max_height(4096)
        .max_components(5);
    let cs = pnj2k::Codestream::parse_with_limits(&bytes, pnj2k::Mode::Lenient, limits)?;
    assert_eq!(cs.info().width, 8);
    Ok(())
}
```

Where the system refuses memory for a decode's samples or working planes,
the decode fails with `Error::OutOfMemory` rather than aborting.

A decode's time follows the coding passes its packet headers claim, which
T.800 requires decoded however few bytes lie behind them, so a small file
can take as long as a real image of its size. A caller that must bound it
lowers `max_area` or `max_decoded_bytes`, or raises the flag it gives
`DecodeRequest::cancel`.

## Encoding

An `Encoder` writes a codestream, or a JP2 file (`EncodeParams::jp2`), from
interleaved 8-bit pixels (`Encoder::encode`) or from planar components of
1 to 38 bits (`Encoder::encode_components`). `EncodeParams::new` starts
from Part 1's usual parameters: one tile, five decomposition levels of the
9/7 wavelet (the 5/3 where reversible), 64x64 code-blocks, the colour
transform where the first three components allow it, LRCP progression,
and one quality layer of every pass. Every parameter Part 1 lets an
encoder choose is set on top of it: tiles and tile-parts, levels,
code-blocks and their style, precincts, the progression and its changes,
quantisation, each per component (`ComponentParams`); quality layers by
bytes, slope, PSNR or every pass (`Layer`); the optional marker segments
(`Markers`); Profile 0 or 1 (`Profile`); a region of interest (`Roi`); and
the JP2 file's header (`Jp2`):

```rust
use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Jp2, Layer, Markers, Mode, Progression, Tiles};

fn main() -> Result<(), pnj2k::Error> {
    let rgb: Vec<u8> = (0..96 * 64)
        .flat_map(|i| [(i % 96) as u8, (i / 96) as u8, 40])
        .collect();
    let image = ImageRef::new(&rgb, 96, 64, 96 * 3, 3);
    let params = EncodeParams::new()
        .reversible(true)
        .tiles(Tiles::new(64, 64))
        .progression(Progression::Rpcl)
        .layers(&[Layer::Bytes(3000), Layer::All])
        .markers(Markers::SOP | Markers::EPH)
        .jp2(Jp2::new());
    let bytes = Encoder::new(params).encode(&image)?;

    let cs = Codestream::parse(&bytes, Mode::Strict)?;
    assert_eq!((cs.info().tiles, cs.info().layers), (2, 2));
    assert!(cs.jp2_header().is_some());
    Ok(())
}
```

Layer byte targets count codestream headers and packet data; JP2 boxes
are additional. A layer takes as many passes as fit its target. If
headers, empty packets and passes retained from earlier layers already
exceed the target, the layer adds no passes and its size exceeds the
target. Parameters outside Part 1's limits, or that break a declared
profile, are refused with `Error::InvalidParameter`, its message naming
the parameter and the limit.

### Second Life's upload profile

`EncodeParams::second_life` is a preset of the same parameters, the
profile every Second Life viewer decodes: one tile, LRCP progression,
64x64 code-blocks, five decomposition levels at every size, and quality
layers whose cumulative sizes are 600 and 2000 bytes, then four times
larger up to an eighth of the raw image:

```rust
fn main() -> Result<(), pnj2k::Error> {
    let rgba: Vec<u8> = (0..64 * 64)
        .flat_map(|i| [(i % 64 * 4) as u8, 90, 40, 255])
        .collect();
    let image = pnj2k::ImageRef::new(&rgba, 64, 64, 64 * 4, 4);
    let params = pnj2k::EncodeParams::second_life()
        .content(pnj2k::Content::Colour)
        .comment("uploaded");
    let bytes = pnj2k::Encoder::new(params).encode(&image)?;

    // An alpha of 255 everywhere is dropped, leaving three components.
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
    assert_eq!(cs.info().components, 3);
    Ok(())
}
```

- Layer sizes follow the byte-target rules above.
- Each pass is cut at the fewest bytes that decode it, and each layer takes
  the passes that remove the most weighted squared error for their bytes.
  For lossy colour, the preset's weighting (`Weighting::NEAR`) uses T.800's
  contrast sensitivity weights for texels seen close up.
- A quality cap stops adding passes once the error, estimated from each
  pass's rate-distortion slope, reaches a mean squared error of 0.5 per
  sample, so that smooth textures come out smaller than their last layer
  allows. Measured errors land within about a factor of two of the
  estimate. `EncodeParams::quality_cap` changes or removes the cap.
- `EncodeParams::reversible` codes losslessly, with an unbounded last
  layer; the quality cap does not apply.
- `Content` says what a texture holds: colour goes through the colour
  transform, data maps are coded without it, and a lossless normal map is
  coded with the reversible colour transform or without it, whichever an
  estimate of their bits says is smaller (both, keeping the smaller, where
  the estimates are close; without it, where it would leave coefficients
  past the bit-planes a codestream describes).
- `EncodeParams::resize` and the free function `resize` resample colour in
  linear light.
- Comments are written in ISO/IEC 8859-15 (Latin-9), as T.800 registers
  them; `Comment::text` reads them back.

## Threads

A parsed `Codestream` is `Send` and `Sync`: one parse serves decodes on any
number of threads at once. A `Decoder` or an `Encoder` is `Send` and is
used by one thread at a time, so make one per thread. Requests,
parameters, results, errors and warnings are all `Send` and `Sync`.
`tests/threads.rs` checks this as it compiles.

One decode can spread over threads too (`DecodeRequest::executor`): its
code-blocks are decoded ahead of the inverse transform on the threads past
the first, and its pixels, warnings and errors are those of a decode on one
thread. An `Executor` supplies the threads: `ScopedThreads` starts them for
each tile, and with the `parallel` feature a rayon pool keeps them, so
the repeated decodes into a caller's buffer described above also allocate
nothing on the pool. It suits one large image decoded alone; a program
decoding many images at once gains more from a decoder per thread.

## Speed

A decoder decodes each tile-component line by line, makes nothing of the
resolutions a request discards, and writes each line straight into the
caller's pixels. The wavelet and pixel kernels run on the best instruction
set the CPU has, found once per decoder: SSE2 to AVX-512 on x86-64, NEON
on AArch64, simd128 on WebAssembly, and a scalar form elsewhere. Every
level gives the same result, bit for bit. The irreversible wavelet runs in
32-bit floating point; `DecodeRequest::fixed_point` runs it in 16-bit
fixed point for components of up to 8 bits, within about a code value.
[docs/performance.md](../../docs/performance.md) has measurements and how
they were taken.

## What it decodes

Every Part 1 coding feature: all five progression orders and progression
order changes, tiles and tile-parts, precincts, packed packet headers (PPM
and PPT), SOP and EPH markers, every code-block style, both wavelets, both
colour transforms, regions of interest (maxshift), and components of 1 to
38 bits, signed or unsigned, subsampled or not. JP2 files decode from
their first codestream box; `Codestream::jp2_header` gives their header,
and a decode that names no components applies its palette and channel
definitions. `DecodeRequest::srgb` converts a JP2 file's colours to sRGB,
and grey to sRGB's greyscale, from sYCC and from the restricted ICC
profiles (monochrome and three-component matrix-based input and display
profiles), with subsampled components upsampled first, as ITU-T T.803
Annex G tests a JP2 reader; `DecodeRequest::upsample` upsamples alone.
Without them, a decode gives the channels as the file holds them.

## Known limits

- Part 2 marker segments and capabilities, HTJ2K (Part 15) code-blocks,
  and JPEG 2000 files whose file type box does not list JP2 (Motion JPEG
  2000, JPX files that are not JP2 compatible) are refused with
  `Error::Unsupported`, which names what the data needs. JPIP is out of
  scope.
- A code-block of more than 62 bit-planes, which only a large
  region-of-interest shift can give, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows: its
  highest compliance class asks a decoder for 30.
- A conversion to sRGB reads the colour spaces T.800 Annex I defines;
  other enumerated spaces, such as JPX's, and other ICC profiles are
  refused with `Error::Unsupported`. Upsampling replicates samples and
  ignores component registration (CRG) offsets.
- The encoder takes interleaved 8-bit pixels of 1 to 16 channels and up
  to 32,768 samples per side, or planar components of 1 to 38 bits. Its
  JP2 files hold every header box T.800 Annex I defines and no XML, UUID
  or intellectual property box. These are refused with
  `Error::InvalidParameter`: a lossless encode whose coefficients need
  more magnitude bit-planes than Part 1 describes (37), which only
  components of more than 33 bits can; a region of interest shifting a
  code-block past the 62 bit-planes pnj2k decodes; and a layer of every
  pass after which a code-block would still lack passes, a packet adding
  at most 164 to a code-block (T.800 Table B.4), as only a large shift
  makes it. The encoder
  chooses its parameters per image and per component, which the main
  header carries for every tile, so its tile-part headers hold no COD,
  COC, QCD, QCC, RGN or POC of their own; and it declares Profile 0 or
  Profile 1 at most, the profiles past them (Rsiz's cinema, broadcast and
  IMF values) being for sequences of frames, whose limits one image does
  not carry.
- A comment can hold only what Latin-9 can encode; other text is refused
  with `Error::InvalidParameter`.
- A parse or decode keeps the first 256 distinct warnings and drops the
  rest.

## Examples

`examples/` holds four small programs:

```sh
cargo run --example probe -- image.j2c
cargo run --release --example decode -- image.j2c out.ppm [reduce]
cargo run --release --example prefix -- image.j2c [steps]
cargo run --release --example encode -- image.ppm out.j2c [lossless]
```

The `pnj2k` command-line tool, in the `pnj2k-cli` crate, describes, decodes
and encodes files with more options.

## Safety

The crate forbids `unsafe` code (`#![forbid(unsafe_code)]`). No input makes
it panic; fuzzing of parsing, decoding, extending, converting colour and
encoding holds that.
[SECURITY.md](../../SECURITY.md) says what counts as a security bug and how
to report one.

## Minimum supported Rust version

Rust 1.89. It is raised only for a feature the code needs, and only in a
minor release.

## Licence

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
