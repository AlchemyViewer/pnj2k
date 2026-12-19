# pnj2k for JavaScript

**Decode and encode JPEG 2000 images in the browser or Node.** This is the
pnj2k codec compiled to WebAssembly, with TypeScript types. It reads and
writes JPEG 2000 and HTJ2K images (`.jp2`, `.j2k`, `.j2c`, `.jph`).

```js
import init, { decode } from "pnj2k";

await init();
const bytes = new Uint8Array(await (await fetch("photo.jp2")).arrayBuffer());
const image = decode(bytes, { format: "rgba8" });
context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
```

- **Streaming.** Show an image from its first bytes, then sharpen it as the
  rest arrives.
- **Runs anywhere.** Browsers, workers, bundlers, Deno and Node.
- **The same results** as the native library, bit for bit.

New to JPEG 2000?
[JPEG 2000 in five minutes](../../README.md#jpeg-2000-in-five-minutes)
explains the ideas this page uses.

## Contents

- [Getting the package](#getting-the-package)
- [Loading](#loading)
- [Decoding](#decoding)
- [Streaming](#streaming)
- [Encoding](#encoding)
- [Transcoding](#transcoding)
- [Errors](#errors)
- [Memory](#memory)
- [Using workers](#using-workers)
- [Compared with the C API](#compared-with-the-c-api)
- [Licence](#licence)

## Getting the package

The package is not on npm yet, so you build it from the repository. You need a
Rust toolchain ([rustup.rs](https://rustup.rs)):

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <the version Cargo.lock holds> --locked
cargo xtask wasm            # writes target/wasm/pkg
```

Then add it to your project with `npm install path/to/target/wasm/pkg`. To run
its tests in Node, use `cargo xtask wasm --test`.

There are two modules in it. If your page only decodes, use the smaller one:

| Import from | What it holds | Size over brotli |
|---|---|---|
| `pnj2k` | Everything: decoder, encoder and transcoder | 597 KiB |
| `pnj2k/decode` | The decoder alone, with the same decoding API | 373 KiB |

Both need WebAssembly SIMD, which every current browser has, and Node 16.4 or
later.

## Loading

Call `init` once, before anything else. In a browser, in a worker or through a
bundler, it fetches the WebAssembly file that sits next to the module:

```js
import init, { decode } from "pnj2k";

await init();
```

In Node, give it the file's bytes:

```js
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { initSync, decode } from "pnj2k";

const wasm = createRequire(import.meta.url).resolve("pnj2k/pnj2k_bg.wasm");
initSync({ module: readFileSync(wasm) });
```

For the decode-only module, the file is `pnj2k/decode_bg.wasm`. `init` also
takes a URL or a `Response`, if you host the file somewhere else.

## Decoding

`decode` decodes a whole file in one call. At 8 bits a channel, the
result's `data` is a `Uint8ClampedArray`, which `ImageData` takes as it is.
At 16, it is a `Uint16Array`:

```js
const image = decode(bytes, { format: "rgba8" });
context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
```

To decode a thumbnail, discard some *resolution levels*. Each one halves the
width and the height, and makes the decode faster:

```js
const thumbnail = decode(bytes, { reduce: 3, format: "rgba8" });
```

`probe(bytes)` tells you an image's size, components, levels, layers and
coding style without decoding it.

Every option:

| Option | What it does |
|---|---|
| `reduce` | Resolution levels to discard. Each halves the image's sides, and a decode reads only the data those levels need. |
| `layers` | The most quality layers to decode. |
| `region` | `{ x, y, width, height }`: the only pixels to decode. |
| `components` | `{ first, count }`: the only components to decode. |
| `format` | `"gray8"`, `"grayAlpha8"`, `"rgb8"`, `"rgba8"`, or their 16-bit forms. The default comes from the components. |
| `flipRows`, `srgb`, `upsample`, `interpolate`, `fixedPoint` | Switches: the Rust crate's `DecodeRequest::flip_rows`, `srgb`, `upsample`, `interpolate` and `fixed_point`. |
| `strict`, `limits` | For the parse. Strict mode fails where lenient mode, the default, works around damage. `limits` bounds what a hostile file can make a decode allocate. |

The result also says:

- `warnings`: what lenient mode worked around, such as a file cut short;
- `reach`: how much of the codestream the data held. `reach.complete`,
  and `reach.layers[reduce]`, the quality layers wholly present for a
  decode that discards `reduce` levels.

### Planes

`decodePlanes` gives each component's samples as they are, without
scaling them to a pixel format: one plane a component, at its own size,
precision and signedness. It is for subsampled, signed and deep
components that no pixel format holds.

| Samples | Array | With `floatPlanes` (unrounded) |
|---|---|---|
| Up to 16 bits | `Int32Array` | `Float32Array` |
| 17 to 31 bits | `Int32Array` | `Float64Array` |
| Deeper than 31 bits | `BigInt64Array` | `Float64Array` |

```js
const { planes } = decodePlanes(bytes, { floatPlanes: true });
for (const plane of planes) console.log(plane.width, plane.height, plane.precision);
```

A `Decoder` decodes planes too, from a `Codestream`.

## Streaming

A `Codestream` holds a file's bytes as they arrive, and a `Decoder`
decodes whatever they hold:

1. `append` returns `true` once the main header has come whole.
2. Until a tile-part begins, a decode gives the image at its size, in
   mid-grey.
3. After that, a decode gives everything the data holds, sharper with
   each chunk.

```js
import { Codestream, Decoder } from "pnj2k";

const codestream = new Codestream();
const decoder = new Decoder();
for await (const chunk of response.body) {
  if (codestream.append(chunk)) {
    show(decoder.decode(codestream, { reduce: 2, format: "rgba8" }));
  }
}
```

**What a new chunk costs.** Each chunk is copied into the module once, and no
decode copies the file again. After new bytes arrive, the headers are read
again, and packets from where reading stopped. A tile is read again from its
start only if the new data changes its parameters, its tile-parts or its
packed packet headers.

**The next file.** `reset()` starts another file in the same codestream, and
reuses its memory. If the new file begins with the same main header, that is
reused too. A viewer can keep one `Codestream` and one `Decoder` for all its
textures.

**Asking about the file.**

- `layerEnds()` gives, for each quality layer, the length of the prefix
  that holds it and the layers before it.
- `info`, `components` (each one's precision, signedness and
  subsampling), `comments` (each one's registration, bytes and text),
  `registration` (CRG offsets) and `minLevels` say what the headers
  hold.
- `decodedShape(options)` gives the size and pixel format a decode with
  `options` would give, found without decoding.

## Encoding

`encode` takes interleaved samples, row after row, and returns the
codestream's bytes. The number of channels is the samples' length over
`width × height`:

```js
import { encode } from "pnj2k";

const pixels = context.getImageData(0, 0, width, height).data;
const texture = encode(pixels, width, height, { preset: "secondLife" });
const exact = encode(pixels, width, height, { lossless: true, ht: true });
```

The options set the coding, as the Rust crate's `EncodeParamsBuilder`
and the C API's parameters do:

| Options | What they set |
|---|---|
| `preset` | `"secondLife"`: Second Life's texture upload profile, rather than Part 1's usual defaults. |
| `lossless` | The reversible wavelet, so that the image decodes exactly. |
| `ht`, `htSets` | HTJ2K's block coder, and how its passes go over layers. |
| `rate` or `layers` | The quality layers: `rate` takes the Second Life layer schedule; `layers` takes byte, slope or PSNR targets. |
| `levels`, `codeBlocks`, `blockStyle`, `precincts`, `quantisation`, `colourTransform`, `componentParams` | The coding style, and with `componentParams` a component's own. |
| `progression` or `progressionChanges`, `tiles`, `tileParts`, `tileAllocation`, `markers`, `packetLengths`, `profile` | The codestream's layout. |
| `content`, `weighting`, `weightingStrength`, `alphaWeight`, `qualityCap`, `roi` | How passes are chosen. `roi` is a region of interest of rectangles or a mask. |
| `resize`, `flipRows`, `dropOpaqueAlpha`, `fillTransparent`, `precision` | The image. `precision` is for a `Uint16Array`'s samples. |
| `comments`, `registration`, `jp2` | Comments (text or binary), registration offsets, and a JP2 file rather than a raw codestream, with a header of a colour space or an ICC profile, a palette, channel definitions and resolutions. |

An `Encoder` encodes as `encode` does, and keeps its memory from one
encode to the next.

**Separate components.** `encodeComponents` encodes an image of
separate components, each at its own size, precision, signedness and
subsampling: 4:2:0 YCbCr, say, or signed or deep samples. Each
component's samples are a `Uint8Array`, `Uint16Array`, `Int32Array` or
`BigInt64Array`:

```js
const bytes = encodeComponents({
  width, height,
  components: [
    { data: luma, width, height },
    { data: cb, width: width / 2, height: height / 2, dx: 2, dy: 2 },
    { data: cr, width: width / 2, height: height / 2, dx: 2, dy: 2 },
  ],
}, { lossless: true });
```

**Resizing.** `resize` resizes 8-bit pixels as an encode asked to resize
does: colour averaged in linear light, a normal map's vectors
renormalised, data averaged as it is.

## Transcoding

`transcode` rewrites a Part 1 codestream as an HTJ2K one, and a JP2 file
as a JPH file, without decoding it to pixels. The output decodes at full
quality to the samples the input decodes to:

```js
const { data, report } = transcode(bytes, { layers: "kept" });
```

| `layers` | Output |
|---|---|
| `"one"`, the default | One layer. |
| `"kept"` | The input's layers, with one HT set a code-block. |
| `"exact"` | The input's layers, each decoding to what the input's does. |

- `magnitudeBound` holds the HT magnitudes to MAGB's bound, for a
  decoder that claims one.
- The report says how many layers the input held whole and how many
  were written, the passes the bound dropped, and what a lenient
  transcode repaired.
- A lenient transcode succeeds wherever a lenient decode does.

A `Transcoder` transcodes the data a `Codestream` holds, and keeps its
memory from one transcode to the next. A prefix gives the layers it
holds whole.

## Errors

A parse, decode, encode or transcode that fails throws an `Error` named
`Pnj2kError`. Its `code` says why: `"notJpeg2000"`, `"truncated"`,
`"invalid"`, `"unsupported"`, `"limitExceeded"`, `"invalidRequest"`,
`"invalidParameter"`, `"outOfMemory"` or `"strict"`. A strict mode
failure's `warning` says what it refused.

Options are checked before anything is decoded or encoded:

| Problem | Throws |
|---|---|
| An option of the wrong type | `TypeError` |
| An option out of range | `RangeError` |
| An unknown option | an error too, so a misspelt option never goes unnoticed |

A panic in the module, a bug in pnj2k, throws a
`WebAssembly.RuntimeError` and logs its message to the console. The
module may be left in a broken state, so load it again after one.

## Memory

`Codestream`, `Decoder`, `Encoder` and `Transcoder` hold memory inside
the module.

- `free()` releases it, as does leaving a `using` declaration's scope.
- Otherwise the garbage collector releases it some time after the object
  becomes unreachable.

Every other result, decoded pixels included, is an ordinary JavaScript
object that owns its own memory.

The full API, with every option and field documented, is in
`pnj2k.d.ts`.

## Using workers

The module runs on one thread, and a decode runs to its end before anything
else on that thread does. To keep a page responsive, or to decode several
images at once, use web workers. Load the module in each, with a `Decoder` and
a `Codestream` of its own.

## Compared with the C API

The package does what the C API does, except for what has no meaning in
JavaScript or on one thread:

- **No thread pools and no cancellation.** [Use workers](#using-workers)
  instead.
- **No allocators.** Memory is the module's own, and its results are
  JavaScript's.
- **Errors are thrown**, rather than returned as statuses.

## Licence

MIT OR Apache-2.0.
