# pnj2k

A JPEG 2000 codec: decoding and encoding for Part 1 (ISO/IEC 15444-1,
[ITU-T T.800]) codestreams and JP2 files.

**Status:** the decoder handles all of Part 1, with fast paths for
single-tile 8-bit images such as Second Life's textures; the encoder writes
Second Life's upload profile. The API may change before a first release.

## Decoding

[`probe`] reads a codestream's size and structure from its main header
without allocating. [`Codestream::parse`] reads the headers and records
where the packet data lies; a [`Decoder`] then decodes it, as many times
as wanted, at any reduced resolution, into interleaved pixels or into one
plane a component:

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it.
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
let pixels: &[u8] = image.as_u8().unwrap();
# assert!(pixels.iter().all(|&v| v == 128));
# Ok::<(), pnj2k::Error>(())
```

A decode can write into the caller's buffer, with a stride and with its
rows flipped, as images stored bottom-up want:

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it.
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
# let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
# let mut decoder = pnj2k::Decoder::new();
let mut buf = vec![0u8; 16 * 8];
let req = pnj2k::DecodeRequest::new().flip_rows(true);
decoder.decode_into(&cs, &bytes, &req, pnj2k::ImageMut::new(&mut buf, 8, 8, 16))?;
# Ok::<(), pnj2k::Error>(())
```

[`Decoder::decode_planes`] gives every component exactly, each at its own
size, precision and signedness, which interleaved pixels cannot hold for
subsampled, signed or deep components:

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it.
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
# let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
# let mut decoder = pnj2k::Decoder::new();
let planes = decoder.decode_planes(&cs, &bytes, &pnj2k::DecodeRequest::new())?;
for plane in planes.planes() {
    println!("{}x{}, {} bits", plane.width(), plane.height(), plane.precision());
}
# Ok::<(), pnj2k::Error>(())
```

## Encoding

An [`Encoder`] writes Second Life's upload profile
([`EncodeParams::second_life`]), which every viewer that streams textures
reads: one tile, LRCP, 64x64 code-blocks, five decomposition levels at
every size, the irreversible colour transform, and quality layers of 600
and 2000 bytes, then four times larger up to an eighth of the raw image:

```rust
let rgba: Vec<u8> = (0..64 * 64).flat_map(|i| [(i % 64 * 4) as u8, 90, 40, 255]).collect();
let image = pnj2k::ImageRef::new(&rgba, 64, 64, 64 * 4, 4);
let params = pnj2k::EncodeParams::second_life()
    .content(pnj2k::Content::Colour)
    .comment("uploaded");
let bytes = pnj2k::Encoder::new(params).encode(&image)?;
// An alpha of 255 everywhere is coded as three components.
let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
assert_eq!(cs.info().components, 3);
# Ok::<(), pnj2k::Error>(())
```

Each layer, every header counted, lands on its size. Each code-block's
passes are cut at the least bytes a decoder needs to decode them, and the
encoder decides what each layer holds by the squared error each pass removes
for its bytes, weighted by what the layer's decodes show: the subband's
contribution to the image, the colour transform, and by default T.800's
contrast sensitivity weights for texels seen close up ([`Weighting`]).
[`EncodeParams::reversible`] codes losslessly, with an unbounded last layer.
[`Content`] says what a texture holds: data maps are coded without the
colour transform, normal maps losslessly with whichever colour transform
gives the smaller file. A quality cap stops adding passes once differences
stop showing, so smooth textures come out smaller than their last layer
allows.

## Prefixes and damage

A file cut short decodes to the best image its whole packets give, and is
never an error once its main header is whole. The result reports what the
data held, so that a caller fetching byte ranges knows what its bytes
decode to:

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it.
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

let prefix = &bytes[..bytes.len() - 3];
let cs = pnj2k::Codestream::parse(prefix, pnj2k::Mode::Lenient)?;
let image = pnj2k::Decoder::new().decode(&cs, prefix, &pnj2k::DecodeRequest::new())?;
assert!(image.warnings().contains(&pnj2k::Warning::Truncated));
assert!(!image.reach().is_complete());
# Ok::<(), pnj2k::Error>(())
```

The default mode, [`Mode::Lenient`], decodes every conforming codestream
and works around damage where it can: a tile-part length that runs past
the data or misses the next marker, unknown marker segments, bytes after
the end of the codestream, damaged packet headers. Each is reported as a
[`Warning`]. [`Mode::Strict`] fails at the first instead. The repository's
`docs/behaviour.md` gives the whole contract.

[`Limits`] bound the image size, the component and tile counts, the
code-blocks and the memory a decode takes, checked before anything is
allocated:

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it.
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

let limits = pnj2k::Limits::default()
    .max_width(4096)
    .max_height(4096)
    .max_components(5);
let cs = pnj2k::Codestream::parse_with_limits(&bytes, pnj2k::Mode::Lenient, limits)?;
# Ok::<(), pnj2k::Error>(())
```

A codestream parsed from a prefix can take a longer prefix of the same data
with [`Codestream::extend`], which reads only the packets the new bytes
hold; [`Codestream::reach`] says what a prefix holds without decoding it:

```rust
// An 8x8 mid-grey texture, encoded as Second Life uploads it.
let grey = vec![128u8; 8 * 8];
let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;

let short = &bytes[..bytes.len() - 6];
let mut cs = pnj2k::Codestream::parse(short, pnj2k::Mode::Lenient)?;
assert!(!cs.reach(short)?.is_complete());
cs.extend(&bytes)?;
assert!(cs.reach(&bytes)?.is_complete());
# Ok::<(), pnj2k::Error>(())
```

## Speed

A [`Decoder`] keeps its working memory, so that decoding a texture into a
caller's buffer again allocates nothing where nothing is warned of. It decodes
each tile-component line by line, with nothing made of the resolutions a
request discards, and writes each line straight into the caller's pixels.
The wavelet and pixel kernels run on the best vector instructions the CPU
has (SSE4.2, AVX2, AVX-512 or NEON), found once a decoder, and give the same
result on every machine. The irreversible wavelet runs in 32-bit floating
point; [`DecodeRequest::fixed_point`] runs it in 16-bit fixed point for
8-bit components, within about a code value. The repository's
`docs/performance.md` has measurements.

## What it decodes

Every Part 1 feature: all five progression orders and progression order
changes, tiles and tile-parts, precincts, packed packet headers (PPM, PPT),
SOP and EPH markers, every code-block style, both wavelets, both colour
transforms, regions of interest (maxshift), and components of 1 to 38 bits,
signed or unsigned, subsampled or not. JP2 files decode from their first
codestream box; their header box is read and given by
[`Codestream::jp2_header`].

Not covered: Part 2 extensions, Motion JPEG 2000, JPIP, JPX and HTJ2K (Part
15). A codestream that needs them is refused with [`Error::Unsupported`],
naming what it needs.

## Safety

No panic on any input, held by fuzzing. The crate has no `unsafe` code.

## Minimum supported Rust version

Rust 1.89. Raising it takes a minor release.

## Licence

Licensed under either of [Apache License, Version 2.0] or [MIT license] at
your option.

[ITU-T T.800]: https://www.itu.int/rec/T-REC-T.800
[Apache License, Version 2.0]: https://www.apache.org/licenses/LICENSE-2.0
[MIT license]: https://opensource.org/licenses/MIT
