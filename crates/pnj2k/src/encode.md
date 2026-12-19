The parameters an encode takes, and the kinds of image it accepts.

# Setting parameters

Start a builder, change what you need, and call
[`build`](EncodeParamsBuilder::build), which checks each value:

```rust
use pnj2k::EncodeParams;
use pnj2k::encode::Layer;

let params = EncodeParams::builder()
    .layers(&[Layer::Psnr(40.0)])
    .build()?;
# let _ = params;
# Ok::<(), pnj2k::Error>(())
```

[`EncodeParams::builder`](crate::EncodeParams::builder) starts from Part
1's usual parameters. To start from a preset instead, call
[`into_builder`](crate::EncodeParams::into_builder) on it, as in
`EncodeParams::second_life().into_builder()`.

Most of this module is what the builder's methods take:

| To choose | Use |
|---|---|
| Lossless or lossy | [`reversible`](EncodeParamsBuilder::reversible) |
| How large, or how good, each quality layer is | [`Layer`] |
| What the image holds: colour, data or a normal map | [`Content`] |
| How error is weighed between parts of the image | [`Weighting`] |
| HTJ2K, and other code-block options | [`BlockStyle`], [`HtSets`] |
| Tiles | [`Tiles`], [`TileParts`], [`TileAllocation`] |
| The order of the data | [`Progression`](crate::Progression), [`ProgressionChange`] |
| How coarsely a lossy encode rounds | [`Quantisation`], [`QuantisationStyle`] |
| An area that arrives first | [`Roi`] |
| One component coded unlike the rest | [`ComponentParams`] |
| Optional markers, and a declared profile | [`Markers`], [`Profile`] |
| A JP2 file and its metadata | [`jp2::Jp2`](crate::jp2::Jp2) |

# Kinds of image

| Image | Type | Method |
|---|---|---|
| Interleaved, 8-bit | [`ImageRef`](crate::ImageRef) | [`encode`](crate::Encoder::encode) |
| Interleaved, up to 16-bit | [`ImageRef16`] | [`encode16`](crate::Encoder::encode16) |
| Separate planes, each with its own size, depth and sign | [`Components`] of [`ComponentRef`]s | [`encode_components`](crate::Encoder::encode_components) |

[`resize`] shrinks or enlarges pixels exactly as
[`EncodeParamsBuilder::resize`] does, for when you want the resized image
itself.

# Threads

An encode runs on the thread that calls it. To spread it over several, go
through [`Encoder::on`](crate::Encoder::on), which takes an [`Executor`]
and gives a [`Threaded`] encoder with the same methods. The executors are
those a decode takes: [`ScopedThreads`], a rayon pool with the `parallel`
feature, or your own.

The bytes are the same on any number of threads. A small image, such as a
colour one of about a hundred pixels a side, stays on the calling thread.

# Examples

Encoding a texture with the streaming preset on four threads:

```rust
use pnj2k::encode::ScopedThreads;
use pnj2k::{EncodeParams, Encoder, ImageRef};

let pixels: Vec<u8> = (0..256 * 256 * 4).map(|i| (i * 7 % 253) as u8).collect();
let image = ImageRef::new(&pixels, 256, 256, 256 * 4, 4);
let mut encoder = Encoder::new(EncodeParams::second_life());
let threads = ScopedThreads::new(4);
let bytes = encoder.on(&threads).encode(&image)?;
assert_eq!(bytes, encoder.encode(&image)?); // the same on one thread
# Ok::<(), pnj2k::Error>(())
```

Encoding 12-bit samples as HTJ2K, in four tiles and two quality layers:

```rust
use pnj2k::encode::{BlockStyle, ImageRef16, Layer, Tiles};
use pnj2k::{Codestream, EncodeParams, Encoder, Mode};

let samples: Vec<u16> = (0..64 * 64).map(|i| (i % 4096) as u16).collect();
let image = ImageRef16::new(&samples, 64, 64, 64, 1).precision(12);
let params = EncodeParams::builder()
    .reversible(true)
    .block_style(BlockStyle::HT)
    .tiles(Tiles::new(32, 32))
    .layers(&[Layer::Bytes(2000), Layer::All])
    .build()?;
let bytes = Encoder::new(params).encode16(&image)?;

let codestream = Codestream::parse(&bytes, Mode::Strict)?;
assert_eq!((codestream.info().tiles, codestream.info().layers), (4, 2));
# Ok::<(), pnj2k::Error>(())
```
