# pnj2k for JavaScript

The pnj2k JPEG 2000 codec compiled to WebAssembly: a decoder and an encoder
for JPEG 2000 Part 1 and HTJ2K (Part 15) codestreams and JP2 files, with
typed options and results. It decodes a stream from its first bytes, so a
viewer can show a texture while the rest is still arriving. It runs in
browsers, workers, bundlers, Deno and Node, and its results match the
native library's bit for bit.

The module uses WebAssembly SIMD (simd128), which every current browser
and Node 16.4 or later supports.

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
`pnj2k_bg.wasm`.

## Loading

In a browser or a worker, or through a bundler, the default export fetches
and instantiates the module next to `pnj2k.js`:

```js
import init, { decode } from "pnj2k";

await init();
```

`init` also takes a URL, a `Response` or the module's bytes. Node takes the
bytes:

```js
import { readFileSync } from "node:fs";
import { initSync, decode } from "pnj2k";

initSync({ module: readFileSync(new URL(import.meta.resolve("pnj2k/pnj2k_bg.wasm"))) });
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
again. Bytes added after a decode are parsed from where the last parse
stopped, and packets already read are reused.

`reset()` starts the next file in the same codestream. Its parse reuses the
memory of the last one, and the last file's main header too where the new
file begins with the same bytes. A viewer that decodes one texture after
another can keep one `Codestream` and one `Decoder` for all of them. With
one of each per worker, decodes run in parallel: the module itself runs on
one thread.

`layerEnds()` gives, for each quality layer, the length of the prefix that
holds it and the layers before it.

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

The options set the coding:

- `preset`: `"secondLife"`, Second Life's texture upload profile, rather
  than Part 1's usual defaults.
- `lossless`: the reversible wavelet, so that the image decodes exactly.
- `ht`: HTJ2K's block coder.
- `levels`, `codeBlocks`, `progression`, `content`, `comment`.
- `rate` (the Second Life layer schedule) or `layers`, quality layers of
  byte, slope or PSNR targets.
- `jp2`: a JP2 file rather than a raw codestream.
- `flipRows`, `dropOpaqueAlpha`, `fillTransparent`, `packetLengths`.
- `precision`: for a `Uint16Array`'s samples, their bits.

## Errors

A parse, decode or encode that fails throws an `Error` named `Pnj2kError`.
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

`Codestream` and `Decoder` hold memory inside the module. `free()` releases
it, as does leaving a `using` declaration's scope. Otherwise the garbage
collector releases it some time after the object becomes unreachable.
Every other result, decoded pixels included, is an ordinary JavaScript
object that owns its own memory.

The full API, with every option and field documented, is in `pnj2k.d.ts`.

## License

MIT OR Apache-2.0.
