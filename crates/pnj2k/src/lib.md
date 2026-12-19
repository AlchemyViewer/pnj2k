A JPEG 2000 and HTJ2K decoder and encoder.

It reads and writes `.jp2`, `.j2k`, `.j2c` and `.jph` images, at full size
or reduced, from whole files or from files that are still downloading.

```rust,no_run
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

let data = std::fs::read("photo.jp2")?;
let codestream = Codestream::parse(&data, Mode::Lenient)?;
let image = Decoder::new().decode(&codestream, &data, &DecodeRequest::new())?;
println!("{}x{}, {:?}", image.width(), image.height(), image.format());
# Ok::<(), Box<dyn std::error::Error>>(())
```

**New here?** The [guide] has a recipe for each common task. These pages
are the reference. The [glossary] explains JPEG 2000's terms.

**Beta.** Version 0.3.0 is a beta: the API may change in 0.4.

# What do you want to do?

| Task | Start with |
|---|---|
| Decode to pixels | [`Codestream::parse`], then [`Decoder::decode`] |
| Read the size and format only | [`probe`] |
| Decode a thumbnail | [`DecodeRequest::reduce`] |
| Decode one rectangle | [`DecodeRequest::region`] |
| Decode into my own buffer | [`Decoder::decode_into`] |
| Get each component as it is | [`Decoder::decode_planes`] |
| Convert colours to sRGB | [`DecodeRequest::srgb`] |
| Decode while a file downloads | [`Codestream::extend`], [`Codestream::reach`] |
| Limit what a file can cost me | [`Limits`], [`DecodeRequest::cancel`] |
| Encode pixels | [`EncodeParams::builder`], then [`Encoder::encode`] |
| Encode 16-bit pixels, or planes | [`Encoder::encode16`], [`Encoder::encode_components`] |
| Convert a file to HTJ2K | [`transcode::Transcoder`] |
| Read or write JP2 metadata | [`jp2`] |
| Use several threads | [`DecodeRequest::executor`], [`Encoder::on`] |

The types that every decode and encode begins with are here, in the crate
root. The rest are in four modules: [`decode`] for what a decode returns,
[`encode`] for what the encoder's parameters take, [`transcode`], and
[`jp2`].

# Decoding

Decoding has two steps:

1. **Parse.** [`Codestream::parse`] reads the headers, and records where
   everything is. It does not keep the data, so you pass the data again to
   each decode.
2. **Decode.** A [`Decoder`] turns a parsed codestream into pixels, as the
   [`DecodeRequest`] asks. You can decode one codestream many times, at
   different sizes and in different formats.

```rust
# let grey = vec![128u8; 8 * 8];
# let data = pnj2k::Encoder::new(pnj2k::EncodeParams::new())
#     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
use pnj2k::decode::PixelFormat;
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

// `data` holds an 8x8 grey image.
let codestream = Codestream::parse(&data, Mode::Lenient)?;
let mut decoder = Decoder::new();

// Half the width and the height, as 8-bit grey.
let request = DecodeRequest::new().reduce(1).format(PixelFormat::Gray8);
let image = decoder.decode(&codestream, &data, &request)?;
assert_eq!((image.width(), image.height()), (4, 4));
assert_eq!(image.as_u8(), Some(&[128u8; 16][..]));
# Ok::<(), pnj2k::Error>(())
```

Keep a [`Decoder`] and use it again: it reuses its memory.

# Decoding a file that is still arriving

In lenient mode, the start of a file decodes as soon as it holds the whole
main header. Before that, a parse gives [`Error::Truncated`].

```rust
# let grey = vec![128u8; 8 * 8];
# let file = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
#     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode, Warning};

// All but the last few bytes of `file` have arrived.
let arrived = &file[..file.len() - 6];
let mut codestream = Codestream::parse(arrived, Mode::Lenient)?;
let image = Decoder::new().decode(&codestream, arrived, &DecodeRequest::new())?;
assert!(image.warnings().contains(&Warning::Truncated));
assert!(!image.reach().is_complete());

// The rest has arrived. Pass the file from its start, not the new bytes.
codestream.extend(&file)?;
assert!(codestream.reach(&file)?.is_complete());
# Ok::<(), pnj2k::Error>(())
```

A [`Reach`](decode::Reach) says how many quality layers are complete at
each resolution. Every result carries one, and [`Codestream::reach`] gives
it without decoding.

# Encoding

Describe your pixels with an [`ImageRef`], choose [`EncodeParams`], and
give both to an [`Encoder`]:

```rust
use pnj2k::encode::Layer;
use pnj2k::{EncodeParams, Encoder, ImageRef};

let rgb = vec![200u8; 96 * 64 * 3];
// The pixels, the width, the height, the bytes in a row, the channels.
let image = ImageRef::new(&rgb, 96, 64, 96 * 3, 3);

// Lossless, with a preview in the first 3000 bytes.
let params = EncodeParams::builder()
    .reversible(true)
    .layers(&[Layer::Bytes(3000), Layer::All])
    .build()?;
let bytes = Encoder::new(params).encode(&image)?;
# assert!(!bytes.is_empty());
# Ok::<(), pnj2k::Error>(())
```

There are two starting points:

- [`EncodeParams::builder`] begins with Part 1's usual parameters: lossy,
  one tile, five resolution levels, one quality layer of everything.
- [`EncodeParams::second_life`] is a preset for streamed textures, the
  upload profile that Second Life viewers decode.

The [`encode`] module lists what else the builder can set.

# Errors, warnings and modes

An [`Error`] means there is no image. A [`Warning`] means there is one,
but the file had a problem that was worked around. The [`Mode`] decides
which you get:

| Mode | When a file is cut short or damaged |
|---|---|
| [`Mode::Lenient`], the default | Works around it where it can, and reports a warning. Use it to show files to people. |
| [`Mode::Strict`] | Fails with [`Error::Strict`] at the first problem. Use it to check files. |

[Truncated, damaged and hostile input][behaviour] describes both in full.

# Files you do not trust

No input should cause a panic, and the crate forbids `unsafe` code. A
small file can still claim to be an enormous image, so [`Limits`] caps the
memory it can ask for. Set your own with
[`Codestream::parse_with_limits`]:

```rust
# let grey = vec![128u8; 8 * 8];
# let data = pnj2k::Encoder::new(pnj2k::EncodeParams::new())
#     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
use pnj2k::{Codestream, Limits, Mode};

let limits = Limits::default().max_width(4096).max_height(4096);
let codestream = Codestream::parse_with_limits(&data, Mode::Lenient, limits)?;
# assert_eq!(codestream.info().width, 8);
# Ok::<(), pnj2k::Error>(())
```

Decoding time grows with the size a file claims, even where the file holds
little data. To bound the time too, lower [`Limits::max_area`], or stop a
slow decode with [`DecodeRequest::cancel`].

# Threads

| Type | Between threads |
|---|---|
| [`Codestream`] | `Send` and `Sync`. Many threads can decode from one at once. |
| [`Decoder`], [`Encoder`], [`Transcoder`](transcode::Transcoder) | `Send`, for one thread at a time. Make one for each thread. |
| Requests, parameters, results, errors and warnings | `Send` and `Sync`. |

For many images, use a decoder on each thread. For one large image, spread
a single decode over several threads with [`DecodeRequest::executor`]:

```rust
# let grey = vec![128u8; 256 * 256];
# let data = pnj2k::Encoder::new(pnj2k::EncodeParams::new())
#     .encode(&pnj2k::ImageRef::new(&grey, 256, 256, 256, 1))?;
use pnj2k::decode::ScopedThreads;
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

let codestream = Codestream::parse(&data, Mode::Lenient)?;
let threads = ScopedThreads::new(4);
let request = DecodeRequest::new().executor(&threads);
let image = Decoder::new().decode(&codestream, &data, &request)?;
# assert_eq!(image.width(), 256);
# Ok::<(), pnj2k::Error>(())
```

The result is the same on any number of threads. The crate starts none
that you did not ask for.

# Features

| Feature | What it adds |
|---|---|
| `parallel` | Implements [`Executor`](decode::Executor) for rayon thread pools, so that one can run a decode, an encode or a transcode. |
| `markers` | `Codestream::markers`, which lists a file's markers, for tools that describe codestreams. |
| `unstable-measure` | Measurement hooks for this repository's own tools. It is outside semantic versioning. |

# What is supported

The crate reads and writes JPEG 2000 Part 1 (ISO/IEC 15444-1, ITU-T
T.800) and HTJ2K (ISO/IEC 15444-15, ITU-T T.814). Anything else, such as
Part 2, fails with [`Error::Unsupported`], whose message names what the
file needs. [What pnj2k supports][support] has the full list, with the
limits.

The minimum supported Rust version is 1.89. It is raised only for a
feature the code needs, and only in a minor release.

[guide]: https://github.com/AlchemyViewer/pnj2k/blob/main/crates/pnj2k/README.md
[glossary]: https://github.com/AlchemyViewer/pnj2k/blob/main/docs/glossary.md
[behaviour]: https://github.com/AlchemyViewer/pnj2k/blob/main/docs/behaviour.md
[support]: https://github.com/AlchemyViewer/pnj2k/blob/main/docs/support.md
