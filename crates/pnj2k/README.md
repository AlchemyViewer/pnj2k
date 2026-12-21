# pnj2k

**A JPEG 2000 and HTJ2K decoder and encoder for Rust.** This is the
guide to the `pnj2k` crate. It shows how to decode, how to decode a file
that is still arriving, how to set limits, how to encode, and how to
spread work over threads. The [API reference](https://docs.rs/pnj2k) on
docs.rs lists every type and function.

The crate reads and writes:

- JPEG 2000 Part 1 codestreams and JP2 files, defined by ISO/IEC 15444-1
  and [ITU-T T.800];
- HTJ2K codestreams and JPH files, defined by ISO/IEC 15444-15 and
  [ITU-T T.814].

The encoder includes a preset for Second Life's texture upload profile
([below](#second-lifes-upload-profile)).

> **Beta.** Version 0.3.0 is a beta: the API may change in 0.4. See the
> [known limits](#known-limits).

## Contents

- [New to JPEG 2000?](#new-to-jpeg-2000)
- [Installing](#installing)
- [Decoding](#decoding)
- [Decoding a file that is still arriving](#decoding-a-file-that-is-still-arriving)
- [Lenient and strict modes](#lenient-and-strict-modes)
- [Limits](#limits)
- [Encoding](#encoding)
- [Threads](#threads)
- [Speed](#speed)
- [What it decodes](#what-it-decodes)
- [Known limits](#known-limits)
- [Examples](#examples)
- [Safety](#safety)
- [Minimum supported Rust version](#minimum-supported-rust-version)
- [Licence](#licence)

## New to JPEG 2000?

The repository README's
[JPEG 2000 in five minutes](../../README.md#jpeg-2000-in-five-minutes)
explains codestreams and JP2 files, lossless and lossy coding, resolution
levels, quality layers, tiles, HTJ2K, and lenient and strict modes. This
guide also uses a few terms from inside a codestream:

- **Component.** One channel of the image as coded, such as red or
  alpha. Components can differ in size (*subsampled*) and in bit depth.
- **Main header.** The marker segments at the start of a codestream,
  which describe the whole image. A *marker segment* is one header
  field, named by a two-byte marker such as SOT or COD.
- **Code-block.** The wavelet's output is cut into small rectangles,
  64 by 64 samples by default, and each is coded on its own.
- **Coding pass.** A code-block is coded one bit-plane at a time, most
  significant first, in passes that each add detail. A quality layer
  holds some of each code-block's passes.
- **Precinct and packet.** A *precinct* groups the code-blocks of one
  resolution of one component in a tile. A *packet* carries one quality
  layer of one precinct.

## Installing

```toml
[dependencies]
pnj2k = "0.3"
```

Rust 1.89 or later is required.

### Optional features

| Feature | What it adds |
|---|---|
| `parallel` | Decodes, encodes and transcodes on rayon's thread pools: `parallel()` on the pool the calling thread is in, and rayon pools as `Executor`s for `parallel_in`. An `Executor` is what a decode, an encode or a transcode spreads over threads on ([Threads](#threads)). Re-exports rayon as `pnj2k::rayon`. |
| `markers` | `Codestream::markers`: the markers a parse meets, for tools that describe a codestream. Without the feature, no other parse carries its code. |
| `rows` | `Decoder::decode_rows`: hands a decode's rows to a `RowSink` four at a time as they are made, with the mip levels below them, as box mips or from the resolutions the decode passes through. Most decodes of an image one tile across make no image of the decode's size; the method's documentation lists the conditions. |
| `timing` | `Decoder::timings`: the time the last decode spent reading packet headers, decoding code-blocks, in the wavelet and packing pixels. It costs every decode about 1% (6% on images of 32 by 32 pixels). |
| `unstable-measure` | Measurement hooks used by this repository's tools. It is outside semantic versioning. |

### Where things are

| Module | What it holds |
|---|---|
| crate root | What a decode or an encode begins with: `Decoder` and `DecodeRequest`, `Encoder`, `EncodeParams` and `ImageRef`, `Codestream`, `Stream`, `Error`, `Warning`, `Mode` and `Limits` |
| `decode` | What a decode gives |
| `encode` | What else an encode takes |
| `transcode` | The transcoder from Part 1 to HTJ2K |
| `jp2` | The metadata of JP2 and JPH files |

## Decoding

A decode takes up to three steps:

1. **Probe** (optional). `probe` reads the image's dimensions and coding
   information from the main header, without allocating.
2. **Parse.** `Codestream::parse` reads the headers and records where
   the packet data lies.
3. **Decode.** A `Decoder` decodes the parsed codestream. It can decode
   the same parsed codestream again and again: at full or reduced
   resolution, and for the whole image or a rectangle
   (`DecodeRequest::region`). The output can be interleaved pixels, or
   one plane for each component.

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

### Into your own buffer

`Decoder::decode_into` writes into a buffer you supply, with a row
stride you choose.

- The request can flip the rows, for bottom-up storage.
- `Codestream::decoded_shape` reports the format and dimensions the
  buffer needs, from the headers alone.

### Component planes

`Decoder::decode_planes` returns each requested component's decoded
samples with no scaling to a pixel format. Each plane keeps its
component's own size, precision and signedness. Use it for components a
pixel format cannot represent: subsampled, signed or deep ones.

### Reusing memory

A decoder keeps its working buffers from one decode to the next. It
releases them if keeping them would exceed the next decode's limits.

Repeated successful decodes reuse the buffers when the parsed
`Codestream`, the input data and the request are all unchanged. Writing
into your own buffer then allocates nothing, provided that:

- lines go directly into the pixels;
- no tile-component is too deep for line-based decoding (one that is
  gets decoded whole);
- there are no more than two warnings.

This holds from the second decode on. For an image of more than five
tiles it holds from the sixth decode at the latest: a decoder keeps the
layouts of five tiles, and the image's tiles take turns in them.

## Decoding a file that is still arriving

A *prefix* is the start of a file: the bytes that have arrived so far.
In lenient mode, a prefix decodes as soon as it holds the whole main
header.

A `Stream` handles such a file. Give it everything that has come, each
time more does, and decode the codestream it holds. `examples/prefix.rs`
uses one. These are the rules it follows, and the calls it makes:

- The decode uses every complete contribution the prefix holds.
- The result's `Reach` reports, for each reduction level, which quality
  layers were complete.
- `Codestream::extend` takes a longer prefix of the same file, and
  resumes reading packets where it stopped. It rereads a tile if the
  tile's parameters, tile-parts or packed-header placement change.
- `Codestream::reach` reports the layers available, without decoding
  any samples.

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

### The shortest prefix

A prefix that ends before both bytes of the first tile-part's SOT marker
gives `Error::Truncated`, since a longer one may hold more of the main
header. `Codestream::parse_main_header` takes it, and decodes
to every component's mid-level.

### Rows from a prefix

The rows a decode hands out as it makes them (`Decoder::decode_rows`,
feature `rows`) take prefixes as a decode into pixels does. So a texture
can be put on screen at each step of its arrival:

- The first level is the pixels `decode_into` gives of the same prefix,
  byte for byte, with the same `Reach` and warnings.
- The mip levels are made as for a whole codestream. By default each is
  the means of the level above. With `MipFilter::Wavelet`, where the
  decode makes no image of its size, each level the codestream has a
  resolution for is, within a code value, what a decode of the prefix
  discarding as many levels gives.
- A codestream parsed once and extended as its bytes arrive hands out the
  rows a parse of each prefix afresh does, on one thread or over several.
- A main header read alone hands out mid-level rows.

## Lenient and strict modes

| Mode | On truncation or damage |
|---|---|
| `Mode::Lenient`, the default | A parse or decode works around it where it can, and reports each workaround as a `Warning`: at most 256 distinct ones per parse or decode. |
| `Mode::Strict` | A parse or decode fails with `Error::Strict` at the first, truncation included. |

[docs/behaviour.md] gives the whole contract.

## Limits

A hostile file's headers can ask a decoder for vast amounts of memory.
`Limits` bounds what a parse or decode allocates. Each limit is checked
before what it bounds is allocated. The limits cover:

- the image's width, height and area;
- its components and tiles;
- the code-blocks and precincts in each tile;
- the memory a tile's layout takes;
- the bytes of samples a decode holds.

The defaults take any image up to 65,535 samples a side, 256 MiB of
layout and 1 GiB of samples. If you know your images are small, set
smaller limits:

```rust
fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 8 * 8];
    let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
        .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

    let limits = pnj2k::Limits::default()
        .max_width(4096)
        .max_height(4096)
        .max_components(5);
    let cs = pnj2k::Codestream::parse(&bytes, limits)?;
    assert_eq!(cs.info().width, 8);
    Ok(())
}
```

More about limits:

- `max_progression_volumes` works differently. It bounds the progression
  volumes a tile's walk takes from its POC segments, and past it a
  decode warns rather than fails.
- `probe` checks an image against the default limits.
  `probe_with_limits` checks it against the limits you give a parse.
- Where the system refuses memory for a decode's samples or working
  planes, the decode fails with `Error::OutOfMemory` rather than
  aborting.

### Bounding decode time

Decode time depends on the passes the packet headers signal. T.800
requires decoding them even when little data remains, so a small file
can cost as much time as a full image of its dimensions. To limit that
work:

- reduce `max_area` or `max_decoded_bytes`, or
- raise the flag you passed to `DecodeRequest::cancel`.

## Encoding

An `Encoder` writes a codestream, or a JP2 file
(`EncodeParamsBuilder::jp2`). `Encoder::encode` takes any of three kinds
of input:

| Input | Type |
|---|---|
| Interleaved 8-bit pixels | `ImageRef` |
| Interleaved 16-bit pixels | `ImageRef16` |
| Planar components of 1 to 38 bits | `PlanarImage` |

### Parameters

`EncodeParams::new` gives Part 1's usual parameters:

- one tile;
- five decomposition levels of the 9/7 wavelet, or of the 5/3 where
  reversible;
- 64x64 code-blocks;
- the colour transform, where the first three components allow it;
- LRCP progression;
- one quality layer of every pass.

`EncodeParams::builder` starts from those, and sets every parameter
Part 1 lets an encoder choose. Its `build` checks each against its
range.

| Parameters | Set with |
|---|---|
| Tiles and tile-parts; the progression and its changes | the builder |
| Decomposition levels, code-blocks and their style, precincts, quantisation | the builder, and for each component `ComponentParams` |
| Quality layers: by bytes, slope, PSNR, or every pass | `Layer` |
| The optional marker segments | `Markers` |
| Profile 0 or 1 | `Profile` |
| A region of interest | `Roi` |
| The JP2 file's header | `Jp2` |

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

### Byte targets

- A layer's byte target counts the codestream's headers and packet data.
  A JP2 file's boxes come on top.
- A layer takes as many passes as fit its target.
- Headers, empty packets and the passes earlier layers kept can already
  exceed a target. The layer then adds no passes, and its size exceeds
  the target.

### Refused parameters

Parameters outside Part 1's limits, or that break a declared profile,
are refused with `Error::InvalidParameter`. Its message names the
parameter and the limit.

- `build` refuses a parameter that is out of range on its own.
- The encode refuses one where the image decides.

### Second Life's upload profile

`EncodeParams::second_life` is a preset of the same parameters. It gives
the profile every Second Life viewer decodes:

- one tile, LRCP progression and 64x64 code-blocks;
- five decomposition levels at every image size;
- quality layers whose cumulative sizes are 600 and 2000 bytes, then
  four times larger each, up to an eighth of the raw image.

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

How the layers are filled:

- **Sizes.** Layer sizes follow the [byte-target rules](#byte-targets)
  above.
- **Passes.** Each pass is cut at the fewest bytes that decode it. Each
  layer takes the passes that remove the most weighted squared error for
  their bytes.
- **Weighting.** For lossy colour, the preset's weighting
  (`Weighting::NEAR`) uses T.800's contrast sensitivity weights for
  texels seen close up. It applies them at half strength
  (`EncodeParamsBuilder::weighting_strength`), and counts alpha's error
  one and a half times colour's (`EncodeParamsBuilder::alpha_weight`).
  This is the weighting whose layers scored at or above an
  OpenJPEG-based viewer's uploads, in PSNR and SSIMULACRA 2, at the sizes
  a viewer shows.
- **No quality cap.** Every layer is filled to its target: no preset has
  a quality cap. `EncodeParamsBuilder::quality_cap` sets one:
  - It stops adding passes once the error, estimated from each pass's
    rate-distortion slope, reaches the mean squared error given. Smooth
    textures then come out smaller than their last layer allows, and
    further from their source.
  - Measured errors land within about a factor of two of the estimate.
  - An image's alpha is left out of a cap, and takes passes up to each
    layer's target: a mask's cut-off depends on its exact values.

Other options:

- **Lossless.** `EncodeParamsBuilder::reversible` codes losslessly, with
  an unbounded last layer. The quality cap does not apply.
- **Content.** `Content` says what a texture holds:
  - colour goes through the colour transform;
  - data maps are coded without it;
  - a lossless normal map is coded with the reversible colour transform
    or without it, whichever an estimate of their bits says is smaller.
    Where the estimates are close, it codes both and keeps the smaller.
    Where the transform would leave coefficients past the bit-planes a
    codestream describes, it codes without it.
- **Resizing.** `EncodeParamsBuilder::resize`, and the free function
  `resize`, resample colour in linear light.
- **Comments** are written in ISO/IEC 8859-15 (Latin-9), as T.800
  registers them. `Comment::text` reads them back.

## Threads

### Which objects can be shared

| Object | Rule |
|---|---|
| A parsed `Codestream` | `Send` and `Sync`: one parse serves decodes on any number of threads at once. |
| A `Stream` | `Send` and `Sync`: decodes share its codestream as they share any, and an update needs it alone. |
| `Decoder`, `Encoder`, `Transcoder` | `Send`, and used by one thread at a time: make one for each thread. |
| Requests, parameters, results, errors and warnings | `Send` and `Sync`. |

`tests/threads.rs` checks this as it compiles.

### One decode on many threads

`DecodeRequest::parallel_in` spreads one decode over threads. On the
threads past the first, the code-blocks are decoded ahead of the inverse
transform, and each component's transform runs ahead of the output. The
pixels, warnings and errors are those of a decode on one thread.

An `Executor` supplies the threads:

- `ScopedThreads` starts them for each tile.
- With the `parallel` feature, a rayon pool keeps them. Then the
  repeated decodes into your own buffer that
  [allocate nothing](#reusing-memory) allocate nothing on the pool
  either, except for the block rayon's own queue takes for every 63rd
  job handed to a pool from outside it.

How the work is split:

- An image of many tiles is decoded with its tiles at once, a tile to a
  thread. This allocates a list of the output's rows for each decode.
- Some executors' threads fall into groups that share a cache, as a pool
  held to each cache group of a processor does. Such an executor says so
  (`Executor::groups`). A decode into pixels then decodes the two halves
  of an image's rows at once, each within one group. For an image of a
  few tiles, it decodes each tile within one group (`Executor::run_in`).
- With the `parallel` feature, an array or a `Vec` of rayon pools is
  such an executor, a group to each pool. A decode on it hands each pool
  past the first a job from outside that pool.

With the `parallel` feature, `DecodeRequest::parallel` spreads a decode
over the rayon pool the calling thread is in, or rayon's global pool
where it is in none, as rayon's own calls do: inside `install`, or in a
`par_iter` over many textures, it decodes on that pool.
`DecodeRequest::parallel_in(&pool)` names a pool instead, and the
calling thread works too from outside it. `Encoder` and `Transcoder`
have the same pair. rayon is re-exported as `pnj2k::rayon`, so you build
your pools from the version pnj2k takes.

Spreading one decode suits one large image decoded alone. A program
decoding many images at once gains more from a decoder for each thread.

#### On rayon's own threads

rayon hands work to a pool with its own calls: `spawn`, `scope`,
`install` and `par_iter`. pnj2k's types go with all of them. A parsed
`Codestream` owns what it parsed, a request made with
`DecodeRequest::parallel` borrows nothing, and decoders, encoders and what
they give are `Send`. So `pool.spawn` takes a decode, and a channel brings
its result back: `mpsc`, or an async runtime's one-shot channel to await.
Inside a job of a pool, `parallel` spreads a decode over that pool
through rayon's own work stealing, and no thread outside the pool waits.
Use `parallel` there, not `parallel_in`, whose pool a spawned job, which
must own all it uses, cannot borrow.

- Spread one large texture that is wanted soon with `parallel`. Give many
  at once a thread of the pool each, with no executor.
- A `Decoder` serves one thread at a time: make one in each job, or keep a
  few to hand out.
- rayon hands a panic in a spawned job to the pool's panic handler, and
  aborts the program where it has none. Set one.

The crate's documentation has the example.

### One encode on many threads

`Encoder::parallel_in` spreads one encode over the same executors. It
changes no bytes: `encoder.parallel_in(&threads).encode(&image)` gives
the bytes `encoder.encode(&image)` gives, on any executor, on any number
of threads, and whatever order its jobs run in.

| On the threads | On the caller's thread |
|---|---|
| Reading each tile's rows in and through the colour transform | Resizing |
| Transforming the components | Allocating passes to the layers |
| Quantising and coding the code-blocks | Writing the codestream |

Each step runs on as many threads as it has work for. A small image is
encoded on the caller's thread alone.

The encoder keeps a block coder for each thread it has coded on, and
the wavelet's working memory for each thread it has transformed on.
What the threads past the first reserve of those counts against what
the image allows its tile layouts: 16 bytes a sample plus 64 MiB. So an
encode whose layouts come near that allowance can be refused on many
threads and taken on few. An encode on one thread counts what it always
did.

### One transcode on many threads

`Transcoder::parallel_in` does the same for a transcode:
`transcoder.parallel_in(&threads).transcode(&cs, &data)` gives the bytes
`transcoder.transcode(&cs, &data)` gives, on any executor, on any number
of threads, and whatever order its jobs run in.

- Each tile's code-blocks are decoded and coded again on as many threads
  as they have work for. A small tile is transcoded on the caller's
  thread alone.
- Reading the packet headers, and writing the packets and marker
  segments, stay on the caller's thread.
- What the threads past the first reserve counts against the
  codestream's `Limits::max_decoded_bytes`, as a decode's code-block
  decoders do. That is a code-block decoder's buffers and the largest
  code-block's magnitudes. What a transcode writes counts too, on any
  number of threads alike.

## Speed

A decoder saves work in three ways:

- It decodes each tile-component line by line.
- It does no work for the resolutions a request discards.
- It writes each line straight into the caller's pixels.

The wavelet and pixel kernels run on the best instruction set the CPU
has, found once for each decoder. Every level gives the same result, bit
for bit.

| Platform | Instruction sets |
|---|---|
| x86-64 | SSE2 to AVX-512 |
| AArch64 | NEON |
| WebAssembly | simd128 |
| Elsewhere | A scalar form |

[docs/performance.md] has measurements, and how they were taken.

### Fixed or floating point

The irreversible (9/7) wavelet runs in one of two forms:

- **16-bit fixed point** for components of up to 8 bits. This is the
  default.
- **32-bit floating point** for deeper components, and for these, which
  `DecodeRequest::fixed_point` lists:
  - a component whose packets hold data fine enough for fixed point's
    own rounding to count, as most finely quantised whole files do;
  - an image's alpha;
  - a component of which a decode synthesises no level;
  - a decode to an image of 32 by 32 pixels or fewer.

`DecodeRequest::fixed_point(false)` asks for floating point throughout.
It is slower. For an image that decodes within its components' range, it
gives results within about a code value of fixed point.

The default and floating point both meet ITU-T T.803's class 1 limits on
its test codestreams ([docs/compliance.md]). Data that decodes far
outside the range, as truncated or damaged data may, can saturate fixed
point.

## What it decodes

**JPEG 2000 Part 1:** every coding feature.

- All five progression orders, and progression order changes.
- Tiles and tile-parts, and precincts.
- Packed packet headers (PPM and PPT), and SOP and EPH markers.
- Every code-block style.
- Both wavelets and both colour transforms.
- Regions of interest (maxshift).
- Components of 1 to 38 bits, signed or unsigned, subsampled or not.

**JP2 files.**

- They decode from their first codestream box.
- `Codestream::jp2_header` gives their header.
- A decode that names no components applies the file's palette and
  channel definitions.

**Colour conversion and upsampling.** Without these options, a decode
gives the channels as the file holds them.

- `DecodeRequest::srgb` converts a JP2 file's colours to sRGB, and grey
  to sRGB's greyscale. It converts from sYCC and from the restricted ICC
  profiles: monochrome, and three-component matrix-based input and
  display profiles. It upsamples subsampled components first. This is
  how ITU-T T.803 Annex G tests a JP2 reader.
- `DecodeRequest::upsample` upsamples alone.
- `DecodeRequest::interpolate` makes either of them interpolate between
  a subsampled component's samples, rather than repeat them.

**HTJ2K.**

- HT code-blocks decode alone or beside Part 1's in a tile-component,
  with every other feature above.
- JPH files are read as JP2 files are. `DecodeRequest::srgb` converts
  their parameterised colour for H.273's standard dynamic range code
  points.

## Known limits

### Reading

- **Part 2 and other file types.** Part 2 capabilities are refused with
  `Error::Unsupported`, which names what the data needs. So are JPEG
  2000 files whose file type box lists neither JP2 nor JPH, such as
  Motion JPEG 2000 and JPX files that are not JP2 compatible.
- **Part 2 marker segments.** A Part 2 marker segment, in a codestream
  that flags no Part 2 capability, is one Part 1 does not specify. It is
  skipped by its length, with a warning, as T.800 A.1 asks. Strict mode
  refuses it.
- **JPIP** is out of scope.
- **Very deep code-blocks.** A code-block of more than 62 bit-planes,
  which only a large region-of-interest shift can give, decodes its 62
  most significant planes and drops the passes of the rest. T.803 A.1.6
  allows this: its highest compliance class asks a decoder for 30.
- **Colour spaces.** A conversion to sRGB reads the colour spaces T.800
  Annex I defines. Other enumerated spaces, such as JPX's, and other ICC
  profiles are refused with `Error::Unsupported`.
- **Upsampling** repeats samples, or with `DecodeRequest::interpolate`
  interpolates linearly between them. Each component is placed by its
  registration (CRG) offset against the first's. No longer filter is
  offered, and repeated samples take no account of the offsets.
- **Warnings.** A parse or decode keeps the first 256 distinct warnings
  and drops the rest.

### HTJ2K quality layers

An HT code-block's passes come in sets, and each set codes the block
over again. So quality layers cost HTJ2K what they do not cost Part 1.

- An encode writes each code-block's one HT set whole in one layer,
  which every decoder reads.
- Or it lets a layer send another set (`HtSets::Multiple`), which few
  decoders read.
- A decode takes the last of a code-block's HT sets within the layers it
  takes.

### Writing

- **Inputs.** Interleaved encoding accepts 8-bit pixels with 1 to 16
  channels, up to 32,768 samples per side, and 16-bit pixels. Planar
  encoding accepts components of 1 to 38 bits, signed or unsigned,
  subsampled and offset on the reference grid.
- **JP2 files.** `Jp2` writes JP2 header boxes, without XML, UUID or
  intellectual property boxes.
- **Encodes that fail.** Encoding fails with `Error::InvalidParameter`
  if:
  - lossless coefficients need more than Part 1's 37 magnitude
    bit-planes, which can occur only above 33-bit input precision;
  - an ROI shift pushes a code-block beyond 62 planes;
  - an all-pass layer cannot include every pass. Each packet can add at
    most 164 passes per block, as T.800 Table B.4 specifies, and large
    ROI shifts can exceed that bound.
- **Comments.** A comment can hold only what Latin-9 can encode. Other
  text is refused with `Error::InvalidParameter`.
- **One set of coding parameters.** Coding parameters are chosen per
  image and component, and written in the main header for all tiles.
  Tile-part headers have no separate COD, COC, QCD, QCC, RGN or POC.
- **Profiles.** Only Profiles 0 and 1 can be declared, and parameters
  that violate a declared profile are refused. Cinema, broadcast and IMF
  profiles cover frame sequences whose limits one image cannot
  establish.

## Examples

`examples/` holds four small programs:

```sh
cargo run --example probe -- image.j2c
cargo run --release --example decode -- image.j2c out.ppm [reduce]
cargo run --release --example prefix -- image.j2c [steps]
cargo run --release --example encode -- image.ppm out.j2c [lossless]
```

The `pnj2k` command-line tool, in the `pnj2k-cli` crate, describes,
decodes and encodes files with more options.

## Safety

The crate forbids `unsafe` code (`#![forbid(unsafe_code)]`). No input
should cause a panic. Fuzz targets check parsing, decoding, extension,
colour conversion, encoding and transcoding against that requirement.
[SECURITY.md](../../SECURITY.md) defines security bugs and how to report
them.

## Minimum supported Rust version

Rust 1.89. It is raised only for a feature the code needs, and only in a
minor release.

## Licence

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
[ITU-T T.814]: https://www.itu.int/rec/T-REC-T.814
[docs/behaviour.md]: ../../docs/behaviour.md
[docs/compliance.md]: ../../docs/compliance.md
[docs/performance.md]: ../../docs/performance.md
