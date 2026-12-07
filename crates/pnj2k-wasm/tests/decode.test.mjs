// The decode-only module, `pnj2k/decode`, against the whole one.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { pathToFileURL } from "node:url";

import { image, pkg, pnj2k } from "./common.mjs";

const decoding = await import(pathToFileURL(join(pkg, "decode.js")).href);
decoding.initSync({ module: readFileSync(join(pkg, "decode_bg.wasm")) });

const W = 96;
const H = 80;
const rgba = image(W, H);
const files = {
  lossless: pnj2k.encode(rgba, W, H, { lossless: true }),
  secondLife: pnj2k.encode(rgba, W, H, { preset: "secondLife" }),
  ht: pnj2k.encode(rgba, W, H, { ht: true, preset: "secondLife" }),
  jp2: pnj2k.encode(rgba, W, H, { jp2: true }),
};

test("the decode module decodes and does nothing else", () => {
  for (const name of ["Codestream", "Decoder", "decode", "decodePlanes", "probe", "version"]) {
    assert.equal(typeof decoding[name], "function", name);
  }
  for (const name of ["encode", "encodeComponents", "resize", "Encoder", "transcode", "Transcoder"]) {
    assert.equal(decoding[name], undefined, name);
  }
  assert.equal(decoding.version(), pnj2k.version());
  const types = readFileSync(join(pkg, "decode.d.ts"), "utf8");
  assert.match(types, /export function decodePlanes/);
  assert.doesNotMatch(types, /EncodeOptions|TranscodeOptions|Transcoder/);
});

test("it decodes what the whole module decodes", () => {
  for (const [name, bytes] of Object.entries(files)) {
    for (const options of [{}, { reduce: 2 }, { format: "rgba16" }, { layers: 1 }]) {
      assert.deepEqual(decoding.decode(bytes, options), pnj2k.decode(bytes, options), `${name} ${JSON.stringify(options)}`);
    }
    assert.deepEqual(decoding.decodePlanes(bytes), pnj2k.decodePlanes(bytes), name);
    assert.deepEqual(decoding.probe(bytes), pnj2k.probe(bytes), name);
  }
});

test("a stream decodes in it as in the whole module", () => {
  const bytes = files.secondLife;
  const cs = new decoding.Codestream();
  const decoder = new decoding.Decoder();
  for (let n = 0; n < bytes.length; n += 250) {
    if (cs.append(bytes.subarray(n, n + 250)) && !cs.headerOnly) {
      const end = Math.min(n + 250, bytes.length);
      assert.deepEqual(decoder.decode(cs).data, pnj2k.decode(bytes.subarray(0, end)).data, `prefix ${end}`);
    }
  }
  assert.equal(cs.reach().complete, true);
  assert.deepEqual(cs.layerEnds(), new pnj2k.Codestream(bytes).layerEnds());
  assert.throws(() => decoding.decode(Uint8Array.of(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)), {
    name: "Pnj2kError",
    code: "notJpeg2000",
  });
});
