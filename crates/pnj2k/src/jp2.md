The metadata of JP2 and JPH files: colour spaces, palettes, channels and
resolutions.

A raw codestream holds components, and says nothing of what they mean. A
JP2 file (T.800 Annex I) wraps one with a header that does. A JPH file
(T.814 Annex D) is the same, around an HTJ2K codestream.

| The header can say | Type |
|---|---|
| Which colour space the image is in | [`Colour`] |
| That components are indices into a palette | [`Palette`], with a [`ComponentMapping`] for each channel |
| Which channels are colour, and which are opacity | [`ChannelDefinition`] |
| The resolution it was captured at, or should be shown at | [`Resolution`] |

# Reading

[`Codestream::jp2_header`](crate::Codestream::jp2_header) gives a parsed
file's [`Jp2Header`], or `None` for a raw codestream.

You often do not need it. A decode to pixels applies the palette and the
channel definitions for you, and converts the colours if you ask with
[`DecodeRequest::srgb`](crate::DecodeRequest::srgb). Only
[`Decoder::decode_planes`](crate::Decoder::decode_planes) leaves the
header to you.

# Writing

Give a [`Jp2`] to
[`EncodeParamsBuilder::jp2`](crate::encode::EncodeParamsBuilder::jp2), and
the encode writes a file instead of a raw codestream: a JPH file if its
code-blocks are HT ones, and a JP2 file otherwise. What you write reads
back the same, in the same types.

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

let codestream = Codestream::parse(&bytes, Mode::Strict)?;
let header = codestream.jp2_header().expect("the encode wrote a JP2 file");
assert_eq!(header.colour, [Colour::GREYSCALE]);
assert_eq!(header.capture_resolution.and_then(|r| r.vertical()), Some(11_811.0));
# Ok::<(), pnj2k::Error>(())
```
