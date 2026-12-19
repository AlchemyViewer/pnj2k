//! The textures' pixels, made from a seed in integer arithmetic alone, so
//! that every platform makes the same bytes.

use crate::{Entry, Kind};

/// The five values every kind makes of a pixel: red, green, blue, alpha,
/// and a channel of data for textures of five components.
type Texel = [u8; 5];

/// A 32-bit hash of a lattice point and a seed.
fn hash(x: u32, y: u32, seed: u32) -> u32 {
    let mut h =
        x.wrapping_mul(0x8da6_b343) ^ y.wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f);
    h ^= h >> 16;
    h = h.wrapping_mul(0x7feb_352d);
    h ^= h >> 15;
    h = h.wrapping_mul(0x846c_a68b);
    h ^ (h >> 16)
}

/// Draws from a seed: splitmix64.
#[derive(Clone, Debug)]
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number from `lo` to `hi`, both included.
    fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.next() % u64::from(hi - lo + 1)) as u32
    }

    fn colour(&mut self) -> [u32; 3] {
        let x = self.next();
        [x as u8, (x >> 8) as u8, (x >> 16) as u8].map(u32::from)
    }
}

/// `t` of 0 to 65,536 eased in and out, in the same units.
fn smooth(t: u32) -> u32 {
    let t = u64::from(t);
    ((t * t * (3 * 65_536 - 2 * t)) >> 32) as u32
}

/// `a` to `b` by `t` of 65,536.
fn lerp(a: u32, b: u32, t: u32) -> u32 {
    ((u64::from(a) * u64::from(65_536 - t) + u64::from(b) * u64::from(t)) >> 16) as u32
}

/// Value noise of lattice cells `cell` pixels wide: 0 to 65,535.
fn noise(x: u32, y: u32, cell: u32, seed: u32) -> u32 {
    let (cx, cy) = (x / cell, y / cell);
    let fx = smooth((x % cell) * 65_536 / cell);
    let fy = smooth((y % cell) * 65_536 / cell);
    let v = |i: u32, j: u32| hash(cx + i, cy + j, seed) >> 16;
    let top = lerp(v(0, 0), v(1, 0), fx);
    let bottom = lerp(v(0, 1), v(1, 1), fx);
    lerp(top, bottom, fy)
}

/// Noise of `octaves` octaves from cells `cell` pixels wide, each octave's
/// cells half the last's and its weight half: 0 to 65,535, stretched about
/// its middle so that it reaches near both ends.
fn fbm(x: u32, y: u32, cell: u32, octaves: u32, seed: u32) -> u32 {
    let (mut sum, mut total, mut weight, mut cell) = (0u64, 0u64, 1u64 << 16, cell.max(1));
    for o in 0..octaves {
        sum += u64::from(noise(x, y, cell, seed.wrapping_add(o * 7919))) * weight;
        total += weight;
        weight /= 2;
        cell = (cell / 2).max(1);
    }
    let v = (sum / total) as i64;
    (32_768 + (v - 32_768) * 2).clamp(0, 65_535) as u32
}

/// The integer square root of `v`, rounded down.
fn isqrt(v: u64) -> u64 {
    if v < 2 {
        return v;
    }
    let mut x = 1u64 << (64 - v.leading_zeros()).div_ceil(2);
    loop {
        let y = u64::midpoint(x, v / x);
        if y >= x {
            return x;
        }
        x = y;
    }
}

/// A colour scaled by `shade` of 65,536.
fn shaded(c: [u32; 3], shade: u32) -> [u32; 3] {
    c.map(|v| ((v * shade) >> 16).min(255))
}

/// The pixels of `entry`, interleaved, its channels each pixel: grey
/// where it has one or two (and alpha second), else red, green and blue,
/// then alpha and a fifth channel of data.
#[must_use]
pub fn pixels(entry: &Entry) -> Vec<u8> {
    let (w, h) = (entry.width, entry.height);
    let field = Field::new(entry);
    let channels = usize::from(entry.channels);
    let mut out = Vec::with_capacity(w as usize * h as usize * channels);
    for y in 0..h {
        for x in 0..w {
            let t = field.texel(x, y);
            match channels {
                1 | 2 => {
                    let [r, g, b, a, _] = t.map(u32::from);
                    let grey = ((r * 77 + g * 150 + b * 29 + 128) >> 8) as u8;
                    out.push(grey);
                    if channels == 2 {
                        out.push(a as u8);
                    }
                }
                n => out.extend_from_slice(&t[..n]),
            }
        }
    }
    out
}

/// What a kind draws from: its parameters drawn from the entry's seed,
/// and the height field of a normal map.
struct Field {
    kind: Kind,
    seed: u32,
    width: u32,
    height: u32,
    /// A cell of the coarsest noise, in pixels: a quarter of the shorter
    /// side, at least 2.
    cell: u32,
    colours: [[u32; 3]; 3],
    /// Mortar lines every so many pixels across and down, or none.
    bricks: Option<(u32, u32)>,
    shapes: Vec<Shape>,
    /// The cut-off of a mask's noise, of 65,535.
    cut: u32,
    heights: Vec<u32>,
}

/// A flat shape a graphic draws: a rectangle, or the disc inside it.
struct Shape {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    disc: bool,
    colour: [u32; 3],
    alpha: u32,
}

impl Field {
    fn new(entry: &Entry) -> Self {
        let mut rng = Rng((u64::from(entry.seed) << 20) ^ 0x5eed);
        let (w, h) = (entry.width, entry.height);
        let short = w.min(h);
        let cell = (short / 4).max(2);
        let colours = [rng.colour(), rng.colour(), rng.colour()];
        let bricks = (rng.range(0, 2) == 0 && short >= 32).then(|| {
            let bw = (w / rng.range(4, 10)).max(4);
            (bw, (bw / 2).max(2))
        });
        let mut shapes = Vec::new();
        if entry.kind == Kind::Graphic {
            for _ in 0..rng.range(3, 9) {
                let x0 = rng.range(0, w - 1);
                let y0 = rng.range(0, h - 1);
                let x1 = (x0 + rng.range(1, (w / 2).max(1))).min(w);
                let y1 = (y0 + rng.range(1, (h / 2).max(1))).min(h);
                shapes.push(Shape {
                    x0,
                    y0,
                    x1,
                    y1,
                    disc: rng.range(0, 1) == 1,
                    colour: rng.colour(),
                    alpha: rng.range(128, 255),
                });
            }
        }
        let cut = rng.range(24_000, 40_000);
        let seed = rng.next() as u32;
        let heights = if entry.kind == Kind::Normal {
            let mut v = Vec::with_capacity(w as usize * h as usize);
            for y in 0..h {
                for x in 0..w {
                    v.push(fbm(x, y, cell, 3, seed));
                }
            }
            v
        } else {
            Vec::new()
        };
        Self {
            kind: entry.kind,
            seed,
            width: w,
            height: h,
            cell,
            colours,
            bricks,
            shapes,
            cut,
            heights,
        }
    }

    /// The fifth channel's data: coarse noise of its own.
    fn data(&self, x: u32, y: u32) -> u8 {
        (fbm(x, y, self.cell, 3, self.seed ^ 0xda7a) >> 8) as u8
    }

    /// A photograph's colour: two colours mixed by coarse noise, shaded by
    /// finer noise, with mortar lines where it has bricks.
    fn photo(&self, x: u32, y: u32) -> [u32; 3] {
        let mix = fbm(x, y, self.cell, 5, self.seed);
        let base = std::array::from_fn(|c| lerp(self.colours[0][c], self.colours[1][c], mix));
        let mut shade = 40_000 + fbm(x, y, (self.cell / 4).max(2), 4, self.seed ^ 0x51ade) * 2 / 5;
        if let Some((bw, bh)) = self.bricks {
            let row = y / bh;
            let offset = if row % 2 == 1 { bw / 2 } else { 0 };
            if y.is_multiple_of(bh) || (x + offset).is_multiple_of(bw) {
                shade = shade * 3 / 5;
            }
        }
        shaded(base, shade)
    }

    /// Soft alpha: a radial falloff from the middle, roughened by noise.
    fn soft_alpha(&self, x: u32, y: u32) -> u32 {
        let (cx, cy) = (i64::from(self.width / 2), i64::from(self.height / 2));
        let (dx, dy) = (i64::from(x) - cx, i64::from(y) - cy);
        let r = isqrt((dx * dx * cy * cy + dy * dy * cx * cx) as u64) as i64;
        let reach = (cx * cy).max(1);
        let fall = (255 - r * 255 / reach).clamp(0, 255);
        let rough = i64::from(fbm(x, y, (self.cell / 2).max(2), 3, self.seed ^ 0xa1fa) >> 10) - 32;
        (fall + rough).clamp(0, 255) as u32
    }

    fn texel(&self, x: u32, y: u32) -> Texel {
        let (rgb, alpha) = match self.kind {
            Kind::Photo => (self.photo(x, y), self.soft_alpha(x, y)),
            Kind::Cutout => {
                let leaf = fbm(x, y, self.cell, 4, self.seed ^ 0xc07) > self.cut;
                (self.photo(x, y), if leaf { 255 } else { 0 })
            }
            Kind::Blend => {
                let cloud = fbm(x, y, self.cell, 4, self.seed ^ 0xb1e) >> 8;
                (self.photo(x, y), cloud)
            }
            Kind::Normal => self.normal(x, y),
            Kind::Graphic => self.graphic(x, y),
            Kind::Mask => {
                let v = fbm(x, y, self.cell, 4, self.seed) >> 8;
                ([v; 3], self.soft_alpha(x, y))
            }
            Kind::Flat => {
                // Within four code values of the colour, varying over the
                // whole texture rather than from pixel to pixel.
                let wobble = |c: u32, k: u32| {
                    (c + (fbm(x, y, self.cell * 2, 2, self.seed ^ k) >> 13))
                        .saturating_sub(4)
                        .min(255)
                };
                let [r, g, b] = self.colours[0];
                let alpha = 255 - (fbm(x, y, self.cell * 2, 2, self.seed) >> 13);
                ([wobble(r, 1), wobble(g, 2), wobble(b, 3)], alpha)
            }
            Kind::Strip => {
                let (along, length) = if self.width >= self.height {
                    (x, self.width)
                } else {
                    (y, self.height)
                };
                let t = along * 65_536 / length.max(1);
                let rgb = std::array::from_fn(|c| {
                    let v = lerp(self.colours[0][c], self.colours[2][c], t);
                    (v + (hash(x, y, self.seed) >> 30)).min(255)
                });
                (rgb, 255 - (t >> 9))
            }
        };
        let [r, g, b] = rgb.map(|v| v.min(255) as u8);
        [r, g, b, alpha.min(255) as u8, self.data(x, y)]
    }

    /// A normal map of the height field, and the height as alpha.
    fn normal(&self, x: u32, y: u32) -> ([u32; 3], u32) {
        let (w, h) = (self.width, self.height);
        let at = |x: u32, y: u32| i64::from(self.heights[(y * w + x) as usize]);
        let dx = at((x + 1).min(w - 1), y) - at(x.saturating_sub(1), y);
        let dy = at(x, (y + 1).min(h - 1)) - at(x, y.saturating_sub(1));
        // Slopes of 65,536 a sample across one lattice cell's width, as
        // vectors of a length of about 4,096 when flat.
        let scale = i64::from(self.cell) * 8;
        let (nx, ny, nz) = (-dx * scale / 128, -dy * scale / 128, 4_096i64);
        let len = isqrt((nx * nx + ny * ny + nz * nz) as u64).max(1) as i64;
        let to = |v: i64| (128 + v * 127 / len).clamp(0, 255) as u32;
        ([to(nx), to(ny), to(nz)], (at(x, y) >> 8) as u32)
    }

    /// A graphic: a background, flat shapes over it, and rows of glyphs.
    fn graphic(&self, x: u32, y: u32) -> ([u32; 3], u32) {
        let mut colour = self.colours[0];
        let mut alpha = 255;
        for s in &self.shapes {
            if x < s.x0 || x >= s.x1 || y < s.y0 || y >= s.y1 {
                continue;
            }
            if s.disc {
                let (rx, ry) = (i64::from(s.x1 - s.x0), i64::from(s.y1 - s.y0));
                let (dx, dy) = (
                    2 * i64::from(x - s.x0) - rx + 1,
                    2 * i64::from(y - s.y0) - ry + 1,
                );
                if dx * dx * ry * ry + dy * dy * rx * rx > rx * rx * ry * ry {
                    continue;
                }
            }
            colour = s.colour;
            alpha = s.alpha;
        }
        // Glyphs of 5 by 7 cells, each cell `scale` pixels, on every other
        // row of glyphs in the middle third.
        let scale = (self.height / 48).max(1);
        let (gx, gy) = (x / (6 * scale), y / (9 * scale));
        let (cx, cy) = ((x / scale) % 6, (y / scale) % 9);
        let band = y >= self.height / 3 && y < self.height * 2 / 3 && gy % 2 == 0;
        if band && cx < 5 && cy < 7 && hash(gx, gy * 35 + cy * 5 + cx, self.seed) >> 31 == 1 {
            colour = self.colours[2];
            alpha = 255;
        }
        (colour, alpha)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_roots_round_down() {
        for v in 0..10_000u64 {
            let r = isqrt(v);
            assert!(r * r <= v && (r + 1) * (r + 1) > v, "{v}");
        }
        assert_eq!(
            isqrt(u64::from(u32::MAX) * u64::from(u32::MAX)),
            u64::from(u32::MAX)
        );
    }

    #[test]
    fn noise_stays_in_its_range() {
        for (x, y) in [(0, 0), (5, 9), (1023, 2047), (u32::MAX / 4, 77)] {
            for cell in [1, 2, 3, 64, 512] {
                assert!(noise(x, y, cell, 7) <= 65_535);
                assert!(fbm(x, y, cell, 5, 7) <= 65_535);
            }
        }
    }
}
