# pnj2k for JavaScript

**The pnj2k JPEG 2000 codec, compiled to WebAssembly.** It decodes,
encodes and transcodes JPEG 2000 Part 1 and HTJ2K (Part 15) codestreams,
and JP2 and JPH files, with typed options and results.

- **Streaming.** It decodes a stream from its first bytes, so a viewer
  can show a texture while the rest is still arriving.
- **Runs anywhere.** It runs in browsers, workers, bundlers, Deno and
  Node.
- **Same results.** Its results match the native library's, bit for
  bit.

New to JPEG 2000? The repository README's
[JPEG 2000 in five minutes](../../README.md#jpeg-2000-in-five-minutes)
explains the terms this page uses.

## Contents

- [The two modules](#the-two-modules)
- [Building](#building)
- [Loading](#loading)
- [Decoding](#decoding)
- [Streaming](#streaming)
- [Encoding](#encoding)
- [Transcoding](#transcoding)
- [Errors](#errors)
- [Memory](#memory)
- [Beside the C API](#beside-the-c-api)
- [Licence](#licence)

## The two modules

| Module | What it holds | Size over brotli |
|---|---|---|
| `pnj2k` | Everything: decoder, encoder and transcoder. | 597 KiB |
| `pnj2k/decode` | The decoder alone, with the same decoding API. The encoder and the transcoder stay out of what a page fetches. | 373 KiB |

Both use WebAssembly SIMD (simd128), which every current browser, and
Node 16.4 or later, supports.

## Building

The package is built from the repository, not published:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <the version Cargo.lock holds> --locked
cargo xtask wasm            # writes target/wasm/pkg
cargo xtask wasm --test     # and runs its Node tests
```

`target/wasm/pkg` is an npm package (`npm install path/to/pkg`) of ES
modules:

| Module | JavaScript | Types | WebAssembly |
|---|---|---|---|
| `pnj2k` | `pnj2k.js` | `pnj2k.d.ts` | `pnj2k_bg.wasm` |
| `pnj2k/decode` | `decode.js` | `decode.d.ts` | `decode_bg.wasm` |

## Loading

In a browser or a worker, or through a bundler, the default export
fetches and instantiates the module next to `pnj2k.js`:

```js
import init, { decode } from "pnj2k";

await init();
```

A page that only decodes imports `pnj2k/decode` instead, whose `init`
fetches `decode_bg.wasm`. Everything this README says of decoding,
streaming and errors holds of it.

`init` also takes a URL, a `Response` or the module's bytes. Node takes
the bytes: `pnj2k/pnj2k_bg.wasm`, or `pnj2k/decode_bg.wasm` for the
decode-only module.

```js
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { initSync, decode } from "pnj2k";

const wasm = createRequire(import.meta.url).resolve("pnj2k/pnj2k_bg.wasm");
initSync({ module: readFileSync(wasm) });
```

## Decoding

`decode` decodes a whole file in one call. The result's `data` is a
`Uint8ClampedArray` at 8 bits a channel, which `ImageData` takes as it
is, and a `Uint16Array` at 16:

```js
const image = decode(bytes, { format: "rgba8" });
context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
```

Its options pick what is decoded:

| Option | What it does |
|---|---|
| `reduce` | Resolution levels to discard. Each halves the image's sides, and a decode reads only the data those levels need. |
| `layers` | The most quality layers to decode. |
| `region` | `{ x, y, width, height }`: the only pixels to decode. |
| `components` | `{ first, count }`: the only components to decode. |
| `format` | `"gray8"`, `"grayAlpha8"`, `"rgb8"`, `"rgba8"`, or their 16-bit forms. The default comes from the components. `"rgba8"` takes one to three channels too, as `ImageData` wants them: grey is put into red, green and blue, and alpha is 255 where there is none. |
| `flipRows`, `srgb`, `upsample`, `interpolate`, `fixedPoint` | Switches: the Rust crate's `DecodeRequest::flip_rows`, `srgb`, `upsample`, `interpolate` and `fixed_point`. |
| `strict`, `limits` | For the parse. Strict mode fails where lenient mode, the default, works around damage. `limits` bounds what a hostile file can make a decode allocate. |

The result also says:

- `warnings`: what lenient mode worked around, such as a file cut short;
- `reach`: how much of the codestream the data held. `reach.complete`,
  and `reach.layers[reduce]`, the quality layers wholly present for a
  decode that discards `reduce` levels.

`probe` reads a file's main header without decoding anything: its size,
components, levels, layers and coding style.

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

A `Decoder` decodes planes too, from a `Codestream`. `format`, `flipRows`
and `srgb` are for pixels, and `decodePlanes` throws for them, as `decode`
does for `floatPlanes`.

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

**What a new chunk costs.** Each chunk is copied into the module once,
and no decode copies the file again. Bytes added after a decode are
parsed with the headers before them, which are read again, but the
packets already read are kept: their reading resumes at each tile's
first packet that was not yet whole. A tile is read again from its start
if the longer data gives otherwise its parameters, the tile-parts
already read, or its packed packet headers.

**When `append` throws.** The bytes are kept, and the codestream still
decodes what it did before. Unless the options ask for `strict`, the file
is almost always damaged past use: stop fetching it.

**The next file.** `reset()` starts the next file in the same
codestream. Its parse reuses the memory of the last one, and the last
file's main header too, where the new file begins with the same bytes.
A viewer that decodes one texture after another can keep one
`Codestream` and one `Decoder` for all of them. The module itself runs
on one thread, so to decode in parallel, keep one of each per worker.

**Asking about the file.**

- `layerEnds()` gives, for each quality layer, the length of the prefix
  that holds it and the layers before it.
- `info`, `components` (each one's precision, signedness and
  subsampling), `comments` (each one's registration, bytes and text),
  `registration` (CRG offsets) and `maxReduce` say what the headers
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
`"invalidParameter"`, `"invalidImage"`, `"outOfMemory"` or `"strict"`. A strict mode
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

## Beside the C API

The package does what the C API does, except for what has no meaning in
JavaScript or on one thread:

- **No thread pools and no cancellation.** The module runs on one
  thread: a decode runs to its end before anything else on its thread
  runs. Decodes run in parallel on workers instead.
- **No allocators.** Memory is the module's own, and its results are
  JavaScript's.
- **Errors are thrown**, rather than returned as statuses.

## Licence

MIT OR Apache-2.0.
