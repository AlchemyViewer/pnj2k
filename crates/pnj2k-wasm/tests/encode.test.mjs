// The encoder's parameters, the Encoder class and resize.

import assert from "node:assert/strict";
import { test } from "node:test";

import { image, pnj2k } from "./common.mjs";

const { Codestream, Encoder, decode, decodePlanes, encode, encodeComponents, probe, resize } =
  pnj2k;

const W = 64;
const H = 48;
const rgba = image(W, H);

test("an Encoder gives the bytes encode does, encode after encode", () => {
  const encoder = new Encoder();
  for (const options of [{ preset: "secondLife" }, { lossless: true, ht: true }, {}]) {
    assert.deepEqual(encoder.encode(rgba, W, H, options), encode(rgba, W, H, options));
  }
  encoder.free();
});

test("tiles, tile-parts, markers, profile and precincts are written", () => {
  const bytes = encode(rgba, W, H, {
    tiles: { width: 32, height: 32 },
    tileParts: "resolutions",
    tileAllocation: "perTile",
    markers: ["sop", "eph", "tlm", "plt"],
    profile: "profile1",
    precincts: [
      [5, 5],
      [6, 6],
    ],
    progression: "RPCL",
    rate: 0.25,
  });
  const info = probe(bytes);
  assert.equal(info.tiles, 4);
  assert.equal(info.tileWidth, 32);
  assert.equal(info.sop, true);
  assert.equal(info.eph, true);
  assert.equal(info.profile, 2);
  assert.equal(info.progression, "RPCL");
  assert.equal(decode(bytes).width, W);
});

test("block styles, HT sets, quantisation, weighting and a quality cap", () => {
  const styled = encode(rgba, W, H, {
    blockStyle: ["bypass", "reset", "terminateAll", "verticallyCausal", "predictable", "segmentation"],
    quantisation: { style: "derived", guardBits: 3 },
    weighting: "near",
    weightingStrength: 0.5,
    alphaWeight: 2,
  });
  assert.equal(probe(styled).ht, false);
  assert.equal(decode(styled).width, W);
  const ht = encode(rgba, W, H, {
    blockStyle: ["verticallyCausal"],
    ht: true,
    htSets: "multiple",
    layers: [{ bytes: 1500 }, "all"],
  });
  assert.equal(probe(ht).ht, true);
  const capped = encode(rgba, W, H, { qualityCap: 64, weighting: 30 });
  assert.ok(capped.length < encode(rgba, W, H, { weighting: 30 }).length);
  assert.throws(() => encode(rgba, W, H, { blockStyle: ["bypass", "ht"] }), {
    code: "invalidParameter",
  });
  assert.throws(() => encode(rgba, W, H, { blockStyle: ["fast"] }), RangeError);
  assert.throws(() => encode(rgba, W, H, { weighting: "far" }), TypeError);
});

test("component parameters and progression changes", () => {
  const bytes = encode(rgba, W, H, {
    colourTransform: false,
    componentParams: [{ component: 3, levels: 2, lossless: true, codeBlocks: [16, 16] }],
    progressionChanges: [
      { progression: "RLCP", resolutions: [0, 3], components: [0, 4], layerEnd: 1 },
      { progression: "LRCP", resolutions: [3, 6], components: [0, 4], layerEnd: 1 },
    ],
  });
  const cs = new Codestream(bytes);
  assert.equal(cs.info.colourTransform, false);
  assert.equal(cs.maxReduce, 2);
  // Every size a decode gives is what its own reduce is for.
  for (let reduce = 0; reduce <= cs.maxReduce; reduce++) {
    const { width, height } = cs.decodedShape({ reduce });
    assert.equal(cs.reduceFor(width, height), reduce);
  }
  assert.equal(cs.reduceFor(1 << 20, 1), 0);
  assert.equal(decode(bytes).width, W);
});

test("a region of interest of rectangles or a mask", () => {
  const rect = encode(rgba, W, H, {
    roi: { rects: [{ x: 8, y: 8, width: 16, height: 16 }], components: [0, 1, 2] },
    layers: [{ bytes: 1200 }],
  });
  const mask = encode(rgba, W, H, {
    roi: { mask: { width: W, height: H, inside: new Uint8Array(W * H).map((_, i) => i % W < 20) } },
    layers: [{ bytes: 1200 }],
  });
  assert.equal(decode(rect).width, W);
  assert.equal(decode(mask).width, W);
  assert.throws(() => encode(rgba, W, H, { roi: { mask: { width: W, height: H } } }), TypeError);
});

test("a JP2 file's palette, channels, colour and resolution", () => {
  const indices = new Uint8Array(W * H).map((_, i) => (i >> 3) % 4);
  const colours = [255, 0, 0, 0, 255, 0, 0, 0, 255, 128, 128, 128];
  const bytes = encode(indices, W, H, {
    lossless: true,
    jp2: {
      colour: 16,
      palette: { columns: [{ bits: 8 }, { bits: 8 }, { bits: 8 }], values: colours },
      mapping: [0, 1, 2].map((paletteColumn) => ({ component: 0, paletteColumn })),
      channels: [0, 1, 2].map((channel) => ({ channel, kind: 0, association: channel + 1 })),
      captureResolution: { vertical: [3780, 1, 0], horizontal: [3780, 1, 0] },
    },
  });
  assert.equal(probe(bytes).jp2, true);
  const img = decode(bytes);
  assert.equal(img.format, "rgb8");
  for (let i = 0; i < W * H; i += 37) {
    const c = indices[i] * 3;
    assert.deepEqual([...img.data.subarray(i * 3, i * 3 + 3)], colours.slice(c, c + 3));
  }
  assert.throws(
    () => encode(indices, W, H, { jp2: { palette: { columns: [{ bits: 8 }], values: [0] } } }),
    TypeError,
  );
});

test("resize averages as an encode asked to resize does", () => {
  const half = resize(rgba, W, H, W / 2, H / 2);
  assert.ok(half instanceof Uint8ClampedArray);
  assert.equal(half.length, (W / 2) * (H / 2) * 4);
  const resized = encode(rgba, W, H, { resize: [W / 2, H / 2], lossless: true });
  assert.deepEqual(decode(resized).data, half);
  const data = resize(rgba, W, H, 16, 16, { content: "data" });
  assert.equal(data.length, 16 * 16 * 4);
  assert.throws(() => resize(new Uint16Array(W * H), W, H, 8, 8), TypeError);
  assert.throws(() => resize(rgba, W, H, 0, 8), { code: "invalidParameter" });
  // What is no image, and what asks more of the encoder than it allows.
  const wide = new Uint8Array(32769);
  assert.throws(() => encode(wide, 32769, 1), { code: "invalidImage" });
  const layers = Array(16000).fill("all");
  assert.throws(
    () => encode(new Uint8Array(64 * 64), 64, 64, { levels: 0, precincts: [[0, 0]], layers }),
    { code: "limitExceeded" },
  );
});

test("an option's getter may encode again", () => {
  const small = new Uint8ClampedArray(4 * 4).fill(9);
  let nested;
  const options = {
    get lossless() {
      nested = encode(small, 4, 4, { lossless: true });
      return true;
    },
  };
  assert.deepEqual(decode(encode(rgba, W, H, options)).data, rgba);
  assert.deepEqual(decode(nested).data, small);
  const image = {
    width: 4,
    height: 4,
    get components() {
      nested = encode(small, 4, 4);
      return [{ data: small, width: 4, height: 4 }];
    },
  };
  assert.deepEqual(decodePlanes(encodeComponents(image, { lossless: true })).planes[0].data, Int32Array.from(small));
});

test("sizes past a 32-bit count of samples are RangeErrors", () => {
  assert.throws(() => encode(new Uint8Array(4), 65536, 65536), RangeError);
  assert.throws(
    () =>
      encodeComponents({
        width: 65536,
        height: 65536,
        components: [{ data: new Uint8Array(4), width: 65536, height: 65536 }],
      }),
    RangeError,
  );
  assert.throws(() => resize(new Uint8Array(4), 65536, 65536, 8, 8), RangeError);
});

test("a mask's array holds booleans", () => {
  const inside = new Array(W * H).fill("false");
  assert.throws(() => encode(rgba, W, H, { roi: { mask: { width: W, height: H, inside } } }), TypeError);
  const booleans = new Array(W * H).fill(false).map((_, i) => i % W < 20);
  assert.equal(decode(encode(rgba, W, H, { roi: { mask: { width: W, height: H, inside: booleans } } })).width, W);
});
