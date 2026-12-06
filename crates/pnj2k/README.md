# pnj2k

A Rust decoder and encoder for JPEG 2000 Part 1 codestreams and JP2
files, defined by ISO/IEC 15444-1 and [ITU-T T.800], and for HTJ2K
codestreams and JPH files, defined by ISO/IEC 15444-15 and
[ITU-T T.814]. The encoder includes a preset for Second Life's texture
upload profile.

Version 0.2.0 is a beta. The API may change in 0.3. See the
[known limits](#known-limits).

## Installing

pnj2k is not published on crates.io yet. Depend on it from its
[repository](https://github.com/AlchemyViewer/pnj2k) at a release's tag:

```toml
[dependencies]
pnj2k = { git = "https://github.com/AlchemyViewer/pnj2k", tag = "v0.2.0" }
```

or from a checkout, with `path = "path/to/pnj2k/crates/pnj2k"` in place of
`git` and `tag`.

The crate root holds what a decode or an encode begins with: `Decoder`
and `DecodeRequest`, `Encoder`, `EncodeParams` and `ImageRef`,
`Codestream`, `Error`, `Warning`, `Mode` and `Limits`. What a decode gives
is in the `decode` module, what an encode takes besides in `encode`, and
the metadata of JP2 and JPH files in `jp2`.

Rust 1.89 or later is required. The `parallel` feature implements
`Executor`, which a decode, an encode or a transcode spreads over threads
on, for rayon thread pools. The `markers` feature adds
`Codestream::markers`, the markers a parse meets, for tools that describe
a codestream; without it no other parse carries its code.
`unstable-measure` exposes measurement hooks used by this repository's
tools and is outside semantic versioning.

## Decoding

`probe` reads image dimensions and coding information from the main
header without allocating. `Codestream::parse` reads headers and
records packet-data offsets. A `Decoder` can reuse that parsed codestream
for repeated decodes, at full or reduced resolution, for the whole image
or a rectangle selected by `DecodeRequest::region`. Output can be
interleaved pixels or one plane per component:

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
        .format(pnj2k::decode::PixelFormat::Gray8);
    let image = decoder.decode(&cs, &bytes, &req)?;
    assert_eq!((image.width(), image.height()), (4, 4));
    assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
    Ok(())
}
```

`Decoder::decode_into` writes into a caller-supplied buffer with a
chosen stride. The request can flip rows for bottom-up storage.
`Codestream::decoded_shape` reports the required format and dimensions
from the headers.

`Decoder::decode_planes` returns each requested component's decoded
samples without pixel-format scaling, at its own size, precision and signedness. This supports
subsampled, signed and deep components that pixel formats cannot represent.
For components of up to 8 bits a decode runs the irreversible wavelet in
16-bit fixed point, but in floating point for a component whose packets
hold data fine enough for fixed point's own rounding to count (most finely
quantised whole files), an image's alpha, a component of which a decode
synthesises no level, and a decode to an image of 32 by 32 pixels or
fewer. `DecodeRequest::fixed_point(false)` asks for floating point
throughout.

A decoder reuses working buffers and releases them if retaining them would
exceed the next decode's limits. Repeated successful decodes reuse buffers
when the parsed `Codestream`, input data and request are unchanged.
Writing into a caller's buffer then allocates nothing if lines go directly
into pixels, no tile-component is too deep for line-based decoding (one
that is, is decoded whole), and there are no more than two warnings:
from the second decode on, or for an image of more than five tiles from
the sixth at the latest, as its tiles' layouts take turns in the five a
decoder keeps.

## Prefixes and reach

In lenient mode, a truncated file decodes once its main header is complete.
The decoder uses the complete contributions available in the prefix.
The result's `Reach` reports complete quality layers for each reduction level.
`Codestream::extend` accepts a longer prefix and resumes packet reading.
It rereads a tile if its parameters, tile-parts or packed-header placement
change. `Codestream::reach` reports available layers without decoding
samples:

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

Decode time depends on the passes signalled in packet headers. T.800
requires decoding them even when little data remains, so a small file can
cost as much time as a full image of its dimensions. To limit that work,
reduce `max_area` or `max_decoded_bytes`, or raise the flag passed
to `DecodeRequest::cancel`.

## Encoding

An `Encoder` writes a codestream, or a JP2 file (`EncodeParamsBuilder::jp2`), from
interleaved 8-bit pixels (`Encoder::encode`), interleaved 16-bit ones
(`ImageRef16`, `Encoder::encode16`) or planar components of 1 to 38 bits
(`Encoder::encode_components`). `EncodeParams::new` gives Part 1's usual
parameters: one tile, five decomposition levels of the 9/7 wavelet (the
5/3 where reversible), 64x64 code-blocks, the colour transform where the
first three components allow it, LRCP progression, and one quality layer
of every pass. `EncodeParams::builder` sets every parameter Part 1 lets an
encoder choose on top of them, and its `build` checks each against its
range: tiles and tile-parts, levels,
code-blocks and their style, precincts, the progression and its changes,
quantisation, each per component (`ComponentParams`); quality layers by
bytes, slope, PSNR or every pass (`Layer`); the optional marker segments
(`Markers`); Profile 0 or 1 (`Profile`); a region of interest (`Roi`); and
the JP2 file's header (`Jp2`):

```rust
use pnj2k::encode::{Layer, Markers, Tiles};
use pnj2k::jp2::Jp2;
use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode, Progression};

fn main() -> Result<(), pnj2k::Error> {
    let rgb: Vec<u8> = (0..96 * 64)
        .flat_map(|i| [(i % 96) as u8, (i / 96) as u8, 40])
        .collect();
    let image = ImageRef::new(&rgb, 96, 64, 96 * 3, 3);
    let params = EncodeParams::builder()
        .reversible(true)
        .tiles(Tiles::new(64, 64))
        .progression(Progression::Rpcl)
        .layers(&[Layer::Bytes(3000), Layer::All])
        .markers(Markers::SOP | Markers::EPH)
        .jp2(Jp2::new())
        .build()?;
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
the parameter and the limit: by `build` where the parameter alone is out
of range, and by the encode where the image decides.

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
        .into_builder()
        .content(pnj2k::encode::Content::Colour)
        .comment("uploaded")
        .build()?;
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
  contrast sensitivity weights for texels seen close up, at half strength
  (`EncodeParamsBuilder::weighting_strength`), and counts alpha's error
  one and a half times colour's (`EncodeParamsBuilder::alpha_weight`): the
  weighting whose layers scored at or above an OpenJPEG-based viewer's
  uploads in PSNR and SSIMULACRA 2 at the sizes a viewer shows.
- Every layer is filled to its target: no preset has a quality cap.
  `EncodeParamsBuilder::quality_cap` sets one, which stops adding passes
  once the error, estimated from each pass's rate-distortion slope,
  reaches the mean squared error given, so that smooth textures come out
  smaller than their last layer allows and further from their source.
  Measured errors land within about a factor of two of the estimate. An
  image's alpha is left out of a cap, and takes passes up to each layer's
  target: a mask's cutoff turns on its exact values.
- `EncodeParamsBuilder::reversible` codes losslessly, with an unbounded last
  layer; the quality cap does not apply.
- `Content` says what a texture holds: colour goes through the colour
  transform, data maps are coded without it, and a lossless normal map is
  coded with the reversible colour transform or without it, whichever an
  estimate of their bits says is smaller (both, keeping the smaller, where
  the estimates are close; without it, where it would leave coefficients
  past the bit-planes a codestream describes).
- `EncodeParamsBuilder::resize` and the free function `resize` resample colour in
  linear light.
- Comments are written in ISO/IEC 8859-15 (Latin-9), as T.800 registers
  them; `Comment::text` reads them back.

## Threads

A parsed `Codestream` is `Send` and `Sync`: one parse serves decodes on any
number of threads at once. A `Decoder`, an `Encoder` or a `Transcoder` is
`Send` and is used by one thread at a time, so make one per thread. Requests,
parameters, results, errors and warnings are all `Send` and `Sync`.
`tests/threads.rs` checks this as it compiles.

One decode can spread over threads too (`DecodeRequest::executor`): on
the threads past the first, its code-blocks are decoded ahead of the
inverse transform and each component's transform runs ahead of the output.
Its pixels, warnings and errors are those of a decode on one thread. An
`Executor` supplies the threads: `ScopedThreads` starts them for
each tile, and with the `parallel` feature a rayon pool keeps them, so
the repeated decodes into a caller's buffer described above also allocate
nothing on the pool, but for the block rayon's own queue takes for every
63rd job handed to a pool from outside it. An image of many tiles
is decoded with its tiles at once, a tile to a thread, which allocates a
list of the output's rows for each decode. An executor whose threads fall
into groups that share a cache, as a pool held to each cache group of a
processor does, says so (`Executor::groups`), and a decode into pixels
then decodes the two halves of an image's rows at once, each within one
group, and of an image of a few tiles each tile within one
(`Executor::run_in`). With the `parallel` feature an array or a `Vec` of
rayon pools is such an executor, a group to a pool; a decode on one hands
each pool past the first a job from outside it. It suits one large image
decoded alone; a program decoding many images at once gains more from a
decoder per thread.

One encode can spread over threads as well (`Encoder::on`), on the same
executors: `encoder.on(&threads).encode(&image)` gives the bytes
`encoder.encode(&image)` gives, on any executor, any number of threads
and whatever order its jobs run in. A tile's rows are read in and taken
through the colour transform, its components are transformed, and its
code-blocks are quantised and coded on the threads, each step on as many
as it has work for and a small image on the caller's alone; resizing, the
layers' allocation and the writing of the codestream stay on the caller's
thread. The encoder keeps a block coder for each thread it has coded on,
and the wavelet's working memory for each it has transformed on.
What the threads past the first reserve of those counts against what
the image allows its tile layouts, 16 bytes a sample and 64 MiB: an encode
whose layouts come near that is refused on many threads where it is
taken on few, and an encode on one thread counts what it always did.

So can one transcode (`Transcoder::on`):
`transcoder.on(&threads).transcode(&cs, &data)` gives the bytes
`transcoder.transcode(&cs, &data)` gives, on any executor, any number of
threads and whatever order its jobs run in. Each tile's code-blocks are
decoded and coded again on as many threads as they have work for, a
small tile on the caller's alone; reading the packet headers and writing
the packets and marker segments stay on the caller's thread. What the
threads past the first reserve, a code-block decoder's buffers and the
largest code-block's magnitudes, counts against the codestream's
`Limits::max_decoded_bytes`, as a decode's code-block decoders do, and
so does what a transcode writes, on any number of threads alike.

## Speed

A decoder decodes each tile-component line by line, makes nothing of the
resolutions a request discards, and writes each line straight into the
caller's pixels. The wavelet and pixel kernels run on the best instruction
set the CPU has, found once per decoder: SSE2 to AVX-512 on x86-64, NEON
on AArch64, simd128 on WebAssembly, and a scalar form elsewhere. Every
level gives the same result, bit for bit. The irreversible wavelet runs in
16-bit fixed point for components of up to 8 bits, and in 32-bit floating
point for deeper components and for those `DecodeRequest::fixed_point`
lists: fine data, an image's alpha, a component with no level synthesised
and an image of 32 by 32 pixels or fewer.
`DecodeRequest::fixed_point(false)` runs it in floating point throughout:
slower, and for an image that decodes within its components' range
within about a code value of fixed point. The default and floating point
both meet ITU-T T.803's class 1 limits on its test codestreams
([docs/compliance.md](../../docs/compliance.md)); data that decodes far
outside the range, as truncated or damaged data may, can saturate fixed
point.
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
Annex G tests a JP2 reader; `DecodeRequest::upsample` upsamples alone,
and `DecodeRequest::interpolate` has either interpolate between a
subsampled component's samples rather than repeat them.
Without them, a decode gives the channels as the file holds them.

HTJ2K codestreams decode too: HT code-blocks, alone or beside Part 1's in
a tile-component, with every other feature above. JPH files are read as
JP2 files are, and `DecodeRequest::srgb` converts their parameterised
colour for H.273's standard dynamic range code points.

## Known limits

- Part 2 capabilities, and JPEG 2000 files whose file type box lists
  neither JP2 nor JPH (Motion JPEG 2000, JPX files that are not JP2
  compatible) are refused with `Error::Unsupported`, which names what the data
  needs. A Part 2 marker segment in a codestream that flags no Part 2
  capability is one Part 1 does not specify: it is skipped by its length,
  with a warning, as T.800 A.1 asks, and strict mode refuses it. JPIP is out of
  scope.
- An HT code-block's passes come in sets that each code it over again, so
  quality layers cost HTJ2K what they do not cost Part 1. An encode
  writes each code-block's one HT set whole in one layer, which every
  decoder reads, or lets a layer send another (`HtSets::Multiple`), which few
  do. A decode takes the last of a code-block's HT sets within the layers
  it takes.
- A code-block of more than 62 bit-planes, which only a large
  region-of-interest shift can give, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows: its
  highest compliance class asks a decoder for 30.
- A conversion to sRGB reads the colour spaces T.800 Annex I defines;
  other enumerated spaces, such as JPX's, and other ICC profiles are
  refused with `Error::Unsupported`.
- Upsampling repeats samples, or with `DecodeRequest::interpolate`
  interpolates linearly between them, each component placed by its
  registration (CRG) offset against the first's. No longer filter is
  offered, and repeated samples take no account of the offsets.
- Interleaved encoding accepts 8-bit pixels with 1 to 16 channels, up to
  32,768 samples per side. `Encoder::encode_components` accepts planar
  components of 1 to 38 bits, signed or unsigned, subsampled and offset
  on the reference grid. `Jp2` writes JP2 header boxes, without XML,
  UUID or intellectual property boxes.
- Encoding fails with `Error::InvalidParameter` if lossless coefficients
  need more than Part 1's 37 magnitude bit-planes, which can occur only
  above 33-bit input precision. It also fails if an ROI shift pushes a
  code-block beyond 62 planes, or an all-pass layer cannot include every
  pass. Each packet can add at most 164 passes per block, as T.800
  Table B.4 specifies. Large ROI shifts can exceed that bound.
- Coding parameters are chosen per image and component and written in the
  main header for all tiles. Tile-part headers have no separate COD, COC,
  QCD, QCC, RGN or POC. Only Profiles 0 and 1 can be declared. Parameters
  that violate a declared profile are refused. Cinema, broadcast and IMF
  profiles cover frame sequences whose limits one image cannot establish.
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

The crate forbids `unsafe` code (`#![forbid(unsafe_code)]`). No input
should cause a panic. Fuzz targets check parsing, decoding, extension,
colour conversion, encoding and transcoding against that requirement.
[SECURITY.md](../../SECURITY.md) defines security bugs and how to report them.

## Minimum supported Rust version

Rust 1.89. It is raised only for a feature the code needs, and only in a
minor release.

## Licence

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
[ITU-T T.814]: https://www.itu.int/rec/T-REC-T.814
