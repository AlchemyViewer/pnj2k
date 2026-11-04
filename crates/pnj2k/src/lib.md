A JPEG 2000 codec: a decoder and an encoder for Part 1 (ISO/IEC 15444-1,
ITU-T T.800) codestreams and JP2 files, with Second Life's texture upload
profile a preset of the encoder.

0.1.0 is a beta, and the API may still change in 0.2. Its one cargo feature
for ordinary use, `parallel`, implements [`Executor`] for rayon's thread
pools; `unstable-measure` exposes the encoder's measurement hooks for the
repository's own tools, outside semantic versioning.

# Decoding

[`probe`] reads a codestream's size and structure from its main header
without allocating. [`Codestream::parse`] reads every header and records
where the packet data lies. A [`Decoder`] then decodes the parsed
codestream, as often as wanted, at any reduced resolution, whole or a
rectangle of it ([`DecodeRequest::region`]), into interleaved pixels or into
one plane per component:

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
    .format(pnj2k::PixelFormat::Gray8);
let image = decoder.decode(&cs, &bytes, &req)?;
assert_eq!((image.width(), image.height()), (4, 4));
assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
# Ok::<(), pnj2k::Error>(())
```

[`Decoder::decode_into`] writes into the caller's buffer, with a stride,
and with its rows flipped where the request asks, as images stored
bottom-up want. [`Codestream::decoded_shape`] gives the buffer's format
and size from the headers:

```rust
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;

let req = pnj2k::DecodeRequest::new().flip_rows(true);
let shape = cs.decoded_shape(&req)?;
let stride = 16;
let mut buf = vec![0u8; stride * shape.height as usize];
let out = pnj2k::ImageMut::new(&mut buf, shape.width, shape.height, stride);
pnj2k::Decoder::new().decode_into(&cs, &bytes, &req, out)?;
# Ok::<(), pnj2k::Error>(())
```

[`Decoder::decode_planes`] gives every requested component exactly, each
at its own size, precision and signedness, which interleaved pixels cannot
hold for subsampled, signed or deep components:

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

A JP2 file says what its colours are. A decode gives its channels as the
file holds them, with its palette applied and its channels in their
order, unless the request asks for sRGB ([`DecodeRequest::srgb`]): then
sYCC and restricted ICC profiles are converted to sRGB, and grey to sRGB's
greyscale, with subsampled components upsampled first, as ITU-T T.803
Annex G tests a JP2 reader. [`DecodeRequest::upsample`] upsamples alone.
[`Jp2Header`] gives what the file's header box says.

A decoder reuses working memory between decodes, releasing retained
buffers when keeping them would exceed a subsequent decode's limits.
Consecutive successful decodes using the same parsed [`Codestream`], the
data it was parsed from and the same request reuse those buffers. Writing
those decodes into a caller's buffer allocates nothing where the lines go
straight into its pixels, no tile is decoded whole and nothing is warned
of.

# Prefixes and reach

A file cut short decodes, in lenient mode, to the best image its whole
packets give, once its main header is whole. The result's [`Reach`] says
how many quality layers the data held for each number of discarded
resolution levels. [`Codestream::extend`] takes a longer prefix of the
same data and reads only the packets the new bytes hold, and
[`Codestream::reach`] says what a prefix holds without decoding it:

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

A decode's time follows the coding passes its packet headers claim, which
T.800 requires decoded however few bytes lie behind them, so a small file
can take as long as a real image of its size. A caller that must bound it
lowers [`Limits::max_area`] or [`Limits::max_decoded_bytes`], or raises
the flag it gives [`DecodeRequest::cancel`].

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

An [`Encoder`] writes a codestream, or a JP2 file ([`EncodeParams::jp2`],
[`Jp2`]), from interleaved 8-bit pixels ([`Encoder::encode`]) or from
planar components of 1 to 38 bits ([`Encoder::encode_components`]).
[`EncodeParams::new`] starts from Part 1's usual parameters: one tile,
five decomposition levels of the 9/7 wavelet (the 5/3 where
[`reversible`](EncodeParams::reversible)), 64x64 code-blocks, the colour
transform where the first three components allow it, LRCP progression,
and one quality layer of every pass. Every parameter Part 1 lets an
encoder choose is set on top of it: tiles and tile-parts, levels,
code-blocks and their style, precincts, the progression and its changes,
quantisation, each per component ([`ComponentParams`]); quality layers by
bytes, slope, PSNR or every pass ([`Layer`]); the optional marker segments
([`Markers`]); Profile 0 or 1 ([`Profile`]); a region of interest
([`Roi`]):

```rust
let rgb: Vec<u8> = (0..96 * 64).flat_map(|i| [(i % 96) as u8, (i / 96) as u8, 40]).collect();
let image = pnj2k::ImageRef::new(&rgb, 96, 64, 96 * 3, 3);
let params = pnj2k::EncodeParams::new()
    .reversible(true)
    .tiles(pnj2k::Tiles::new(64, 64))
    .progression(pnj2k::Progression::Rpcl)
    .layers(&[pnj2k::Layer::Bytes(3000), pnj2k::Layer::All])
    .markers(pnj2k::Markers::SOP | pnj2k::Markers::EPH)
    .jp2(pnj2k::Jp2::new());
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
and the limit.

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
    .content(pnj2k::Content::Colour)
    .comment("uploaded");
let bytes = pnj2k::Encoder::new(params).encode(&image)?;

// An alpha of 255 everywhere is dropped, leaving three components.
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
assert_eq!(cs.info().components, 3);
# Ok::<(), pnj2k::Error>(())
```

Layer sizes follow the byte-target rules above, and each layer takes the
passes that remove the most weighted squared error for their bytes, each
pass cut at the fewest bytes that decode it. For lossy colour
the preset weights errors by T.800's contrast sensitivity weights for
texels seen close up ([`Weighting::NEAR`]). A quality cap ([`EncodeParams::quality_cap`]) stops
adding passes once the estimated error is too small to see, so that smooth
textures come out smaller than their last layer allows.
[`EncodeParams::reversible`] codes losslessly. [`Content`] says what a
texture holds: colour, data maps coded without the colour transform, or
normal maps. [`resize`] resamples as an encode asked to resize does.

# Threads

A parsed [`Codestream`] is `Send` and `Sync`: one parse serves decodes on
any number of threads at once. A [`Decoder`] or an [`Encoder`] is `Send`
and is used by one thread at a time, so make one per thread. Requests,
parameters, results, errors and warnings are all `Send` and `Sync`.

One decode can spread over threads too ([`DecodeRequest::executor`]): its
code-blocks are decoded ahead of the inverse transform on the threads past
the first, and its pixels, warnings and errors are those of a decode on one
thread. An [`Executor`] supplies the threads: [`ScopedThreads`] starts them
for each tile, and with the `parallel` feature a rayon pool keeps them,
so the repeated decodes into a caller's buffer described above also
allocate nothing on the pool.

```rust
# let grey = vec![128u8; 256 * 256];
# let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
#     .encode(&pnj2k::ImageRef::new(&grey, 256, 256, 256, 1))?;
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
let threads = pnj2k::ScopedThreads::new(4);
let req = pnj2k::DecodeRequest::new().executor(&threads);
let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
assert_eq!(image.width(), 256);
# Ok::<(), pnj2k::Error>(())
```

# Known limits

- Part 2 marker segments and capabilities, HTJ2K (Part 15) code-blocks,
  and JPEG 2000 files whose file type box does not list JP2 (Motion JPEG
  2000, JPX files that are not JP2 compatible) are refused with
  [`Error::Unsupported`], which names what the data needs.
- A code-block of more than 62 bit-planes, which only a large
  region-of-interest shift can give, decodes its 62 most significant
  planes and drops the passes of the rest, as T.803 A.1.6 allows: its
  highest compliance class asks a decoder for 30.
- A conversion to sRGB reads the colour spaces T.800 Annex I defines:
  sRGB, greyscale, sYCC and the restricted ICC profiles. Other
  enumerated spaces, such as JPX's, and other ICC profiles are refused
  with [`Error::Unsupported`]. Upsampling replicates samples and ignores
  component registration (CRG) offsets.
- The encoder writes a raw codestream, or a JP2 file of every header box
  T.800 Annex I defines ([`Jp2`]) but no XML, UUID or intellectual
  property box, from interleaved 8-bit pixels of 1 to 16 channels and up
  to 32,768 samples per side, or from planar components
  ([`Encoder::encode_components`]) of 1 to 38 bits, signed or not,
  subsampled, anywhere on the reference grid: tile grids,
  tile-parts, any decomposition levels, any code-block size and coding
  style, precincts, progression and progression changes, expounded or
  derived quantisation, per component, layers by bytes, slope, PSNR or
  every pass, every optional marker segment Part 1 defines (SOP, EPH,
  TLM, PLT, PLM, PPM, PPT, CRG), Profile 0 and Profile 1, and regions of
  interest by the maxshift method. These are refused with
  [`Error::InvalidParameter`]: a lossless encode whose coefficients need
  more magnitude bit-planes than Part 1 describes (37), which only
  components of more than 33 bits can; a region of interest shifting a
  code-block past the 62 bit-planes pnj2k decodes; and a layer of every
  pass after which a code-block would still lack passes, a packet adding
  at most 164 to a code-block (T.800 Table B.4), as only a large shift
  makes it. A declared profile refuses what breaks it. The encoder
  chooses its parameters per image and per component, which the main
  header carries for every tile, so its tile-part headers hold no COD,
  COC, QCD, QCC, RGN or POC of their own; and it declares Profile 0 or
  Profile 1 at most, the profiles past them (Rsiz's cinema, broadcast and
  IMF values) being for sequences of frames, whose limits one image does
  not carry.
- A comment can hold only what ISO/IEC 8859-15 (Latin-9) can encode;
  other text is refused with [`Error::InvalidParameter`].
- A parse or decode keeps the first 256 distinct warnings and drops the
  rest.

The crate forbids `unsafe` code. Its minimum supported Rust version is
1.89, raised only for a feature the code needs and only in a minor
release.
