The parameters an encode takes, its images beyond 8-bit pixels, and the
threads it can run on.

[`EncodeParams::new`](crate::EncodeParams::new) and
[`EncodeParams::second_life`](crate::EncodeParams::second_life) are whole
sets of parameters. Any other set comes from an [`EncodeParamsBuilder`],
which [`EncodeParams::builder`](crate::EncodeParams::builder) starts and
[`EncodeParams::into_builder`](crate::EncodeParams::into_builder) starts
from a set already made. Its [`build`](EncodeParamsBuilder::build) checks
each parameter against its range. Most of this module is what the
builder's methods take:

- How the codestream is laid out: [`Tiles`], [`TileParts`],
  [`ProgressionChange`], the optional [`Markers`], and the [`Profile`]
  the codestream declares.
- How samples are coded: [`BlockStyle`], with [`HtSets`] for HT
  code-blocks; [`Quantisation`] and its [`QuantisationStyle`]; a region
  of interest, [`Roi`]; and [`ComponentParams`] for a component coded
  unlike the rest.
- How bytes are spent: a [`Layer`] target for each quality layer; their
  [`TileAllocation`] among tiles; and the [`Weighting`] of error among
  subbands.
- What the image is: [`Content`], which decides how colour, packed data
  and normal maps are treated.

The progression order is the crate root's
[`Progression`](crate::Progression), which a parse reports too, and a
JP2 file's metadata is [`jp2::Jp2`](crate::jp2::Jp2).

[`Encoder::encode`](crate::Encoder::encode) takes any kind of image
([`ImageSource`]). Interleaved 8-bit pixels are the crate root's
[`ImageRef`](crate::ImageRef). The others are here: [`ImageRef16`],
interleaved samples of up to 16 bits; and [`PlanarImage`], a
[`PlaneRef`] for each component, of its own size, depth and signedness.
[`ComponentSamples`] is the slice a component's samples come in.

[`resize`] resamples pixels as an encode told to resize them
([`EncodeParamsBuilder::resize`]) does, for a caller that wants the
resized image itself.

An encode runs on the caller's thread unless it is made through
[`Encoder::parallel_in`](crate::Encoder::parallel_in), which names an
[`Executor`] and gives a [`Threaded`] encoder: the encoder's own methods,
spread over the executor's threads. The executor is the one a decode takes
([`DecodeRequest::parallel_in`](crate::DecodeRequest::parallel_in)), the
same trait under [`decode`](crate::decode): [`ScopedThreads`] is the one
the crate supplies, and the `parallel` feature implements the trait for
rayon's thread pools, and adds `Encoder::parallel`, an encode on the rayon
pool the calling thread is in. The bytes are the same on any executor, any number
of threads and whatever order its jobs run in, and so is an error, with
one exception: what each thread past the first reserves counts against
what the image allows its tile layouts, so an encode whose layouts come
near that may be refused on many threads where it is taken on few. A
tile's rows are read in and taken through the colour transform, its
components are transformed and its code-blocks are quantised and coded on
the threads, each step on as many as it has work for: a colour image of
about a hundred pixels a side is coded on the caller's thread alone.
Resizing, the layers' allocation and the writing of the codestream stay
on the caller's thread.

With the `unstable-measure` feature, `Report` says what the last encode
made: each layer's target and size.

# Examples

A texture under Second Life's preset, encoded on four threads to the
bytes one thread gives:

```rust
use pnj2k::encode::ScopedThreads;
use pnj2k::{EncodeParams, Encoder, ImageRef};

let pixels: Vec<u8> = (0..256 * 256 * 4).map(|i| (i * 7 % 253) as u8).collect();
let image = ImageRef::new(&pixels, 256, 256, 256 * 4, 4);
let mut encoder = Encoder::new(EncodeParams::second_life());
let threads = ScopedThreads::new(4);
let bytes = encoder.parallel_in(&threads).encode(&image)?;
assert_eq!(bytes, encoder.encode(&image)?);
# Ok::<(), pnj2k::Error>(())
```

Twelve-bit samples as HT code-blocks, in four tiles and two quality
layers:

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
let bytes = Encoder::new(params).encode(&image)?;

let cs = Codestream::parse(&bytes, Mode::Strict)?;
assert_eq!((cs.info().tiles, cs.info().layers), (4, 2));
# Ok::<(), pnj2k::Error>(())
```
