// The JavaScript API, run on the package `cargo xtask wasm` builds:
// `cargo xtask wasm --test`, or `node --test` with PNJ2K_WASM_PKG naming
// the package's directory.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { image, pkg, pnj2k, psnr } from "./common.mjs";

const { Codestream, Decoder, decode, encode, probe, version } = pnj2k;

const W = 96;
const H = 80;
const rgba = image(W, H);
const lossless = encode(rgba, W, H, { lossless: true });
const secondLife = encode(rgba, W, H, { preset: "secondLife" });

test("version is the crate's", () => {
  const json = JSON.parse(readFileSync(join(pkg, "package.json"), "utf8"));
  assert.equal(version(), json.version);
});

test("probe reads the main header into a plain object", () => {
  const info = probe(lossless);
  assert.deepEqual(JSON.parse(JSON.stringify(info)), info);
  assert.equal(info.width, W);
  assert.equal(info.height, H);
  assert.equal(info.components, 4);
  assert.equal(info.precision, 8);
  assert.equal(info.levels, 5);
  assert.equal(info.progression, "LRCP");
  assert.equal(info.reversible, true);
  assert.equal(info.colourTransform, true);
  assert.equal(info.ht, false);
  assert.equal(info.jp2, false);
});

test("a lossless encode decodes exactly, as ImageData takes it", () => {
  const img = decode(lossless);
  assert.equal(img.width, W);
  assert.equal(img.height, H);
  assert.equal(img.format, "rgba8");
  assert.equal(img.channels, 4);
  assert.equal(img.bitDepth, 8);
  assert.ok(img.data instanceof Uint8ClampedArray);
  assert.deepEqual(img.data, rgba);
  assert.deepEqual(img.warnings, []);
  assert.equal(img.reach.complete, true);
  assert.equal(img.reach.layers[0], 1);
});

test("the Second Life preset decodes close, and at reduced sizes", () => {
  const info = probe(secondLife);
  assert.ok(info.layers > 1);
  const full = decode(secondLife);
  assert.ok(psnr(full.data, rgba) > 30, `PSNR ${psnr(full.data, rgba)}`);
  const small = decode(secondLife, { reduce: 2 });
  assert.equal(small.width, Math.ceil(W / 4));
  assert.equal(small.height, Math.ceil(H / 4));
  assert.equal(small.reach.layers[0], null);
  assert.equal(small.reach.layers[2], info.layers);
});

test("HTJ2K encodes and decodes", () => {
  const ht = encode(rgba, W, H, { ht: true, lossless: true });
  assert.equal(probe(ht).ht, true);
  assert.deepEqual(decode(ht).data, rgba);
});

test("16-bit samples encode and decode exactly", () => {
  const rgb = new Uint16Array(W * H * 3).map((_, i) => (i * 37) % 4096);
  const bytes = encode(rgb, W, H, { lossless: true, precision: 12 });
  assert.equal(probe(bytes).precision, 12);
  const img = decode(bytes);
  assert.equal(img.format, "rgb16");
  assert.ok(img.data instanceof Uint16Array);
  // Samples of 12 bits are scaled to the format's 16.
  assert.deepEqual(
    img.data,
    rgb.map((v) => Math.round((v * 65535) / 4095)),
  );
});

test("a JP2 file round trips, and Node's Buffer is a Uint8Array", () => {
  const jp2 = encode(rgba, W, H, { lossless: true, jp2: true });
  assert.equal(probe(Buffer.from(jp2)).jp2, true);
  assert.deepEqual(decode(Buffer.from(jp2)).data, rgba);
});

test("decode options: region, components, format, flip, layers", () => {
  const full = decode(lossless).data;
  const region = decode(lossless, { region: { x: 10, y: 20, width: 30, height: 5 } });
  assert.equal(region.width, 30);
  assert.equal(region.height, 5);
  for (let y = 0; y < 5; y++) {
    const row = full.subarray(((20 + y) * W + 10) * 4, ((20 + y) * W + 40) * 4);
    assert.deepEqual(region.data.subarray(y * 120, (y + 1) * 120), row);
  }
  const alpha = decode(lossless, { components: { first: 3 } });
  assert.equal(alpha.format, "gray8");
  assert.deepEqual(alpha.data, full.filter((_, i) => i % 4 === 3));
  const deep = decode(lossless, { format: "rgba16" });
  assert.deepEqual(deep.data, Uint16Array.from(full, (v) => v * 257));
  const flipped = decode(lossless, { flipRows: true });
  assert.deepEqual(flipped.data.subarray(0, W * 4), full.subarray((H - 1) * W * 4));
  const first = decode(secondLife, { layers: 1 });
  assert.ok(psnr(first.data, rgba) < psnr(decode(secondLife).data, rgba));
});

test("a stream decodes from its main header on, a byte at a time", () => {
  const cs = new Codestream();
  const decoder = new Decoder();
  const sot = secondLife.findIndex((b, i) => b === 0xff && secondLife[i + 1] === 0x90);
  assert.ok(sot > 0);
  for (let n = 1; n <= secondLife.length; n++) {
    const ready = cs.append(secondLife.subarray(n - 1, n));
    assert.equal(cs.byteLength, n);
    assert.equal(ready, cs.ready);
    if (n === sot) {
      assert.ok(cs.headerOnly);
      const grey = decoder.decode(cs);
      assert.equal(grey.width, W);
      assert.ok(grey.data.every((v) => v === 128));
      assert.ok(grey.warnings.some((w) => w.kind === "Truncated"));
    }
    if (n > sot && n % 97 === 0) {
      const prefix = secondLife.subarray(0, n);
      assert.deepEqual(decoder.decode(cs).data, decode(prefix).data, `prefix ${n}`);
    }
  }
  assert.ok(cs.ready && !cs.headerOnly);
  assert.deepEqual(cs.info, probe(secondLife));
  const img = decoder.decode(cs);
  assert.deepEqual(img.data, decode(secondLife).data);
  assert.equal(img.reach.complete, true);
  assert.equal(cs.reach().complete, true);
  cs.free();
  decoder.free();
});

test("a stream waits, rather than throws, before its main header is whole", () => {
  const cs = new Codestream(secondLife.subarray(0, 1));
  assert.equal(cs.ready, false);
  assert.equal(cs.info, undefined);
  assert.equal(cs.maxReduce, undefined);
  assert.throws(() => cs.reduceFor(1, 1), (e) => e.code === "truncated");
  assert.deepEqual(cs.warnings, []);
  assert.throws(() => new Decoder().decode(cs), { name: "Pnj2kError", code: "truncated" });
  const jp2 = encode(rgba, W, H, { jp2: true });
  for (const n of [1, 5, 11, 40]) {
    assert.equal(new Codestream(jp2.subarray(0, n)).ready, false, `JP2 prefix ${n}`);
  }
  assert.throws(() => new Codestream(Uint8Array.of(1, 2, 3)), { code: "notJpeg2000" });
});

test("an append that throws leaves the codestream as it was", () => {
  const sot = secondLife.findIndex((b, i) => b === 0xff && secondLife[i + 1] === 0x90);
  const cs = new Codestream(secondLife.subarray(0, sot));
  assert.ok(cs.headerOnly);
  // A COC marker segment of a component the image does not have.
  const coc = Uint8Array.of(0xff, 0x53, 0, 9, 200, 0, 5, 4, 4, 0, 1);
  for (const chunk of [coc, secondLife.subarray(sot)]) {
    const before = cs.byteLength;
    assert.throws(() => cs.append(chunk), { name: "Pnj2kError", code: "invalid" });
    assert.equal(cs.byteLength, before + chunk.length);
    assert.ok(cs.ready && cs.headerOnly);
    assert.equal(cs.info.width, W);
    assert.ok(new Decoder().decode(cs).data.every((v) => v === 128));
  }
  assert.equal(cs.reset(secondLife), true);
  assert.equal(cs.headerOnly, false);
  // A strict parse fails on a tile-part cut short, and takes it once whole.
  const strict = new Codestream(undefined, { strict: true });
  assert.throws(() => strict.append(secondLife.subarray(0, 1000)), { code: "strict" });
  assert.equal(strict.ready, false);
  assert.equal(strict.append(secondLife.subarray(1000)), true);
});

test("after an append that throws, a decode reads none of the bytes refused", () => {
  const at = (file, code, from = 0) =>
    file.findIndex((b, i) => i >= from && b === 0xff && file[i + 1] === code);
  const file = encode(rgba, W, H, { lossless: true, tiles: { width: W / 2, height: H } });
  // The second tile's header gains a COD marker segment of a level more than
  // the quantisation the main header gives has steps for.
  const second = at(file, 0x90, at(file, 0x90) + 2);
  const cod = file.slice(at(file, 0x52), at(file, 0x52) + 14);
  cod[9] += 1;
  const bad = Uint8Array.of(...file.subarray(0, second + 12), ...cod, ...file.subarray(second + 12));
  const psot = new DataView(bad.buffer, second + 6);
  psot.setUint32(0, psot.getUint32(0) + cod.length);
  // The data refused completes the first tile too.
  const cut = second >> 1;
  const cs = new Codestream(bad.subarray(0, cut));
  const before = new Decoder().decode(cs).data;
  assert.notDeepEqual(before, decode(bad.subarray(0, second)).data);
  assert.throws(() => cs.append(bad.subarray(cut)), { code: "invalid" });
  assert.equal(cs.byteLength, bad.length);
  assert.deepEqual(new Decoder().decode(cs).data, before);
});

test("layerEnds gives the prefixes that hold each layer", () => {
  const cs = new Codestream(secondLife);
  const ends = cs.layerEnds();
  assert.equal(ends.length, probe(secondLife).layers);
  ends.forEach((end, layer) => {
    const held = new Codestream(secondLife.subarray(0, end)).reach();
    assert.ok(held.layers[0] >= layer + 1, `layer ${layer}`);
  });
  // The last layer ends where the EOC marker begins.
  assert.equal(ends.at(-1), secondLife.length - 2);
});

test("reset parses one file after another with one codestream", () => {
  const other = encode(image(40, 24), 40, 24, { preset: "secondLife" });
  const cs = new Codestream();
  const decoder = new Decoder();
  for (const file of [secondLife, other, secondLife, lossless]) {
    cs.reset();
    cs.append(file.subarray(0, 200));
    cs.append(file.subarray(200));
    assert.deepEqual(decoder.decode(cs).data, decode(file).data);
    assert.equal(cs.reset(file), true);
    assert.deepEqual(decoder.decode(cs, { reduce: 1 }).data, decode(file, { reduce: 1 }).data);
  }
});

test("pnj2k's errors carry a code", () => {
  assert.throws(() => decode(Uint8Array.of(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)), {
    name: "Pnj2kError",
    code: "notJpeg2000",
  });
  const sot = secondLife.findIndex((b, i) => b === 0xff && secondLife[i + 1] === 0x90);
  assert.throws(() => decode(secondLife.subarray(0, sot)), { code: "truncated" });
  // Cut inside its first tile-part, whose length runs past the data.
  assert.throws(() => decode(secondLife.subarray(0, sot + 40), { strict: true }), (e) => {
    assert.equal(e.code, "strict");
    assert.equal(e.warning.kind, "LengthPastEnd");
    assert.equal(typeof e.warning.message, "string");
    return true;
  });
  assert.throws(() => decode(lossless, { limits: { maxWidth: W - 1 } }), {
    code: "limitExceeded",
  });
  assert.throws(() => decode(lossless, { reduce: 6 }), { code: "invalidRequest" });
  assert.throws(() => encode(rgba, W, H, { codeBlocks: [64, 128] }), {
    code: "invalidParameter",
  });
});

test("options of the wrong type or out of range throw TypeError and RangeError", () => {
  assert.throws(() => decode(lossless, { reduse: 1 }), TypeError);
  assert.throws(() => decode(lossless, 5), TypeError);
  assert.throws(() => decode(lossless, { reduce: -1 }), RangeError);
  assert.throws(() => decode(lossless, { reduce: 1.5 }), RangeError);
  assert.throws(() => decode(lossless, { format: "bgra8" }), RangeError);
  assert.throws(() => decode(lossless, { flipRows: 1 }), TypeError);
  assert.throws(() => decode(lossless, { region: { x: 0, y: 0, width: 4 } }), TypeError);
  assert.throws(() => encode(rgba, W + 1, H), RangeError);
  assert.throws(() => encode([1, 2, 3], 1, 1), TypeError);
  assert.throws(() => encode(rgba, W, H, { layers: [{ bytes: 100, psnr: 30 }] }), TypeError);
  assert.throws(() => encode(rgba, W, H, { precision: 8 }), TypeError);
  assert.throws(() => new Codestream(null, { strict: "yes" }), TypeError);
  assert.throws(() => probe(lossless, { strict: true }), TypeError);
  assert.throws(() => probe(lossless, { limits: { maxWidth: W - 1 } }), { code: "limitExceeded" });
});

test("encode options: layers, progression, content, comments", () => {
  const bytes = encode(rgba, W, H, {
    layers: [{ bytes: 1000 }, { psnr: 40 }, "all"],
    progression: "RPCL",
    levels: 3,
    codeBlocks: [32, 32],
    packetLengths: true,
    comments: ["made by pnj2k's tests"],
  });
  const info = probe(bytes);
  assert.equal(info.layers, 3);
  assert.equal(info.progression, "RPCL");
  assert.equal(info.levels, 3);
  assert.equal(info.codeBlockWidth, 32);
  assert.deepEqual(
    new Codestream(bytes).comments.map((c) => c.text),
    ["made by pnj2k's tests"],
  );
  const data = encode(rgba, W, H, { content: "data", lossless: true });
  assert.equal(probe(data).colourTransform, false);
});
