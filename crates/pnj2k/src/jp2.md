JP2 and JPH file metadata, as a parse reads it and an encode writes it.

A JP2 file (T.800 Annex I) holds a codestream in a box, after a header
box that says what the codestream's components mean: their colour space,
a palette they index, which channels are colour and which opacity, and
the resolution the image was captured at or is to be shown at. A JPH
file (T.814 Annex D) is the same around an HTJ2K codestream.

- Reading: [`Codestream::jp2_header`](crate::Codestream::jp2_header)
  gives the [`Jp2Header`] of a parsed file, and `None` for a raw
  codestream. A decode into pixels applies the palette and the channel
  definitions, and the colour specification where
  [`DecodeRequest::srgb`](crate::DecodeRequest::srgb) asks.
  [`Decoder::decode_planes`](crate::Decoder::decode_planes) gives the
  components as the codestream has them, for a caller that applies the
  header itself.
- Writing: [`EncodeParamsBuilder::jp2`](crate::encode::EncodeParamsBuilder::jp2)
  takes a [`Jp2`] and has the encode write a file around its codestream:
  a JPH file where the code-blocks are HT ones, a JP2 file otherwise.

Both describe the boxes in the same types, so that a written header
reads back as the one asked for: [`Colour`], a colour specification;
[`Palette`], with the [`ComponentMapping`] entries that say which
channels index it; [`ChannelDefinition`], what each channel is; and
[`Resolution`].

# Examples

A greyscale JP2 file that says it was captured at 300 dots per inch:

```rust
use pnj2k::jp2::{Colour, Jp2, Resolution};
use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode};

let grey = vec![128u8; 16 * 16];
// 300 dots per inch are 11,811 grid points per metre.
let resolution = Resolution::new((11_811, 1, 0), (11_811, 1, 0));
let jp2 = Jp2::new().colour(Colour::GREYSCALE).capture_resolution(resolution);
let params = EncodeParams::builder().jp2(jp2).build()?;
let bytes = Encoder::new(params).encode(&ImageRef::new(&grey, 16, 16, 16, 1))?;

let cs = Codestream::parse(&bytes, Mode::Strict)?;
let header = cs.jp2_header().expect("the encode wrote a JP2 file");
assert_eq!(header.colour, [Colour::GREYSCALE]);
assert_eq!(header.capture_resolution.and_then(|r| r.vertical()), Some(11_811.0));
# Ok::<(), pnj2k::Error>(())
```
