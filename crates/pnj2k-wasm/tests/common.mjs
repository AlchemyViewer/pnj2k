// What the tests share: the package, loaded from PNJ2K_WASM_PKG or
// target/wasm/pkg, and test images.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

export const pkg =
  process.env.PNJ2K_WASM_PKG ??
  fileURLToPath(new URL("../../../target/wasm/pkg", import.meta.url));
export const pnj2k = await import(pathToFileURL(join(pkg, "pnj2k.js")).href);
pnj2k.initSync({ module: readFileSync(join(pkg, "pnj2k_bg.wasm")) });

/** An RGBA image of smooth gradients, a little noise and a soft alpha. */
export function image(width, height) {
  const px = new Uint8ClampedArray(width * height * 4);
  let s = 0x2545f491;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      s ^= s << 13;
      s ^= s >>> 17;
      s ^= s << 5;
      const n = s & 7;
      const i = (y * width + x) * 4;
      px[i] = (x * 255) / width + n;
      px[i + 1] = (y * 255) / height;
      px[i + 2] = 128 + 100 * Math.sin((x + y) / 9);
      px[i + 3] = x < width / 2 ? 255 : (y * 255) / height;
    }
  }
  return px;
}

/** The PSNR of 8-bit samples `a` against `b`. */
export function psnr(a, b) {
  assert.equal(a.length, b.length);
  let se = 0;
  for (let i = 0; i < a.length; i++) se += (a[i] - b[i]) ** 2;
  return 10 * Math.log10((255 * 255 * a.length) / se);
}

/** Channel `c` of `n` from interleaved samples. */
export function channel(samples, n, c) {
  return samples.filter((_, i) => i % n === c);
}
