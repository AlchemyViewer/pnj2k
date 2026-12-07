# pnj2k for JavaScript

The pnj2k JPEG 2000 codec compiled to WebAssembly: a decoder, an encoder
and a transcoder to HTJ2K for JPEG 2000 Part 1 and HTJ2K (Part 15)
codestreams and JP2 and JPH files, with typed options and results. It
decodes a stream from its first bytes, so a viewer can show a texture
while the rest is still arriving. It runs in browsers, workers, bundlers,
Deno and Node, and its results match the native library's bit for bit.

The package holds two modules. `pnj2k` does everything. `pnj2k/decode`
decodes alone, with the same decoding API, and leaves the encoder and the
transcoder out of what a page fetches: 373 KiB over brotli, against 597
KiB for the whole module. Both use WebAssembly SIMD (simd128), which every
current browser and Node 16.4 or later supports.

## Building

The package is built from the repository, not published:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <the version Cargo.lock holds> --locked
cargo xtask wasm            # writes target/wasm/pkg
cargo xtask wasm --test     # and runs its Node tests
```

`target/wasm/pkg` is an npm package (`npm install path/to/pkg`) of ES
modules: `pnj2k.js`, its types in `pnj2k.d.ts`, and the module itself in
`pnj2k_bg.wasm`; and the decode-only module's `decode.js`, `decode.d.ts`
and `decode_bg.wasm`.

## Loading

In a browser or a worker, or through a bundler, the default export fetches
and instantiates the module next to `pnj2k.js`:

```js
import init, { decode } from "pnj2k";

await init();
```

A page that only decodes imports `pnj2k/decode` instead, whose `init`
fetches `decode_bg.wasm`; everything this README says of decoding,
streaming and errors holds of it.

`init` also takes a URL, a `Response` or the module's bytes. Node takes the
bytes, `pnj2k/decode_bg.wasm` for the decode-only module:

```js
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { initSync, decode } from "pnj2k";

const wasm = createRequire(import.meta.url).resolve("pnj2k/pnj2k_bg.wasm");
initSync({ module: readFileSync(wasm) });
```

## Decoding

`decode` decodes a whole file in one call. `data` is a `Uint8ClampedArray`
at 8 bits a channel, which `ImageData` takes as it is, and a `Uint16Array`
at 16:

```js
const image = decode(bytes, { format: "rgba8" });
context.putImageData(new ImageData(image.data, image.width, image.height), 0, 0);
```

Its options pick what is decoded:

- `reduce`: resolution levels to discard. Each halves the image's sides,
  and a decode reads only the data those levels need.
- `layers`: the most quality layers to decode.
- `region`: `{ x, y, width, height }`, the only pixels to decode.
- `components`: `{ first, count }`, the only components to decode.
- `format`: `"gray8"`, `"grayAlpha8"`, `"rgb8"`, `"rgba8"` or their 16-bit
  forms. The default comes from the components.
- `flipRows`, `srgb`, `upsample`, `interpolate`, `fixedPoint`.
- `strict` and `limits`, for the parse: strict mode fails where lenient
  mode, the default, works around damage, and `limits` bounds what a
  hostile file can make a decode allocate.

The result's `warnings` lists what lenient mode worked around, such as a
file cut short, and `reach` says how much of the codestream the data held:
`reach.complete`, and `reach.layers[reduce]`, the quality layers wholly
present for a decode that discards `reduce` levels.

`probe` reads a file's main header without decoding anything: its size,
components, levels, layers and coding style.

### Planes

`decodePlanes` gives each component's samples as they are, without
scaling them to a pixel format: one plane a component, at its own size,
precision and signedness. Samples of up to 31 bits come as an
`Int32Array`, deeper ones as a `BigInt64Array`, and with `floatPlanes`
unrounded as a `Float32Array`, or a `Float64Array` past 16 bits. It is for
subsampled, signed and deep components that no pixel format holds:

```js
const { planes } = decodePlanes(bytes, { floatPlanes: true });
for (const plane of planes) console.log(plane.width, plane.height, plane.precision);
```

A `Decoder` decodes planes too, from a `Codestream`.

## Streaming

A `Codestream` holds a file's bytes as they arrive and a `Decoder` decodes
whatever they hold. `append` returns `true` once the main header has come
whole. Until a tile-part begins, a decode gives the image at its size in
mid-grey; after that it gives everything the data holds, sharper with each
chunk:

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

Each chunk is copied into the module once, and no decode copies the file
again. Bytes added after a decode are parsed with the headers before
them, which are read again, but the packets already read are kept: their
reading resumes at each tile's first packet that was not yet whole. A
tile whose parameters, tile-parts already read or packed packet headers
the longer data gives otherwise is read again from its start.

`reset()` starts the next file in the same codestream. Its parse reuses the
memory of the last one, and the last file's main header too where the new
file begins with the same bytes. A viewer that decodes one texture after
another can keep one `Codestream` and one `Decoder` for all of them. With
one of each per worker, decodes run in parallel: the module itself runs on
one thread.

`layerEnds()` gives, for each quality layer, the length of the prefix that
holds it and the layers before it.

A `Codestream` also says what its headers hold: `info`, `components` (each
one's precision, signedness and subsampling), `comments` (each one's
registration, bytes and text), `registration` (CRG offsets), `minLevels`,
and `decodedShape(options)`, the size and pixel format a decode with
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

- `preset`: `"secondLife"`, Second Life's texture upload profile, rather
  than Part 1's usual defaults.
- `lossless`: the reversible wavelet, so that the image decodes exactly.
- `ht`: HTJ2K's block coder, and `htSets` for its passes over layers.
- `rate` (the Second Life layer schedule) or `layers`, quality layers of
  byte, slope or PSNR targets.
- The coding style: `levels`, `codeBlocks`, `blockStyle`, `precincts`,
  `quantisation`, `colourTransform`, and `componentParams` for a
  component's own.
- The codestream's layout: `progression` or `progressionChanges`, `tiles`,
  `tileParts`, `tileAllocation`, `markers`, `packetLengths` and `profile`.
- How passes are chosen: `content`, `weighting`, `weightingStrength`,
  `alphaWeight` and `qualityCap`; `roi`, a region of interest of
  rectangles or a mask.
- The image: `resize`, `flipRows`, `dropOpaqueAlpha`, `fillTransparent`,
  and `precision` for a `Uint16Array`'s samples.
- `comments` (text or binary), `registration`, and `jp2`: a JP2 file
  rather than a raw codestream, with a header of a colour space or an ICC
  profile, a palette, channel definitions and resolutions.

An `Encoder` encodes as `encode` does and keeps its memory from one encode
to the next.

`encodeComponents` encodes an image of separate components, each at its
own size, precision, signedness and subsampling: 4:2:0 YCbCr, say, or
signed or deep samples, in a `Uint8Array`, `Uint16Array`, `Int32Array` or
`BigInt64Array` each:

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

`resize` resizes 8-bit pixels as an encode asked to resize does: colour
averaged in linear light, a normal map's vectors renormalised, data
averaged as it is.

## Transcoding

`transcode` rewrites a Part 1 codestream as an HTJ2K one, and a JP2 file
as a JPH file, without decoding it to pixels. The output decodes at full
quality to the samples the input decodes to:

```js
const { data, report } = transcode(bytes, { layers: "kept" });
```

`layers` is `"one"` (the default), the input's layers `"kept"` with one HT
set a code-block, or `"exact"`, each layer decoding to what the input's
does. `magnitudeBound` holds the HT magnitudes to MAGB's bound for a
decoder that claims one. The report says how many layers the input held
whole and how many were written, the passes the bound dropped, and what a
lenient transcode repaired: it succeeds wherever a lenient decode does.

A `Transcoder` transcodes the data a `Codestream` holds and keeps its
memory from one transcode to the next. A prefix gives the layers it holds
whole.

## Errors

A parse, decode, encode or transcode that fails throws an `Error` named
`Pnj2kError`.
Its `code` says why: `"notJpeg2000"`, `"truncated"`, `"invalid"`,
`"unsupported"`, `"limitExceeded"`, `"invalidRequest"`,
`"invalidParameter"`, `"outOfMemory"` or `"strict"`. A strict mode
failure's `warning` says what it refused. An option of the wrong type
throws a `TypeError`, and one out of range a `RangeError`, before anything
is decoded or encoded. An unknown option is an error too, so a misspelt
option never goes unnoticed.

A panic in the module, a bug in pnj2k, throws a `WebAssembly.RuntimeError`
and logs its message to the console. The module may be left in a broken
state, so load it again after one.

## Memory

`Codestream`, `Decoder`, `Encoder` and `Transcoder` hold memory inside the
module. `free()` releases
it, as does leaving a `using` declaration's scope. Otherwise the garbage
collector releases it some time after the object becomes unreachable.
Every other result, decoded pixels included, is an ordinary JavaScript
object that owns its own memory.

The full API, with every option and field documented, is in `pnj2k.d.ts`.

## Beside the C API

The package does what the C API does, but for what has no meaning in
JavaScript or on one thread. The module runs on one thread, so it has no
thread pools and no cancellation: a decode runs to its end before
anything else on its thread runs. Decodes run in parallel on workers
instead. Memory is the module's own and its results are JavaScript's, so
there are no allocators, and errors are thrown rather than returned as
statuses.

## License

MIT OR Apache-2.0.
