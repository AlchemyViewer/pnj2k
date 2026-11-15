The parameters an encode takes, and its images beyond 8-bit pixels.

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
- How bytes are spent: a [`Layer`] target for each quality layer, which
  together make the [`Layers`] of an encode; their [`TileAllocation`]
  among tiles; and the [`Weighting`] of error among subbands.
- What the image is: [`Content`], which decides how colour, packed data
  and normal maps are treated.

The progression order is the crate root's
[`Progression`](crate::Progression), which a parse reports too, and a
JP2 file's metadata is [`jp2::Jp2`](crate::jp2::Jp2).

An encode takes interleaved 8-bit pixels as the crate root's
[`ImageRef`](crate::ImageRef). Its other images are here: [`ImageRef16`],
interleaved samples of up to 16 bits, for
[`Encoder::encode16`](crate::Encoder::encode16); and [`Components`],
planar [`ComponentRef`]s each of its own size, depth and signedness, for
[`Encoder::encode_components`](crate::Encoder::encode_components).
[`ComponentSamples`] is the slice a component's samples come in.

[`resize`] resamples pixels as an encode told to resize them
([`EncodeParamsBuilder::resize`]) does, for a caller that wants the
resized image itself.

With the `unstable-measure` feature, `Report` says what the last encode
made: each layer's target and size.

# Examples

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
let bytes = Encoder::new(params).encode16(&image)?;

let cs = Codestream::parse(&bytes, Mode::Strict)?;
assert_eq!((cs.info().tiles, cs.info().layers), (4, 2));
# Ok::<(), pnj2k::Error>(())
```
