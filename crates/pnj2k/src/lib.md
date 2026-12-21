A Rust decoder and encoder for JPEG 2000 Part 1 and HTJ2K codestreams and files.

The crate reads and writes:

- JPEG 2000 Part 1 codestreams and JP2 files, defined by ISO/IEC 15444-1
  and ITU-T T.800;
- HTJ2K codestreams and JPH files, defined by ISO/IEC 15444-15 and
  ITU-T T.814.

The encoder includes a preset for Second Life's texture upload profile.

**Beta.** Version 0.3.0 is a beta: the API may change in 0.4.

New to JPEG 2000? The repository README's
[JPEG 2000 in five minutes](https://github.com/AlchemyViewer/pnj2k#jpeg-2000-in-five-minutes)
explains the terms these pages use. The crate guide's
[glossary](https://github.com/AlchemyViewer/pnj2k/blob/main/crates/pnj2k/README.md#new-to-jpeg-2000)
adds components, code-blocks, passes, precincts and packets.

# Where things are

| Module | What it holds |
|---|---|
| crate root | What a decode or an encode begins with: the [`Decoder`] and its [`DecodeRequest`], the [`Encoder`] with its [`EncodeParams`] and [`ImageRef`], a parsed [`Codestream`], a [`Stream`] that parses a file as it arrives, and the [`Error`], [`Warning`]s, [`Mode`] and [`Limits`] they share |
| [`decode`] | What a decode gives |
| [`encode`] | What else an encode takes |
| [`transcode`] | The transcoder from Part 1 to HTJ2K |
| [`jp2`] | The metadata of JP2 and JPH files |

| Feature | What it adds |
|---|---|
| `parallel` | Decodes, encodes and transcodes on rayon's thread pools: `parallel()` on the pool the calling thread is in, and rayon pools as [`Executor`]s for `parallel_in`. Re-exports rayon as `pnj2k::rayon`. |
| `markers` | `Codestream::markers`: the markers a parse meets, for tools that describe a codestream. Without it, no other parse carries its code. |
| `rows` | `Decoder::decode_rows`: hands a decode's rows to a `RowSink` four at a time as they are made, with the mip levels below them, as box mips or from the resolutions the decode passes through. Most decodes of an image one tile across make no image of the decode's size; the method's documentation lists the conditions. |
| `timing` | `Decoder::timings`: the time the last decode spent reading packet headers, decoding code-blocks, in the wavelet and packing pixels. It costs every decode about 1% (6% on images of 32 by 32 pixels). |
| `unstable-measure` | Measurement hooks used by this repository's tools. It is outside semantic versioning. |

# Decoding

A decode takes up to three steps:

1. **Probe** (optional). [`probe`] reads the image's dimensions and
   coding information from the main header, without allocating.
2. **Parse.** [`Codestream::parse`] reads the headers and records where
   the packet data lies.
3. **Decode.** A [`Decoder`] decodes the parsed codestream. It can
   decode the same parsed codestream again and again: at full or reduced
   resolution, and for the whole image or a rectangle
   ([`DecodeRequest::region`]). The output can be interleaved pixels, or
   one plane for each component.

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it, gives the
// example a codestream to decode.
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
# Ok::<(), pnj2k::Error>(())
```

## Into your own buffer

[`Decoder::decode_into`] writes into a buffer you supply, with a row
stride you choose.

- The request can flip the rows, for bottom-up storage.
- [`Codestream::decoded_shape`] reports the format and dimensions the
  buffer needs, from the headers.

```rust
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;

let req = pnj2k::DecodeRequest::new().flip_rows(true);
let shape = cs.decoded_shape(&req)?;
let stride = 16;
let mut buf = vec![0u8; stride * shape.height as usize];
let out = pnj2k::decode::ImageMut::new(&mut buf, shape.width, shape.height, stride);
pnj2k::Decoder::new().decode_into(&cs, &bytes, &req, out)?;
# Ok::<(), pnj2k::Error>(())
```

## Component planes

[`Decoder::decode_planes`] returns each requested component's decoded
samples with no scaling to a pixel format. Each plane keeps its
component's own size, precision and signedness. Use it for components a
pixel format cannot represent: subsampled, signed or deep ones.

```rust
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;

let planes = pnj2k::Decoder::new().decode_planes(&cs, &bytes, &pnj2k::DecodeRequest::new())?;
for plane in planes.planes() {
    println!("{}x{}, {} bits", plane.width(), plane.height(), plane.precision());
}
# Ok::<(), pnj2k::Error>(())
```

## Fixed or floating point

For components of up to 8 bits, a decode runs the irreversible wavelet in
16-bit fixed point, the approximation [`DecodeRequest::fixed_point`]
documents, unless that asks for floating point. These run in floating
point either way:

- a component whose packets hold data fine enough for fixed point's own
  rounding to count, as most finely quantised whole files do;
- an image's alpha;
- a component of which a decode synthesises no level;
- a decode to an image of 32 by 32 pixels or fewer.

For an image that decodes within its components' range, fixed point lies
within about a code value of floating point. One that decodes far
outside it, as truncated or damaged data may, can saturate fixed point.

## JP2 files and colour

- Decoding a JP2 file to pixels applies its palette and channel
  definitions.
- By default, channels keep the file's colour space.
- [`DecodeRequest::srgb`] converts sYCC and restricted ICC profiles to
  sRGB, and grey to sRGB's greyscale. It upsamples components first, as
  the reader tests in ITU-T T.803 Annex G require.
- [`DecodeRequest::upsample`] upsamples without colour conversion.
- [`DecodeRequest::interpolate`] makes either of them interpolate
  between a subsampled component's samples, rather than repeat them.
- [`Jp2Header`] exposes the header's metadata.

## Reusing memory

A decoder keeps its working buffers from one decode to the next. It
releases them if keeping them would exceed the next decode's limits.

Repeated successful decodes reuse the buffers when the parsed
[`Codestream`], the input data and the request are all unchanged.
Writing into your own buffer then allocates nothing, provided that:

- lines go directly into the pixels;
- no tile-component is too deep for line-based decoding (one that is
  gets decoded whole);
- there are no more than two warnings.

This holds from the second decode on. For an image of more than five
tiles it holds from the sixth decode at the latest: a decoder keeps the
layouts of five tiles, and the image's tiles take turns in them.

# Decoding a file that is still arriving

A *prefix* is the start of a file: the bytes that have arrived so far.
In lenient mode, a prefix decodes as soon as it holds the whole main
header.

A [`Stream`] handles such a file. Give it everything that has come, each
time more does, and decode the codestream it holds; its documentation has
an example. These are the rules it follows, and the calls it makes:

- The decode uses every complete contribution the prefix holds.
- The result's [`Reach`] reports the complete quality layers for each
  reduction level the decode reads. A decode that discards levels reads
  packets only as far as it needs them, and counts for its own number of
  discards and more.
- [`Codestream::extend`] takes a longer prefix, and resumes reading
  packets. It rereads a tile if the tile's parameters, tile-parts or
  packed-header placement change.
- [`Codestream::reach`] reports the layers available, without decoding
  any samples.

```rust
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
# Ok::<(), pnj2k::Error>(())
```

# Lenient and strict modes

| Mode | On truncation or damage |
|---|---|
| [`Mode::Lenient`], the default | A parse or decode works around it where it can, and reports each workaround as a [`Warning`]: at most 256 distinct ones per parse or decode. |
| [`Mode::Strict`] | A parse or decode fails with [`Error::Strict`] at the first, truncation included. |

The repository's
[`docs/behaviour.md`](https://github.com/AlchemyViewer/pnj2k/blob/main/docs/behaviour.md)
gives the whole contract.

# Limits

A hostile file's headers can ask a decoder for vast amounts of memory.
[`Limits`] bounds what a parse or decode allocates. Each limit is
checked before what it bounds is allocated. The limits cover:

- the image's width, height and area;
- its components and tiles;
- the code-blocks and precincts per tile;
- the memory a tile's layout takes;
- the bytes of samples a decode holds.

```rust
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

let limits = pnj2k::Limits::default()
    .max_width(4096)
    .max_height(4096)
    .max_components(5);
let cs = pnj2k::Codestream::parse(&bytes, limits)?;
assert_eq!(cs.info().width, 8);
# Ok::<(), pnj2k::Error>(())
```

More about limits:

- [`Limits::max_progression_volumes`] works differently. It bounds the
  progression volumes a tile's walk takes from its POC segments, and
  past it a decode warns rather than fails.
- Where the system refuses memory for a decode's samples or working
  planes, the decode fails with [`Error::OutOfMemory`].
- [`probe`] checks an image against the default limits.
  [`probe_with_limits`] checks it against those a parse is given, so
  that a probe ahead of a parse takes what the parse takes.

**Bounding decode time.** Decode time depends on the passes the packet
headers signal. T.800 requires decoding them even when little data
remains, so a small file can cost as much time as a full image of its
dimensions. To limit that work, reduce [`Limits::max_area`] or
[`Limits::max_decoded_bytes`], or raise the flag passed to
[`DecodeRequest::cancel`].

# Encoding

An [`Encoder`] writes a codestream, or a JP2 file
([`EncodeParamsBuilder::jp2`], [`Jp2`]). [`Encoder::encode`] takes any
of three kinds of input:

| Input | Type |
|---|---|
| Interleaved 8-bit pixels | [`ImageRef`] |
| Interleaved 16-bit pixels | [`ImageRef16`] |
| Planar components of 1 to 38 bits | [`PlanarImage`](encode::PlanarImage) |

[`EncodeParams::new`] gives Part 1's usual parameters:

- one tile;
- five decomposition levels of the 9/7 wavelet, or of the 5/3 where
  [`reversible`](encode::EncodeParamsBuilder::reversible);
- 64x64 code-blocks;
- the colour transform, where the first three components allow it;
- LRCP progression;
- one quality layer of every pass.

[`EncodeParams::builder`] starts from those, and sets every parameter
Part 1 lets an encoder choose. [`EncodeParamsBuilder::build`] checks
each against its range.

| Parameters | Set with |
|---|---|
| Tiles and tile-parts; the progression and its changes | the builder |
| Decomposition levels, code-blocks and their style, precincts, quantisation | the builder, and for each component [`ComponentParams`] |
| Quality layers: by bytes, slope, PSNR, or every pass | [`Layer`] |
| The optional marker segments | [`Markers`] |
| Profile 0 or 1 | [`Profile`] |
| A region of interest | [`Roi`] |

```rust
let rgb: Vec<u8> = (0..96 * 64).flat_map(|i| [(i % 96) as u8, (i / 96) as u8, 40]).collect();
let image = pnj2k::ImageRef::new(&rgb, 96, 64, 96 * 3, 3);
let params = pnj2k::EncodeParams::builder()
    .reversible(true)
    .tiles(pnj2k::encode::Tiles::new(64, 64))
    .progression(pnj2k::Progression::Rpcl)
    .layers(&[pnj2k::encode::Layer::Bytes(3000), pnj2k::encode::Layer::All])
    .markers(pnj2k::encode::Markers::SOP | pnj2k::encode::Markers::EPH)
    .jp2(pnj2k::jp2::Jp2::new())
    .build()?;
let bytes = pnj2k::Encoder::new(params).encode(&image)?;

let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
assert_eq!((cs.info().tiles, cs.info().layers), (2, 2));
assert!(cs.jp2_header().is_some());
# Ok::<(), pnj2k::Error>(())
```

## Byte targets

- A layer's byte target counts the codestream's headers and packet data.
  A JP2 file's boxes come on top.
- A layer takes as many passes as fit its target. The passes chosen
  remove the most weighted squared error for their bytes, each pass cut
  at the fewest bytes that decode it.
- Headers, empty packets and the passes earlier layers kept can already
  exceed a target. The layer then adds no passes, and its size exceeds
  the target.

## Refused parameters

Parameters outside Part 1's limits, or that break a declared profile,
are refused with [`Error::InvalidParameter`]. Its message names the
parameter and the limit.

- [`build`](encode::EncodeParamsBuilder::build) refuses a parameter that
  is out of range on its own.
- The encode refuses one where the image decides.

## The texture upload preset

[`EncodeParams::second_life`] is a preset of the same parameters,
Second Life's upload profile:

- one tile, LRCP progression and 64x64 code-blocks;
- five decomposition levels at every size;
- quality layers whose cumulative sizes are 600 and 2000 bytes, then
  four times larger each, up to an eighth of the raw image.

```rust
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
# Ok::<(), pnj2k::Error>(())
```

How the layers are filled:

- **Sizes.** Layer sizes follow the byte-target rules above.
- **Weighting.** For lossy colour, the preset uses T.800's
  contrast-sensitivity weights for close viewing, through
  [`Weighting::NEAR`]. It applies them at half strength
  ([`EncodeParamsBuilder::weighting_strength`]), and counts alpha's error
  one and a half times colour's ([`EncodeParamsBuilder::alpha_weight`]).
- **No quality cap.** Every layer is filled to its target: no preset has
  a quality cap. [`EncodeParamsBuilder::quality_cap`] sets one:
  - It stops adding passes at an estimated mean squared error per sample,
    in 8-bit code values. Smooth textures then use fewer bytes than the
    final layer's target, and come out further from their source.
  - Measured errors fall within about a factor of two of the estimate.
  - A cap is colour's: an alpha that is kept takes passes up to each
    layer's target.

Other options:

- [`EncodeParamsBuilder::reversible`] enables lossless coding, to which
  the cap does not apply.
- [`Content`] selects colour, packed data or normal-map treatment.
- [`resize`] uses the same resampling as the encoder.

# Threads

| Object | Rule |
|---|---|
| A parsed [`Codestream`] | `Send` and `Sync`: one parse serves decodes on any number of threads at once. |
| A [`Stream`] | `Send` and `Sync`: decodes share its codestream as they share any, and an update needs it alone. |
| [`Decoder`], [`Encoder`] | `Send`, and used by one thread at a time: make one for each thread. |
| Requests, parameters, results, errors and warnings | `Send` and `Sync`. |

## One decode on many threads

[`DecodeRequest::parallel_in`] spreads one decode over threads. On the
threads past the first, the code-blocks are decoded ahead of the inverse
transform, and each component's transform runs ahead of the output. The
pixels, warnings and errors are those of a decode on one thread.

An [`Executor`] supplies the threads:

- [`ScopedThreads`] starts them for each tile.
- With the `parallel` feature, a rayon pool keeps them. Then the
  repeated decodes into a caller's buffer that allocate nothing
  ([Reusing memory](#reusing-memory)) allocate nothing on the pool
  either, except for the block rayon's own queue takes for every 63rd
  job handed to a pool from outside it.

How the work is split:

- An image of many tiles is decoded with its tiles at once, a tile to a
  thread. This allocates a list of the output's rows for each decode.
- Some executors' threads fall into groups that share a cache, as a pool
  held to each cache group of a processor does. Such an executor says so
  ([`Executor::groups`]). A decode into pixels then decodes the two
  halves of an image's rows at once, each within one group. For an image
  of a few tiles, it decodes each tile within one group
  ([`Executor::run_in`]).
- With the `parallel` feature, an array or a `Vec` of rayon pools is
  such an executor, a group to each pool. A decode on it hands each pool
  past the first a job from outside that pool.

With the `parallel` feature, `DecodeRequest::parallel` spreads a decode
over the rayon pool the calling thread is in, or rayon's global pool
where it is in none, as rayon's own calls do: inside `install`, or in a
`par_iter` over many textures, it decodes on that pool.
`DecodeRequest::parallel_in(&pool)` names a pool instead, and the
calling thread works too from outside it. `Encoder` and `Transcoder`
have the same pair. rayon is re-exported as `pnj2k::rayon`, so a program
builds its pools from the version pnj2k takes.

```rust
# let grey = vec![128u8; 256 * 256];
# let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
#     .encode(&pnj2k::ImageRef::new(&grey, 256, 256, 256, 1))?;
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
let threads = pnj2k::decode::ScopedThreads::new(4);
let req = pnj2k::DecodeRequest::new().parallel_in(&threads);
let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
assert_eq!(image.width(), 256);
# Ok::<(), pnj2k::Error>(())
```

### On rayon's own threads

rayon hands work to a pool with its own calls: `spawn`, `scope`,
`install` and `par_iter`. pnj2k's types go with all of them. A parsed
[`Codestream`] owns what it parsed, a request made with
`DecodeRequest::parallel` borrows nothing, and decoders, encoders and what
they give are `Send`, so a decode can be spawned and its result collected
later. Inside a job of a pool, `parallel` spreads a decode over that pool
through rayon's own work stealing, and no thread outside the pool waits.
Use `parallel` there, not `parallel_in`, whose pool a spawned job, which
must own all it uses, cannot borrow.

- Spread one large texture that is wanted soon with `parallel`. Give many
  at once a thread of the pool each, with no executor: a decoder for each
  thread gains more than spreading every decode, and holds less memory,
  since a spread decode counts working memory for each of the pool's
  threads against its limit.
- A [`Decoder`] serves one thread at a time. Make one in each job, or keep
  a few to hand out, so that their memory stays warm from decode to decode.
- rayon hands a panic in a spawned job to the pool's panic handler, and
  aborts the program where it has none. pnj2k gives its failures as
  `Result`s, so a panic would be a bug, but a handler keeps one from ending
  the program.

An async program awaits a result the same way, with its runtime's one-shot
channel in place of `mpsc`.

```rust
# #[cfg(feature = "parallel")] {
# let grey = vec![128u8; 256 * 256];
# let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
#     .encode(&pnj2k::ImageRef::new(&grey, 256, 256, 256, 1))?;
use std::sync::mpsc;

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

let pool = pnj2k::rayon::ThreadPoolBuilder::new()
    .num_threads(4)
    .panic_handler(|_| eprintln!("a decode panicked"))
    .build()
    .unwrap();
let (results, received) = mpsc::channel();

// One large texture, spread over the pool it is spawned on.
let cs = Codestream::parse(&bytes, Mode::Lenient)?;
let (large, sent) = (bytes.clone(), results.clone());
pool.spawn(move || {
    let req = DecodeRequest::new().parallel();
    let _ = sent.send(Decoder::new().decode(&cs, &large, &req));
});

// Many small ones, each decoded on one thread of the pool.
for texture in [bytes.clone(), bytes.clone()] {
    let sent = results.clone();
    pool.spawn(move || {
        let decoded = Codestream::parse(&texture, Mode::Lenient)
            .and_then(|cs| Decoder::new().decode(&cs, &texture, &DecodeRequest::new()));
        let _ = sent.send(decoded);
    });
}
drop(results);

// Each result as it comes in.
for decoded in received {
    assert_eq!(decoded?.width(), 256);
}
# }
# Ok::<(), pnj2k::Error>(())
```

## One encode on many threads

[`Encoder::parallel_in`] spreads one encode over the same executors. It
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

What the threads past the first reserve counts against what the image
allows its tile layouts. So an encode whose layouts come near that may
be refused on many threads where it is taken on few.

# Known limits

## Reading

- **Part 2 and other file types.** Part 2 capabilities are refused with
  [`Error::Unsupported`], which names what the data needs. So are JPEG
  2000 files whose file type box lists neither JP2 nor JPH, such as
  Motion JPEG 2000 and JPX files that are not JP2 compatible.
- **Part 2 marker segments.** A Part 2 marker segment, in a codestream
  that flags no Part 2 capability, is one Part 1 does not specify. It is
  skipped by its length, with a warning, as T.800 A.1 asks. Strict mode
  refuses it.
- **Very deep code-blocks.** A code-block of more than 62 bit-planes,
  which only a large region-of-interest shift can give, decodes its 62
  most significant planes and drops the passes of the rest. T.803 A.1.6
  allows this: its highest compliance class asks a decoder for 30.
- **Colour spaces.** A conversion to sRGB reads the colour spaces T.800
  Annex I defines: sRGB, greyscale, sYCC and the restricted ICC
  profiles. Other enumerated spaces, such as JPX's, and other ICC
  profiles are refused with [`Error::Unsupported`].
- **Upsampling** repeats samples, or with
  [`DecodeRequest::interpolate`] interpolates linearly between them.
  Each component is placed by its registration (CRG) offset against the
  first's. A component a JP2 palette looks up holds indices, and is
  repeated either way. No longer filter is offered, and repeated samples
  take no account of the offsets.
- **Warnings.** A parse or decode keeps the first 256 distinct warnings
  and drops the rest.

## HTJ2K quality layers

An HT code-block's passes come in sets, and each set codes the block
over again. So quality layers cost HTJ2K what they do not cost Part 1.

- An encode writes each code-block's one HT set whole in one layer,
  which every decoder reads.
- Or it lets a layer send another set ([`HtSets::Multiple`]), which few
  decoders read.
- A decode takes the last of a code-block's HT sets within the layers it
  takes.

## Writing

- **Inputs.** Interleaved encoding accepts 8-bit pixels with 1 to 16
  channels, up to 32,768 samples per side, and 16-bit pixels. Planar
  encoding accepts components of 1 to 38 bits, signed or unsigned,
  subsampled and offset on the reference grid.
- **JP2 files.** [`Jp2`] writes JP2 header boxes, without XML, UUID or
  intellectual property boxes.
- **Encodes that fail.** Encoding fails with
  [`Error::InvalidParameter`] if:
  - lossless coefficients need more than Part 1's 37 magnitude
    bit-planes, which can occur only above 33-bit input precision;
  - an ROI shift pushes a code-block beyond 62 planes;
  - an all-pass layer cannot include every pass. Each packet can add at
    most 164 passes per block, as T.800 Table B.4 specifies, and large
    ROI shifts can exceed that bound.
- **Comments.** A comment can hold only what ISO/IEC 8859-15 (Latin-9)
  can encode. Other text is refused with [`Error::InvalidParameter`].
- **One set of coding parameters.** Coding parameters are chosen per
  image and component, and written in the main header for all tiles.
  Tile-part headers have no separate COD, COC, QCD, QCC, RGN or POC.
- **Profiles.** Only Profiles 0 and 1 can be declared, and parameters
  that violate a declared profile are refused. Cinema, broadcast and IMF
  profiles cover frame sequences whose limits one image cannot
  establish.

# Safety and Rust version

The crate forbids `unsafe` code. Its minimum supported Rust version is
1.89, raised only for a feature the code needs, and only in a minor
release.

[`ComponentParams`]: encode::ComponentParams
[`Content`]: encode::Content
[`EncodeParamsBuilder::build`]: encode::EncodeParamsBuilder::build
[`EncodeParamsBuilder::jp2`]: encode::EncodeParamsBuilder::jp2
[`EncodeParamsBuilder::quality_cap`]: encode::EncodeParamsBuilder::quality_cap
[`EncodeParamsBuilder::weighting_strength`]: encode::EncodeParamsBuilder::weighting_strength
[`EncodeParamsBuilder::alpha_weight`]: encode::EncodeParamsBuilder::alpha_weight
[`EncodeParamsBuilder::reversible`]: encode::EncodeParamsBuilder::reversible
[`Encoder::parallel_in`]: Encoder::parallel_in
[`Executor`]: decode::Executor
[`Executor::groups`]: decode::Executor::groups
[`Executor::run_in`]: decode::Executor::run_in
[`HtSets::Multiple`]: encode::HtSets::Multiple
[`ImageRef16`]: encode::ImageRef16
[`Jp2`]: jp2::Jp2
[`Jp2Header`]: jp2::Jp2Header
[`Layer`]: encode::Layer
[`Markers`]: encode::Markers
[`Profile`]: encode::Profile
[`Reach`]: decode::Reach
[`Roi`]: encode::Roi
[`ScopedThreads`]: decode::ScopedThreads
[`Weighting::NEAR`]: encode::Weighting::NEAR
[`resize`]: encode::resize
