A Rust decoder and encoder for JPEG 2000 Part 1 and HTJ2K codestreams and files.

Part 1 codestreams and JP2 files are defined by ISO/IEC 15444-1 and
ITU-T T.800, HTJ2K codestreams and JPH files by ISO/IEC 15444-15 and
ITU-T T.814. The encoder includes a preset for Second Life's texture
upload profile.

The crate root holds what a decode or an encode begins with: the
[`Decoder`] and its [`DecodeRequest`], the [`Encoder`] with its
[`EncodeParams`] and [`ImageRef`], a parsed [`Codestream`], and the
[`Error`], [`Warning`]s, [`Mode`] and [`Limits`] they share. What a decode
gives is in [`decode`], what an encode takes besides in [`encode`], the
transcoder from Part 1 to HTJ2K in [`transcode`], and the metadata of JP2
and JPH files in [`jp2`].

Version 0.3.0 is a beta. The API may change in 0.4. The `parallel` feature
implements [`Executor`] for rayon thread pools. The `markers` feature adds
`Codestream::markers`, the markers a parse meets, for tools that describe
a codestream; without it no other parse carries its code.
`unstable-measure` exposes measurement hooks used by this repository's
tools and is outside semantic versioning.

# Decoding

[`probe`] reads image dimensions and coding information from the main
header without allocating. [`Codestream::parse`] reads headers and
records packet-data offsets. A [`Decoder`] can reuse that parsed codestream
for repeated decodes, at full or reduced resolution, for the whole image
or a rectangle selected by [`DecodeRequest::region`]. Output can be
interleaved pixels or one plane per component:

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

[`Decoder::decode_into`] writes into a caller-supplied buffer with a
chosen stride. The request can flip rows for bottom-up storage.
[`Codestream::decoded_shape`] reports the required format and dimensions
from the headers:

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

[`Decoder::decode_planes`] returns each requested component's decoded
samples without pixel-format scaling, at its own size, precision and signedness. It supports
subsampled, signed and deep components that pixel formats cannot represent.
For components of up to 8 bits a decode runs the irreversible wavelet in
16-bit fixed point, the approximation [`DecodeRequest::fixed_point`]
documents, unless that asks for floating point. Some run in floating
point either way: a component whose packets hold data fine enough for
fixed point's own rounding to count, as most finely quantised whole files
do, an image's alpha, a component of which a decode synthesises no level,
and a decode to an image of 32 by 32 pixels or fewer. For an image that
decodes within its components' range, fixed point lies within about a
code value of floating point; one that decodes far outside it, as
truncated or damaged data may, can saturate fixed point.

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

JP2 pixel decoding applies the palette and channel definitions. By default,
channels retain the file's colour space. [`DecodeRequest::srgb`] converts
sYCC and restricted ICC profiles to sRGB, and grey to sRGB's greyscale.
It upsamples components first, as the reader tests in ITU-T T.803 Annex G
require. [`DecodeRequest::upsample`] upsamples without colour conversion,
and [`DecodeRequest::interpolate`] has either interpolate between a
subsampled component's samples rather than repeat them.
[`Jp2Header`] exposes the header metadata.

A decoder reuses working buffers and releases them if retaining them would
exceed the next decode's limits. Repeated successful decodes reuse buffers
when the parsed [`Codestream`], input data and request are unchanged.
Writing into a caller's buffer then allocates nothing if lines go directly
into pixels, no tile-component is too deep for line-based decoding (one
that is, is decoded whole), and there are no more than two warnings:
from the second decode on, or for an image of more than five tiles from
the sixth at the latest, as its tiles' layouts take turns in the five a
decoder keeps.

# Prefixes and reach

In lenient mode, a truncated file decodes once its main header is complete.
The decoder uses the complete contributions available in the prefix.
The result's [`Reach`] reports complete quality layers for each reduction level
the decode reads: a decode that discards levels reads packets only as far
as it needs them, and counts for its own number of discards and more.
[`Codestream::extend`] accepts a longer prefix and resumes packet reading.
It rereads a tile if its parameters, tile-parts or packed-header placement
change. [`Codestream::reach`] reports available layers without decoding
samples:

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

# Modes, warnings and limits

In the default mode, [`Mode::Lenient`], a parse or decode works around
truncation and damage where it can and reports each workaround as a
[`Warning`], at most 256 distinct ones per parse or decode.
[`Mode::Strict`] fails with [`Error::Strict`] at the first instead,
truncation included. The repository's `docs/behaviour.md` gives the whole
contract.

[`Limits`] bound what hostile headers can make a parse or decode
allocate: the image's width, height and area, its components and tiles,
the code-blocks and precincts per tile, the memory a tile's layout takes,
and the bytes of samples a decode holds, each checked before what it
bounds is allocated. [`Limits::max_progression_volumes`] bounds instead
the progression volumes a tile's walk takes from its POC segments, and
past it a decode warns rather than fails. Where the system refuses memory
for a decode's samples or working planes, the decode fails with
[`Error::OutOfMemory`]. [`probe`] checks an image against the default
limits, and [`probe_with_limits`] against those a parse is given, so that a
probe ahead of a parse takes what the parse takes.

Decode time depends on the passes signalled in packet headers. T.800
requires decoding them even when little data remains, so a small file can
cost as much time as a full image of its dimensions. To limit that work,
reduce [`Limits::max_area`] or [`Limits::max_decoded_bytes`], or raise the flag passed
to [`DecodeRequest::cancel`].

```rust
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

let limits = pnj2k::Limits::default()
    .max_width(4096)
    .max_height(4096)
    .max_components(5);
let cs = pnj2k::Codestream::parse_with_limits(&bytes, pnj2k::Mode::Lenient, limits)?;
assert_eq!(cs.info().width, 8);
# Ok::<(), pnj2k::Error>(())
```

# Encoding

An [`Encoder`] writes a codestream, or a JP2 file ([`EncodeParamsBuilder::jp2`],
[`Jp2`]), from interleaved 8-bit pixels ([`Encoder::encode`]),
interleaved 16-bit ones ([`ImageRef16`], [`Encoder::encode16`]) or
planar components of 1 to 38 bits ([`Encoder::encode_components`]).
[`EncodeParams::new`] gives Part 1's usual parameters: one tile, five
decomposition levels of the 9/7 wavelet (the 5/3 where
[`reversible`](encode::EncodeParamsBuilder::reversible)), 64x64 code-blocks, the
colour transform where the first three components allow it, LRCP
progression, and one quality layer of every pass.
[`EncodeParams::builder`] sets every parameter Part 1 lets an encoder
choose on top of them, and [`EncodeParamsBuilder::build`] checks each
against its range: tiles and tile-parts, levels,
code-blocks and their style, precincts, the progression and its changes,
quantisation, each per component ([`ComponentParams`]); quality layers by
bytes, slope, PSNR or every pass ([`Layer`]); the optional marker segments
([`Markers`]); Profile 0 or 1 ([`Profile`]); a region of interest
([`Roi`]):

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

Layer byte targets count codestream headers and packet data; JP2 boxes
are additional. A layer takes as many passes as fit its target. If
headers, empty packets and passes retained from earlier layers already
exceed the target, the layer adds no passes and its size exceeds the
target. The passes chosen remove the most weighted squared error for
their bytes, each pass cut at the fewest bytes that decode it.
Parameters outside Part 1's limits, or that break a declared profile, are
refused with [`Error::InvalidParameter`], its message naming the parameter
and the limit: by [`build`](encode::EncodeParamsBuilder::build) where the
parameter alone is out of range, and by the encode where the image
decides.

[`EncodeParams::second_life`] is a preset of the same parameters, Second
Life's upload profile: one tile, LRCP progression, 64x64 code-blocks, five
decomposition levels at every size, and quality layers whose cumulative
sizes are 600 and 2000 bytes, then four times larger up to an eighth of
the raw image:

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

Layer sizes follow the byte-target rules above. For lossy colour, the
preset uses T.800's contrast-sensitivity weights for close viewing through
[`Weighting::NEAR`], at half strength
([`EncodeParamsBuilder::weighting_strength`]), and counts alpha's error one
and a half times colour's ([`EncodeParamsBuilder::alpha_weight`]). Every
layer is filled to its target: no preset has a
quality cap. [`EncodeParamsBuilder::quality_cap`] sets one, which stops
adding passes at an estimated mean squared error per sample in 8-bit code
values, so that smooth textures use fewer bytes than the final layer
target and come out further from their source. Measured errors fall
within about a factor of two of the estimate. A cap is colour's: an alpha
that is kept takes passes up to each layer's target.

[`EncodeParamsBuilder::reversible`] enables lossless coding, for which the cap does
not apply. [`Content`] selects colour, packed data or normal-map treatment.
[`resize`] uses the same resampling as the encoder.

# Threads

A parsed [`Codestream`] is `Send` and `Sync`: one parse serves decodes on
any number of threads at once. A [`Decoder`] or an [`Encoder`] is `Send`
and is used by one thread at a time, so make one per thread. Requests,
parameters, results, errors and warnings are all `Send` and `Sync`.

One decode can spread over threads too ([`DecodeRequest::executor`]): on
the threads past the first, its code-blocks are decoded ahead of the
inverse transform and each component's transform runs ahead of the output.
Its pixels, warnings and errors are those of a decode on one thread. An
[`Executor`] supplies the threads: [`ScopedThreads`] starts them
for each tile, and with the `parallel` feature a rayon pool keeps them,
so the repeated decodes into a caller's buffer described above also
allocate nothing on the pool, but for the block rayon's own queue takes
for every 63rd job handed to a pool from outside it. An image of many tiles
is decoded with its tiles at once, a tile to a thread, which allocates a
list of the output's rows for each decode. An executor whose threads fall
into groups that share a cache, as a pool held to each cache group of a
processor does, says so ([`Executor::groups`]), and a decode into pixels
then decodes the two halves of an image's rows at once, each within one
group, and of an image of a few tiles each tile within one
([`Executor::run_in`]). With the `parallel` feature an array or a `Vec` of
rayon pools is such an executor, a group to a pool; a decode on one hands
each pool past the first a job from outside it.

One encode can spread over threads as well ([`Encoder::on`]), on the same
executors: `encoder.on(&threads).encode(&image)` gives the bytes
`encoder.encode(&image)` gives, on any executor, any number of threads
and whatever order its jobs run in. A tile's rows are read in and taken
through the colour transform, its components are transformed, and its
code-blocks are quantised and coded on the threads, each step on as many
as it has work for and a small image on the caller's alone; resizing, the
layers' allocation and the writing of the codestream stay on the caller's
thread. What the threads past the first reserve counts against what the
image allows its tile layouts, so an encode whose layouts come near that
may be refused on many threads where it is taken on few.

```rust
# let grey = vec![128u8; 256 * 256];
# let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
#     .encode(&pnj2k::ImageRef::new(&grey, 256, 256, 256, 1))?;
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
let threads = pnj2k::decode::ScopedThreads::new(4);
let req = pnj2k::DecodeRequest::new().executor(&threads);
let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
assert_eq!(image.width(), 256);
# Ok::<(), pnj2k::Error>(())
```

# Known limits

- Part 2 capabilities, and JPEG 2000 files whose file type box lists
  neither JP2 nor JPH (Motion JPEG 2000, JPX files that are not JP2
  compatible) are refused with [`Error::Unsupported`], which names what the data
  needs. A Part 2 marker segment in a codestream that flags no Part 2
  capability is one Part 1 does not specify: it is skipped by its length,
  with a warning, as T.800 A.1 asks, and strict mode refuses it.
- An HT code-block's passes come in sets that each code it over again, so
  quality layers cost HTJ2K what they do not cost Part 1. An encode
  writes each code-block's one HT set whole in one layer, which every
  decoder reads, or lets a layer send another ([`HtSets::Multiple`]), which few
  do. A decode takes the last of a code-block's HT sets within the layers
  it takes.
- A code-block of more than 62 bit-planes, which only a large
  region-of-interest shift can give, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows: its
  highest compliance class asks a decoder for 30.
- A conversion to sRGB reads the colour spaces T.800 Annex I defines:
  sRGB, greyscale, sYCC and the restricted ICC profiles. Other
  enumerated spaces, such as JPX's, and other ICC profiles are refused
  with [`Error::Unsupported`].
- Upsampling repeats samples, or with [`DecodeRequest::interpolate`]
  interpolates linearly between them, each component placed by its
  registration (CRG) offset against the first's; a component a JP2
  palette looks up holds indices, and is repeated either way. No longer
  filter is offered, and repeated samples take no account of the
  offsets.
- Interleaved encoding accepts 8-bit pixels with 1 to 16 channels, up to
  32,768 samples per side. [`Encoder::encode_components`] accepts planar
  components of 1 to 38 bits, signed or unsigned, subsampled and offset
  on the reference grid. [`Jp2`] writes JP2 header boxes, without XML,
  UUID or intellectual property boxes.
- Encoding fails with [`Error::InvalidParameter`] if lossless coefficients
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
- A comment can hold only what ISO/IEC 8859-15 (Latin-9) can encode;
  other text is refused with [`Error::InvalidParameter`].
- A parse or decode keeps the first 256 distinct warnings and drops the
  rest.

The crate forbids `unsafe` code. Its minimum supported Rust version is
1.89, raised only for a feature the code needs and only in a minor
release.

[`ComponentParams`]: encode::ComponentParams
[`Content`]: encode::Content
[`EncodeParamsBuilder::build`]: encode::EncodeParamsBuilder::build
[`EncodeParamsBuilder::jp2`]: encode::EncodeParamsBuilder::jp2
[`EncodeParamsBuilder::quality_cap`]: encode::EncodeParamsBuilder::quality_cap
[`EncodeParamsBuilder::weighting_strength`]: encode::EncodeParamsBuilder::weighting_strength
[`EncodeParamsBuilder::alpha_weight`]: encode::EncodeParamsBuilder::alpha_weight
[`EncodeParamsBuilder::reversible`]: encode::EncodeParamsBuilder::reversible
[`Encoder::on`]: Encoder::on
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
