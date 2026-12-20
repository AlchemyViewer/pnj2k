// Transcoding Part 1 to HTJ2K.

import assert from "node:assert/strict";
import { test } from "node:test";

import { image, pnj2k } from "./common.mjs";

const { Codestream, Transcoder, decode, encode, probe, transcode } = pnj2k;

const W = 96;
const H = 80;
const rgba = image(W, H);
const lossless = encode(rgba, W, H, { lossless: true });
const secondLife = encode(rgba, W, H, { preset: "secondLife" });

test("a transcode is HTJ2K and decodes to what its input does", () => {
  for (const input of [lossless, secondLife]) {
    const { data, report } = transcode(input);
    assert.ok(data instanceof Uint8Array);
    assert.equal(probe(data).ht, true);
    assert.deepEqual(decode(data).data, decode(input).data);
    assert.equal(report.layers, 1);
    assert.equal(report.layersHeld, probe(input).layers);
    assert.ok(report.codeBlocks > 0);
    assert.deepEqual(report.warnings, []);
    assert.deepEqual(report.repairs, []);
  }
});

test("kept and exact layers keep the input's layers", () => {
  const layers = probe(secondLife).layers;
  const kept = transcode(secondLife, { layers: "kept" });
  assert.equal(kept.report.layers, layers);
  assert.equal(probe(kept.data).layers, layers);
  const exact = transcode(secondLife, { layers: "exact" });
  assert.equal(exact.report.layers, layers);
  for (let l = 1; l <= layers; l++) {
    assert.deepEqual(
      decode(exact.data, { layers: l }).data,
      decode(secondLife, { layers: l }).data,
      `layer ${l}`,
    );
  }
});

test("a magnitude bound is declared, dropping passes where it must", () => {
  const { report } = transcode(lossless, { magnitudeBound: 8 });
  assert.ok(report.magnitudeBound <= 8);
  assert.ok(report.passesDropped >= 0);
  assert.throws(() => transcode(lossless, { magnitudeBound: 7 }), RangeError);
});

test("a JP2 file transcodes to a JPH file", () => {
  const jp2 = encode(rgba, W, H, { jp2: true, lossless: true });
  const { data } = transcode(jp2);
  assert.equal(probe(data).jp2, true);
  assert.equal(new TextDecoder().decode(data.subarray(20, 24)), "jph ");
  assert.deepEqual(decode(data).data, rgba);
});

test("a prefix passed through counts the layers it holds whole", () => {
  const ht = encode(rgba, W, H, { preset: "secondLife", blockStyle: ["ht"] });
  const layers = probe(ht).layers;
  const counts = new Set();
  // From the main header and the first tile-part's SOT marker on.
  const sot = ht.findIndex((b, i) => b === 0xff && ht[i + 1] === 0x90);
  for (const end of [sot + 2, 1000, 2500, ht.length]) {
    const prefix = ht.subarray(0, end);
    const cs = new Codestream(prefix);
    const { data, report } = transcode(prefix);
    assert.deepEqual(data, prefix);
    assert.deepEqual(report.repairs, ["passedThrough"]);
    assert.equal(report.layersHeld, cs.reach().layers[0], `${end} bytes`);
    assert.equal(report.layers, layers);
    counts.add(report.layersHeld);
    cs.free();
  }
  assert.ok(counts.has(0) && counts.has(layers), [...counts].join());
});

test("a Transcoder transcodes the layers a stream's prefix holds whole", () => {
  const transcoder = new Transcoder();
  const cs = new Codestream(secondLife.subarray(0, 2500));
  const prefix = transcoder.transcode(cs);
  assert.ok(prefix.report.layersHeld < probe(secondLife).layers);
  assert.ok(prefix.report.warnings.some((w) => w.kind === "Truncated"));
  assert.deepEqual(
    decode(prefix.data).data,
    decode(secondLife.subarray(0, 2500), { layers: prefix.report.layersHeld }).data,
  );
  cs.append(secondLife.subarray(2500));
  assert.deepEqual(transcoder.transcode(cs).data, transcode(secondLife).data);
  assert.deepEqual(transcoder.transcode(cs, { layers: "kept" }).data, transcode(secondLife, { layers: "kept" }).data);
  assert.throws(() => transcoder.transcode(new Codestream()), { code: "truncated" });
  assert.throws(() => transcode(Uint8Array.of(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)), {
    code: "notJpeg2000",
  });
  transcoder.free();
});

test("after an append that throws, a transcode copies none of the bytes refused", () => {
  const ht = encode(rgba, W, H, { preset: "secondLife", ht: true });
  const header = ht.subarray(
    0,
    ht.findIndex((b, i) => b === 0xff && ht[i + 1] === 0x90),
  );
  const cs = new Codestream(header);
  // A COC marker segment of a component the image does not have.
  const coc = Uint8Array.of(0xff, 0x53, 0, 9, 200, 0, 5, 4, 4, 0, 1);
  assert.throws(() => cs.append(coc), { code: "invalid" });
  assert.deepEqual(new Transcoder().transcode(cs).data, Uint8Array.from(header));
});
