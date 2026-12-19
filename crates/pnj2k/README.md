# pnj2k

**A JPEG 2000 and HTJ2K decoder and encoder for Rust.** It reads and
writes `.jp2`, `.j2k`, `.j2c` and `.jph` images, at full size or reduced,
from whole files or from files that are still downloading.

This is the guide to the `pnj2k` crate. It is a set of recipes: start
with [Your first decode](#your-first-decode), then pick what you need.
The [API reference](https://docs.rs/pnj2k) describes every type and
function in full.

> **Beta.** Version 0.3.0 is a beta: the API may change in 0.4.

**Getting started**

- [Installing](#installing)
- [Your first decode](#your-first-decode)
- [Your first encode](#your-first-encode)

**Decoding**

- [Read an image's size without decoding it](#read-an-images-size-without-decoding-it)
- [Decode a thumbnail](#decode-a-thumbnail)
- [Decode part of an image](#decode-part-of-an-image)
- [Show an image while it downloads](#show-an-image-while-it-downloads)
- [Decode into your own buffer](#decode-into-your-own-buffer)
- [Decode unusual components](#decode-unusual-components)
- [Get the colours right](#get-the-colours-right)
- [Decode files you do not trust](#decode-files-you-do-not-trust)

**Encoding**

- [Encode losslessly](#encode-losslessly)
- [Encode to a size or a quality](#encode-to-a-size-or-a-quality)
- [Encode textures for streaming](#encode-textures-for-streaming)
- [Write HTJ2K, or convert to it](#write-htj2k-or-convert-to-it)
- [Set everything else](#set-everything-else)

**Going further**

- [Handle errors and warnings](#handle-errors-and-warnings)
- [Use threads](#use-threads)
- [Make it fast](#make-it-fast)
- [Find your way around](#find-your-way-around)

## Installing

```toml
[dependencies]
pnj2k = "0.3"
```

You need Rust 1.89 or later. The crate has no C dependencies, and you do
not need to choose any features to begin. The
[optional ones](#optional-features) are listed at the end.

New to JPEG 2000? [JPEG 2000 in five minutes](../../README.md#jpeg-2000-in-five-minutes)
explains the ideas this guide builds on, and the
[glossary](../../docs/glossary.md) has every term.

## Your first decode

Decoding takes two steps. **Parse** the file, which reads its headers.
Then **decode** it, which gives you pixels.

```rust,no_run
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("photo.jp2")?;

    let codestream = Codestream::parse(&data, Mode::Lenient)?;
    let image = Decoder::new().decode(&codestream, &data, &DecodeRequest::new())?;

    println!("{}x{}, {:?}", image.width(), image.height(), image.format());
    if let Some(pixels) = image.as_u8() {
        // Interleaved rows, top to bottom, with no gaps between them.
        println!("the first pixel's first channel is {}", pixels[0]);
    }
    Ok(())
}
```

Three things are worth knowing:

- **You pass `data` twice.** A `Codestream` remembers where things are in
  the file, but does not keep a copy of it.
- **You can decode again.** Parse once, then decode at other sizes or in
  other formats without reading the headers again. Keep the `Decoder`
  too: it reuses its memory.
- **The pixel format follows the file.** You get grey, grey and alpha,
  RGB or RGBA, with 8 bits a channel, or 16 where the file is deeper.
  `as_u8` returns `None` for 16-bit pixels; use `as_u16` for those. To
  choose a format yourself, call `DecodeRequest::format`.

`Mode::Lenient` is the right choice for most programs. It decodes what it
can of a damaged file, and [tells you about it](#handle-errors-and-warnings).

## Your first encode

Describe your pixels with an `ImageRef`, choose your parameters, and
encode:

```rust
use pnj2k::{EncodeParams, Encoder, ImageRef};

fn main() -> Result<(), pnj2k::Error> {
    let (width, height) = (64u32, 64u32);
    let rgb = vec![200u8; (width * height * 3) as usize];

    // The pixels, the width, the height, the bytes in a row, the channels.
    let source = ImageRef::new(&rgb, width, height, width as usize * 3, 3);

    let params = EncodeParams::builder().reversible(true).build()?;
    let bytes: Vec<u8> = Encoder::new(params).encode(&source)?;

    println!("{} bytes of pixels became {}", rgb.len(), bytes.len());
    Ok(())
}
```

`reversible(true)` means lossless. The result is a raw codestream
(`.j2c`). To write a `.jp2` file instead, add `.jp2(Jp2::new())` to the
builder; `Jp2` is in `pnj2k::jp2`.

## Read an image's size without decoding it

`probe` reads only the main header, and allocates nothing:

```rust,no_run
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("photo.jp2")?;
    let info = pnj2k::probe(&data)?;
    println!("{}x{}, {} components", info.width, info.height, info.components);
    Ok(())
}
```

The start of the file is enough, so you can probe a file that is still
arriving.

## Decode a thumbnail

A JPEG 2000 image holds smaller versions of itself. `reduce(n)` halves the
width and the height `n` times, and skips the work for the detail you did
not ask for. So a thumbnail is much faster to decode than the full image:

```rust,no_run
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("photo.jp2")?;
    let codestream = Codestream::parse(&data, Mode::Lenient)?;

    // An eighth of the width and height, or as near as the file allows.
    let reduce = codestream.min_levels().min(3);
    let request = DecodeRequest::new().reduce(reduce);
    let thumbnail = Decoder::new().decode(&codestream, &data, &request)?;

    println!("{}x{}", thumbnail.width(), thumbnail.height());
    Ok(())
}
```

How far you can go depends on how the file was encoded. Five levels are
usual. `min_levels` gives the most you can discard, and asking for more is
an error.

## Decode part of an image

`region(x, y, width, height)` decodes one rectangle. Its coordinates are
pixels of the image *as decoded*, so after any `reduce`:

```rust
use pnj2k::DecodeRequest;

// 512 by 512 pixels of the half-size image.
let request = DecodeRequest::new().reduce(1).region(1024, 768, 512, 512);
```

Two more options narrow a decode. `components(0..1)` decodes only the
components you name, and `layers(n)` only the first `n` quality layers.

## Show an image while it downloads

In lenient mode, a file decodes as soon as its main header has arrived.
Parse what you have, and call `extend` as more comes in:

```rust
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), pnj2k::Error> {
    // Make a file to pretend to download.
    let pixels: Vec<u8> = (0..128 * 128).map(|i| (i * 7 % 251) as u8).collect();
    let file = Encoder::new(EncodeParams::second_life())
        .encode(&ImageRef::new(&pixels, 128, 128, 128, 1))?;

    let mut decoder = Decoder::new();
    let request = DecodeRequest::new();

    // The first part of the file has arrived.
    let mut arrived = &file[..file.len() / 2];
    let mut codestream = Codestream::parse(arrived, Mode::Lenient)?;
    let preview = decoder.decode(&codestream, arrived, &request)?;
    assert!(!preview.reach().is_complete());

    // Now the rest has. `extend` carries on from where it stopped.
    arrived = &file;
    codestream.extend(arrived)?;
    let full = decoder.decode(&codestream, arrived, &request)?;
    assert!(full.reach().is_complete());
    Ok(())
}
```

- **Too early?** Until the main header is whole, `parse` returns
  `Error::Truncated`. Wait for more bytes and try again.
- **Pass everything each time.** `extend` and `decode` take the file from
  its start, not only the new bytes.
- **Is it worth decoding yet?** An image's `reach()` says how many quality
  layers had arrived for each resolution. `Codestream::reach` tells you
  the same without decoding.

To try it on a file of your own:
`cargo run --release --example prefix -- image.j2c`.

## Decode into your own buffer

To write pixels straight into a texture or a frame buffer, ask for the
shape first, then use `decode_into`:

```rust
use pnj2k::decode::ImageMut;
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 64 * 64];
    let file = Encoder::new(EncodeParams::new()).encode(&ImageRef::new(&grey, 64, 64, 64, 1))?;

    let codestream = Codestream::parse(&file, Mode::Lenient)?;
    let request = DecodeRequest::new().flip_rows(true); // bottom row first

    let shape = codestream.decoded_shape(&request)?;
    let stride = shape.width as usize * shape.format.channels();
    let mut buffer = vec![0u8; stride * shape.height as usize];

    let target = ImageMut::new(&mut buffer, shape.width, shape.height, stride);
    Decoder::new().decode_into(&codestream, &file, &request, target)?;
    Ok(())
}
```

The *stride* is the distance from one row to the next. Make it longer than
a row if your buffer needs padding. For 16-bit pixels, use
`ImageMut::new_u16`.

## Decode unusual components

Some images do not fit a pixel format: their components differ in size, or
are signed, or have more than 16 bits. `decode_planes` gives you each
component as it is, with no scaling:

```rust
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 64 * 64];
    let file = Encoder::new(EncodeParams::new()).encode(&ImageRef::new(&grey, 64, 64, 64, 1))?;
    let codestream = Codestream::parse(&file, Mode::Lenient)?;

    let planes = Decoder::new().decode_planes(&codestream, &file, &DecodeRequest::new())?;
    for plane in planes.planes() {
        println!("{}x{}, {} bits", plane.width(), plane.height(), plane.precision());
    }
    Ok(())
}
```

If the components differ only in size, as they do in a 4:2:0 photograph,
you can ask for ordinary pixels instead with `DecodeRequest::upsample`.

## Get the colours right

By default you get the channels as the file holds them. A JP2 file's
palette and channel order are applied, but its colour space is not
converted. If your files are already sRGB or greyscale, there is nothing
to do.

| Call on the request | What it does |
|---|---|
| `srgb(true)` | Converts a JP2 file's colours to sRGB, and brings subsampled components to full size. |
| `upsample(true)` | Brings subsampled components to full size, and nothing else. |
| `interpolate(true)` | Makes either of those smooth, rather than repeating samples. |

`srgb` returns `Error::Unsupported` for a colour space it cannot convert.
You can then decode again without it. To read the colour space, the
palette or the resolution yourself, see `Codestream::jp2_header`.

## Decode files you do not trust

No input should make pnj2k panic, and the crate forbids `unsafe` code. But
a tiny file can still *claim* to be an enormous image. `Limits` caps the
memory a file can ask for. The defaults accept images of up to 65,535
samples a side, and up to 1 GiB of samples. If you know your images are
smaller, say so:

```rust
use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Limits, Mode};

fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 8 * 8];
    let file = Encoder::new(EncodeParams::new()).encode(&ImageRef::new(&grey, 8, 8, 8, 1))?;

    let limits = Limits::default()
        .max_width(4096)
        .max_height(4096)
        .max_components(5);
    let codestream = Codestream::parse_with_limits(&file, Mode::Lenient, limits)?;
    assert_eq!(codestream.info().width, 8);
    Ok(())
}
```

Every decode of that codestream keeps the limits. A file that exceeds one
fails with `Error::LimitExceeded`, before the memory is allocated.

**Limit the time too.** A small hostile file can take as long to decode as
a real image of the size it claims: minutes, at the default limits. Lower
`max_area` to bound that, or pass a flag to `DecodeRequest::cancel` and
raise it from another thread when you have waited long enough.

[docs/behaviour.md](../../docs/behaviour.md#limits) describes every limit.

## Encode losslessly

Call `reversible(true)`, as in [Your first encode](#your-first-encode).
You can still include a preview for streaming, by asking for a small
quality layer before the one that holds everything:

```rust
use pnj2k::encode::Layer;
use pnj2k::EncodeParams;

fn main() -> Result<(), pnj2k::Error> {
    let params = EncodeParams::builder()
        .reversible(true)
        .layers(&[Layer::Bytes(3000), Layer::All])
        .build()?;
    Ok(())
}
```

End with `Layer::All`. Without it, the file stops short of lossless.

## Encode to a size or a quality

Leave out `reversible` and the encode is lossy. Each entry in `layers`
says where one quality layer ends:

| Target | The layer ends... |
|---|---|
| `Layer::Bytes(n)` | at about `n` bytes from the start of the file |
| `Layer::Psnr(db)` | at about this PSNR, in decibels. 40 is a reasonable start. |
| `Layer::Slope(s)` | where another byte would remove less than this much error |
| `Layer::All` | when there is nothing left to add |

For a single target, pass one layer: `.layers(&[Layer::Psnr(40.0)])`. If
you set no layers, you get one that holds everything, which is far larger
than most uses need.

Byte targets include the headers, so a very small target can be exceeded.
They do not include a JP2 file's boxes.

## Encode textures for streaming

A streaming client fetches a little, shows it, and fetches more. Put a
layer at each size it asks for:

```rust
use pnj2k::encode::Layer;
use pnj2k::EncodeParams;

fn main() -> Result<(), pnj2k::Error> {
    let params = EncodeParams::builder()
        .layers(&[Layer::Bytes(600), Layer::Bytes(2000), Layer::Psnr(40.0)])
        .build()?;
    Ok(())
}
```

**Second Life and OpenSim.** `EncodeParams::second_life()` is a ready-made
preset, the upload profile that every Second Life viewer decodes. Its
layers end at 600 bytes, at 2000 bytes, then at four times more each, up
to an eighth of the raw image.

```rust
use pnj2k::encode::Content;
use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), pnj2k::Error> {
    let rgba: Vec<u8> = (0..64 * 64)
        .flat_map(|i| [(i % 64 * 4) as u8, 90, 40, 255])
        .collect();
    let image = ImageRef::new(&rgba, 64, 64, 64 * 4, 4);

    let params = EncodeParams::second_life()
        .into_builder()
        .content(Content::Colour)
        .comment("uploaded")
        .build()?;
    let bytes = Encoder::new(params).encode(&image)?;

    // The preset drops an alpha channel that is 255 everywhere.
    let codestream = Codestream::parse(&bytes, Mode::Strict)?;
    assert_eq!(codestream.info().components, 3);
    Ok(())
}
```

Tell the encoder what a texture holds with `Content`. It matters for
quality:

| `Content` | For |
|---|---|
| `Colour` (the default) | Base colour, emissive, ordinary images |
| `Data` | Masks, and values packed into channels, such as metallic and roughness |
| `Normal` | Normal maps |

The preset favours detail as seen close up, and fills every layer to its
target. To change how it spends bytes, look up `weighting`,
`weighting_strength`, `alpha_weight` and `quality_cap` in
[`EncodeParamsBuilder`]. To shrink an image as you encode it, use
`resize`, which averages colour in linear light.

## Write HTJ2K, or convert to it

HTJ2K files are slightly larger, and several times as fast to decode. To
encode one, choose its block coder with `.block_style(BlockStyle::HT)`.

If you already have a JPEG 2000 file, convert it without losing anything.
A *transcode* never decodes to pixels, so it is fast, and the samples stay
the same:

```rust
use pnj2k::transcode::{TranscodeParams, Transcoder};
use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 64 * 64];
    let part1 = Encoder::new(EncodeParams::new()).encode(&ImageRef::new(&grey, 64, 64, 64, 1))?;

    let codestream = Codestream::parse(&part1, Mode::Lenient)?;
    let htj2k = Transcoder::new(TranscodeParams::new()).transcode(&codestream, &part1)?;
    println!("{} bytes became {}", part1.len(), htj2k.len());
    Ok(())
}
```

By default the output has one quality layer. `TranscodeParams::layers` can
keep the input's. The [`transcode`] module's page explains the choices.

## Set everything else

`EncodeParams::builder()` starts from sensible defaults: one tile, five
resolution levels, lossy, one quality layer. It can set every parameter
that Part 1 gives an encoder:

| To set | Use |
|---|---|
| Tiles, and how they are split into parts | `tiles`, `tile_parts` |
| The order of the data | `progression`, `progression_changes` |
| Resolution levels, code-blocks, precincts | `levels`, `code_blocks`, `block_style`, `precincts` |
| Quantisation | `quantisation` |
| One component unlike the rest | `component`, with `ComponentParams` |
| A region that arrives first | `roi`, with `Roi` |
| Optional markers, and a declared profile | `markers`, `profile` |
| A JP2 file, and its colour space or palette | `jp2`, with `Jp2` |

`build` checks each parameter against its range. The encode then checks
them against the image. Both return `Error::InvalidParameter`, whose
message names the parameter and the limit.

For 16-bit pixels use `Encoder::encode16`. For separate planes, each with
its own size and depth, use `Encoder::encode_components`.

## Handle errors and warnings

An **error** means there is no image. These are the ones worth handling
on their own:

| Error | What to do |
|---|---|
| `Truncated` | The main header has not arrived yet. Wait for more data. |
| `NotJpeg2000` | It is another kind of file. |
| `Unsupported` | The file needs something pnj2k does not do. The message says what. |
| `LimitExceeded` | The file is larger than your [limits](#decode-files-you-do-not-trust). Raise them if you trust it. |
| `InvalidRequest` | The request does not suit this image, such as more levels than it has. |
| `DataMismatch` | You passed data other than what was parsed. |

A **warning** means there is an image, but something had to be worked
around. Every result has `warnings()`:

```rust,no_run
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read("photo.jp2")?;
    let codestream = Codestream::parse(&data, Mode::Lenient)?;
    let image = Decoder::new().decode(&codestream, &data, &DecodeRequest::new())?;
    for warning in image.warnings() {
        eprintln!("photo.jp2: {warning}");
    }
    Ok(())
}
```

A file that was cut short gives `Warning::Truncated`.

**Strict mode.** `Mode::Strict` turns each of those warnings into an error.
Use it to check files, such as your own encoder's output. Use lenient mode
to show files to people. [docs/behaviour.md](../../docs/behaviour.md) says
what each mode does in every case.

## Use threads

**Many images?** Give each thread a `Decoder` or an `Encoder` of its own.
This is the fastest way to get through a lot of work. A parsed
`Codestream` can be shared between threads.

**One large image?** Spread a single decode over several threads:

```rust
use pnj2k::decode::ScopedThreads;
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> Result<(), pnj2k::Error> {
    let grey = vec![128u8; 256 * 256];
    let image = ImageRef::new(&grey, 256, 256, 256, 1);
    let threads = ScopedThreads::new(4);

    // An encode takes threads through `on`.
    let file = Encoder::new(EncodeParams::new()).on(&threads).encode(&image)?;

    // A decode takes them in its request.
    let codestream = Codestream::parse(&file, Mode::Lenient)?;
    let request = DecodeRequest::new().executor(&threads);
    let decoded = Decoder::new().decode(&codestream, &file, &request)?;
    assert_eq!(decoded.width(), 256);
    Ok(())
}
```

`ScopedThreads` starts its threads for each call. If you use [rayon], turn
on the `parallel` feature and pass a `rayon::ThreadPool` in its place.

The result is the same on any number of threads, byte for byte. pnj2k
starts no threads that you did not ask for, and leaves small images on
the thread that called it. `Transcoder::on` works as `Encoder::on` does.

To use a thread pool of your own, or to keep work within one cache group
of a large processor, implement the `Executor` trait. Its
[reference page][`Executor`] explains how.

## Make it fast

- **Build with optimisations.** A debug build is many times slower. Use
  `cargo run --release`.
- **Keep your `Decoder`.** It reuses its memory from one image to the
  next.
- **Ask for less.** `reduce`, `region` and `components` skip work that you
  do not need.
- **Write straight into your buffer.** For ordinary 8-bit images,
  `decode_into` puts each row where you want it. Decoding the same image
  again that way allocates nothing in most cases.
- **Leave the wavelet alone.** Lossy 8-bit images use fast 16-bit
  arithmetic where its rounding does not show, and floating point where it
  would. `fixed_point(false)` asks for floating point throughout, which is
  slower.

The crate uses the best vector instructions your CPU has, and finds them
when it runs, so you need no special compiler flags.
[docs/performance.md](../../docs/performance.md) has measurements.

## Find your way around

| Module | What it holds |
|---|---|
| crate root | Where every decode and encode begins: `Codestream`, `Decoder`, `DecodeRequest`, `Encoder`, `EncodeParams`, `ImageRef`, `Error`, `Warning`, `Mode`, `Limits` |
| [`decode`] | What a decode returns: images, planes, reach |
| [`encode`] | What the encoder's parameters take |
| [`transcode`] | Converting Part 1 to HTJ2K |
| [`jp2`] | The metadata of JP2 and JPH files |

### Optional features

| Feature | What it adds |
|---|---|
| `parallel` | Lets a rayon thread pool run a decode, an encode or a transcode |
| `markers` | `Codestream::markers`, which lists a file's markers, for tools that describe codestreams |
| `unstable-measure` | Measurement hooks for this repository's own tools. Not covered by semantic versioning. |

### Examples

The [`examples`] folder holds four small programs:

```sh
cargo run --example probe -- image.j2c
cargo run --release --example decode -- image.j2c out.ppm [reduce]
cargo run --release --example prefix -- image.j2c [steps]
cargo run --release --example encode -- image.ppm out.j2c [lossless]
```

To convert files without writing any code, use the
[`pnj2k` command-line tool](../pnj2k-cli/README.md).

### More documents

- [What pnj2k supports](../../docs/support.md), and its limits
- [Truncated, damaged and hostile input](../../docs/behaviour.md)
- [How the codec works inside](../../docs/architecture.md)
- [How to report a security bug](../../SECURITY.md)

## Minimum supported Rust version

Rust 1.89. It is raised only for a feature the code needs, and only in a
minor release.

## Licence

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

[`decode`]: https://docs.rs/pnj2k/latest/pnj2k/decode/
[`encode`]: https://docs.rs/pnj2k/latest/pnj2k/encode/
[`transcode`]: https://docs.rs/pnj2k/latest/pnj2k/transcode/
[`jp2`]: https://docs.rs/pnj2k/latest/pnj2k/jp2/
[`Executor`]: https://docs.rs/pnj2k/latest/pnj2k/decode/trait.Executor.html
[`EncodeParamsBuilder`]: https://docs.rs/pnj2k/latest/pnj2k/encode/struct.EncodeParamsBuilder.html
[`examples`]: examples
[rayon]: https://crates.io/crates/rayon
