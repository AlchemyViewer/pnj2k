// Planes, decoded shapes and what a codestream says of itself.

import assert from "node:assert/strict";
import { test } from "node:test";

import { channel, image, pnj2k } from "./common.mjs";

const { Codestream, Decoder, decode, decodePlanes, encode, encodeComponents } = pnj2k;

const W = 64;
const H = 48;
const rgba = image(W, H);
const lossless = encode(rgba, W, H, { lossless: true });

test("decodePlanes gives each component's samples as integers", () => {
  const { planes, warnings, reach } = decodePlanes(lossless);
  assert.equal(planes.length, 4);
  assert.deepEqual(warnings, []);
  assert.equal(reach.complete, true);
  planes.forEach((p, c) => {
    assert.equal(p.width, W);
    assert.equal(p.height, H);
    assert.equal(p.x, 0);
    assert.equal(p.y, 0);
    assert.equal(p.precision, 8);
    assert.equal(p.signed, false);
    assert.ok(p.data instanceof Int32Array);
    assert.deepEqual(p.data, Int32Array.from(channel(rgba, 4, c)));
  });
});

test("floatPlanes gives unrounded samples, and a Decoder decodes planes too", () => {
  const lossy = encode(rgba, W, H, { preset: "secondLife" });
  const cs = new Codestream(lossy);
  const decoder = new Decoder();
  const { planes } = decoder.decodePlanes(cs, { floatPlanes: true, components: { first: 1, count: 2 } });
  assert.equal(planes.length, 2);
  assert.ok(planes[0].data instanceof Float32Array);
  assert.ok(planes[0].data.some((v) => !Number.isInteger(v)));
  const ints = decoder.decodePlanes(cs, { reduce: 1 }).planes;
  assert.equal(ints[0].width, W / 2);
  assert.ok(ints[0].data instanceof Int32Array);
});

test("subsampled and signed components keep their own sizes and depths", () => {
  const luma = new Uint8Array(W * H).map((_, i) => (i * 7) % 256);
  const chroma = new Uint16Array((W / 2) * (H / 2)).map((_, i) => (i * 13) % 1024);
  const signed = new Int32Array((W / 2) * (H / 2)).map((_, i) => ((i * 31) % 4096) - 2048);
  const bytes = encodeComponents(
    {
      width: W,
      height: H,
      components: [
        { data: luma, width: W, height: H },
        { data: chroma, width: W / 2, height: H / 2, precision: 10, dx: 2, dy: 2 },
        { data: signed, width: W / 2, height: H / 2, precision: 12, signed: true, dx: 2, dy: 2 },
      ],
    },
    { lossless: true },
  );
  const cs = new Codestream(bytes);
  assert.deepEqual(cs.components, [
    { precision: 8, signed: false, dx: 1, dy: 1 },
    { precision: 10, signed: false, dx: 2, dy: 2 },
    { precision: 12, signed: true, dx: 2, dy: 2 },
  ]);
  assert.equal(cs.info.subsampled, true);
  const { planes } = new Decoder().decodePlanes(cs);
  assert.deepEqual(planes[0].data, Int32Array.from(luma));
  assert.deepEqual([planes[1].width, planes[1].height], [W / 2, H / 2]);
  assert.deepEqual(planes[1].data, Int32Array.from(chroma));
  assert.equal(planes[2].signed, true);
  assert.deepEqual(planes[2].data, signed);
});

test("deep components decode to BigInts", () => {
  const deep = new BigInt64Array(16 * 16).map((_, i) => BigInt(i) * 60_000_000n);
  const bytes = encodeComponents(
    { width: 16, height: 16, components: [{ data: deep, width: 16, height: 16, precision: 34 }] },
    { lossless: true },
  );
  const [plane] = decodePlanes(bytes).planes;
  assert.equal(plane.precision, 34);
  assert.ok(plane.data instanceof BigInt64Array);
  assert.deepEqual(plane.data, deep);
});

test("options a decode cannot honour throw", () => {
  const refused = { code: "invalidRequest" };
  const decoder = new Decoder();
  const cs = new Codestream(lossless);
  for (const options of [{ format: "rgba8" }, { flipRows: true }, { srgb: true }]) {
    assert.throws(() => decodePlanes(lossless, options), refused);
    assert.throws(() => decoder.decodePlanes(cs, options), refused);
  }
  assert.throws(() => decode(lossless, { floatPlanes: true }), refused);
  assert.throws(() => decoder.decode(cs, { floatPlanes: true }), refused);
  assert.throws(() => cs.decodedShape({ floatPlanes: true }), refused);
  assert.throws(() => cs.decodedShape({ reduce: cs.maxReduce + 1 }), refused);
  decodePlanes(lossless, { flipRows: false });
  decode(lossless, { floatPlanes: false, interpolate: true, fixedPoint: true });
});

test("decodedShape gives a decode's size and format from the headers", () => {
  const cs = new Codestream(lossless);
  assert.deepEqual(cs.decodedShape(), {
    width: W,
    height: H,
    format: "rgba8",
    channels: 4,
    bitDepth: 8,
  });
  assert.deepEqual(cs.decodedShape({ reduce: 2, format: "rgba16", region: { x: 1, y: 1, width: 4, height: 100 } }), {
    width: 4,
    height: H / 4 - 1,
    format: "rgba16",
    channels: 4,
    bitDepth: 16,
  });
  const shape = cs.decodedShape({ components: { first: 0, count: 3 } });
  const img = decode(lossless, { components: { first: 0, count: 3 } });
  assert.deepEqual([shape.width, shape.height, shape.format], [img.width, img.height, img.format]);
  assert.throws(() => new Codestream().decodedShape(), { code: "truncated" });
  assert.throws(() => cs.decodedShape({ format: "gray8" }), { code: "invalidRequest" });
});

test("comments come with their registration and bytes", () => {
  const bytes = encode(rgba, W, H, { comments: ["hello", Uint8Array.of(1, 2, 3)] });
  const [text, binary] = new Codestream(bytes).comments;
  assert.equal(text.registration, 1);
  assert.equal(text.text, "hello");
  assert.deepEqual(text.data, new TextEncoder().encode("hello"));
  assert.equal(binary.registration, 0);
  assert.equal(binary.text, null);
  assert.deepEqual(binary.data, Uint8Array.of(1, 2, 3));
});

test("registration offsets are read back", () => {
  const offsets = [
    [0, 0],
    [32768, 0],
    [0, 32768],
    [16384, 16384],
  ];
  const cs = new Codestream(encode(rgba, W, H, { registration: offsets }));
  assert.deepEqual(cs.registration, offsets);
  assert.deepEqual(new Codestream(lossless).registration, []);
});

test("maxProgressionVolumes bounds the volumes a tile's packets are read in", () => {
  const changes = encode(rgba, W, H, {
    progressionChanges: [
      { progression: "RLCP", resolutions: [0, 3], components: [0, 4], layerEnd: 1 },
      { progression: "LRCP", resolutions: [3, 6], components: [0, 4], layerEnd: 1 },
    ],
  });
  const bounded = decode(changes, { limits: { maxProgressionVolumes: 1 } });
  assert.ok(bounded.warnings.some((w) => w.kind === "TooManyVolumes"));
  assert.deepEqual(decode(changes, { limits: { maxProgressionVolumes: 2 } }).warnings, []);
  assert.throws(() => decode(changes, { strict: true, limits: { maxProgressionVolumes: 1 } }), {
    code: "strict",
  });
});
