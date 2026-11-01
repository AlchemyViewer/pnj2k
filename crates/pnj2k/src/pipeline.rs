//! The line-based decode of a tile-component (T.800 Annex F, organised as
//! Chrysafis and Ortega's line-based transform).
//!
//! Each subband is a [`Strip`]: one row of code-blocks at a time, decoded
//! by Tier-1 when the transform first needs a line of it. Each level of the
//! inverse transform is a [`Level`]: it synthesises the resolution above it
//! one line at a time, pulling lines from the level below and from its
//! three subbands, and keeps the few lines its vertical lifting steps still
//! need in a ring. A [`Chain`] of levels, rooted at the resolution asked
//! for, hands out that resolution's lines in order, so the working set is a
//! row of code-blocks a subband and a few lines a level, never a plane, and
//! nothing of the levels and subbands above the resolution asked for is
//! made.
//!
//! Horizontally a line is synthesised as two halves, the low-pass samples
//! and the high-pass, each step updating one half from the other read at
//! two offsets; the halves are interleaved at the end. Symmetric extension
//! (F.3.7) fills a margin on either side of each half beforehand.
//! Vertically, extension is only a reflected line index.
//!
//! The 9/7's scaling factor K is folded into the subbands' dequantisation
//! wherever the subband is decoded, and applied to the level below's lines
//! as they enter a level, so that every level's output has unit gain and a
//! decode at reduced resolution needs no rescaling.

use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::codestream::Rect;
use crate::error::Warnings;
use crate::tier1::{self, Block, MAX_PLANES};
use crate::tile::{Band, CodeBlock, Contribution, Orient, Tile};
use crate::transform::kernels::{self, FIX, K};
use crate::transform::vector;
use crate::{Error, Warning};
use fearless_simd::Level as Isa;

/// A sample type the synthesis runs in.
pub(crate) trait Lane: Copy + Default + Debug + Send + Sync + 'static {}

impl Lane for i16 {}
impl Lane for i32 {}
impl Lane for f32 {}

/// A sample type and wavelet's kernels.
pub(crate) struct Ops<T: 'static> {
    /// The lifting steps in order: even samples are updated by the first
    /// and third, odd ones by the second and fourth.
    pub(crate) steps: &'static [Step<T>],
    /// Multiplies a line by a factor between 1 and 2.
    pub(crate) scale: fn(Isa, &mut [T], f32),
    /// Dequantises a row of the specialised Tier-1 decoder's samples.
    pub(crate) transfer: fn(Isa, &mut [T], &[u32], f32),
    /// Interleaves a line's halves.
    pub(crate) interleave: fn(Isa, &mut [T], &[T], &[T], bool),
    /// Dequantises a sample of the generic decoder: its magnitude at twice
    /// its value, its sign, and the factor, as `transfer` does.
    pub(crate) sample: fn(u64, bool, f32) -> T,
    /// Synthesis of a line of one odd-indexed sample (F.3.7).
    pub(crate) lone: fn(T) -> T,
    /// Brings odd samples held at half their value back after a
    /// direction's last step.
    pub(crate) restore: fn(Isa, &mut [T]),
    /// Whether odd samples are held at half their value through the steps.
    pub(crate) odd_half: bool,
    /// Whether this is the reversible wavelet.
    pub(crate) reversible: bool,
}

/// A lifting step: a line updated from the sum of two others.
pub(crate) type Step<T> = fn(Isa, &mut [T], &[T], &[T]);

fn sample_rev_i16(m: u64, neg: bool, _: f32) -> i16 {
    let v = (m >> 1).min(i16::MAX as u64) as i16;
    if neg { -v } else { v }
}

fn sample_rev_i32(m: u64, neg: bool, _: f32) -> i32 {
    let v = (m >> 1).min(i32::MAX as u64) as i32;
    if neg { -v } else { v }
}

fn halve_i16(v: i16) -> i16 {
    v / 2
}

fn halve_i32(v: i32) -> i32 {
    v / 2
}

fn same<T>(v: T) -> T {
    v
}

pub(crate) static REV_I16: Ops<i16> = Ops {
    steps: &[vector::rev_update_i16, vector::rev_predict_i16],
    scale: |_, _, _| {},
    transfer: |_, out, mags, f| kernels::transfer_rev_i16(out, mags, f),
    interleave: vector::interleave_i16,
    sample: sample_rev_i16,
    lone: halve_i16,
    restore: |_, _| {},
    odd_half: false,
    reversible: true,
};

pub(crate) static REV_I32: Ops<i32> = Ops {
    steps: &[
        |_, x, a, b| kernels::rev_update_i32(x, a, b),
        |_, x, a, b| kernels::rev_predict_i32(x, a, b),
    ],
    scale: |_, _, _| {},
    transfer: |_, out, mags, f| kernels::transfer_rev_i32(out, mags, f),
    interleave: |_, out, lo, hi, first| kernels::interleave(out, lo, hi, first),
    sample: sample_rev_i32,
    lone: halve_i32,
    restore: |_, _| {},
    odd_half: false,
    reversible: true,
};

pub(crate) static IRR_I16: Ops<i16> = Ops {
    steps: &[
        vector::delta_i16,
        vector::gamma_i16,
        vector::beta_i16,
        vector::alpha_i16,
    ],
    scale: vector::scale_i16,
    transfer: vector::transfer_i16,
    interleave: vector::interleave_i16,
    sample: kernels::dequantise_i16,
    lone: same,
    restore: vector::double_i16,
    odd_half: true,
    reversible: false,
};

pub(crate) static IRR_F32: Ops<f32> = Ops {
    steps: &[
        vector::delta_f32,
        vector::gamma_f32,
        vector::beta_f32,
        vector::alpha_f32,
    ],
    scale: vector::scale_f32,
    transfer: vector::transfer_f32,
    interleave: vector::interleave_f32,
    sample: kernels::dequantise_f32,
    lone: same,
    restore: |_, _| {},
    odd_half: false,
    reversible: false,
};

/// Samples reserved before each half-line, at least [`MARGIN`].
const PAD: usize = 8;
/// The extension's margin on either side of a half-line, in samples.
const MARGIN: isize = 4;
/// Lines a level keeps.
const RING: usize = 8;

/// What decoding a tile-component's code-blocks needs, a strip at a time
/// or a tile decoded whole.
pub(crate) struct Ctx<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) tile: &'a Tile,
    pub(crate) tile_index: u32,
    pub(crate) t1: &'a mut tier1::Decoder,
    pub(crate) gather: &'a mut Vec<Contribution>,
    pub(crate) w: &'a mut Warnings,
    /// Layers a decode takes.
    pub(crate) layers: u16,
    pub(crate) cancel: Option<&'a AtomicBool>,
    /// The instruction set the kernels use.
    pub(crate) level: Isa,
}

impl Ctx<'_> {
    pub(crate) fn cancelled(&self) -> Result<(), Error> {
        if self.cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Decodes code-block `cb` of `band` with Tier-1, under a
    /// region-of-interest shift of `roi` and code-block style `style`,
    /// giving whether it did: a block with no pass in the layers the
    /// decode takes, or no bit-plane, is left undecoded, its coefficients
    /// all zero. Its coefficients are then read with
    /// [`coefficient`](Self::coefficient).
    pub(crate) fn decode_block(
        &mut self,
        band: &Band,
        cb: &CodeBlock,
        roi: u32,
        style: u8,
    ) -> Result<bool, Error> {
        self.cancelled()?;
        self.gather.clear();
        let mut passes = 0u32;
        if cb.passes > 0 {
            for c in self.tile.block_contributions(cb) {
                if c.layer >= self.layers {
                    break;
                }
                passes += u32::from(c.passes);
                self.gather.push(*c);
            }
        }
        let planes = band.mb + roi as i32 - i32::from(cb.zero_planes);
        if passes == 0 || planes <= 0 {
            return Ok(false);
        }
        if planes as u32 > MAX_PLANES {
            return Err(Error::Unsupported("code-blocks of more than 62 bit-planes"));
        }
        let blk = Block {
            width: cb.rect.width(),
            height: cb.rect.height(),
            orient: band.orient,
            style,
            planes: planes as u32,
            contributions: self.gather,
        };
        let faults = self.t1.decode(self.data, &blk);
        let tile = self.tile_index;
        if faults.marker {
            self.w.push(Warning::MarkerInCodeBlock { tile })?;
        }
        if faults.too_many_passes {
            self.w.push(Warning::TooManyPasses { tile })?;
        }
        if faults.segmentation {
            self.w.push(Warning::BadSegmentationSymbol { tile })?;
        }
        Ok(true)
    }

    /// Coefficient `(x, y)` of the block last decoded under a
    /// region-of-interest shift of `roi`: its magnitude at twice its value,
    /// and whether it is negative.
    #[inline]
    pub(crate) fn coefficient(&self, x: usize, y: usize, roi: u32) -> (u64, bool) {
        let (mut m, neg) = self.t1.coefficient(x, y);
        // A coefficient of the region, at least 2^roi, comes back down by
        // the shift (H.1). Its half bit marks the last plane decoded, and
        // where decoding went below plane `roi` it falls below the shift
        // and is dropped: such a coefficient is reconstructed at the bottom
        // of its interval rather than the middle, the decoder's choice of r
        // that E.1.1.2 leaves it.
        if roi > 0 && roi < 63 && m >> (roi + 1) != 0 {
            m >>= roi;
        }
        (m, neg)
    }
}

/// A subband, one row of code-blocks at a time.
#[derive(Debug, Default)]
struct Strip<T> {
    band: Band,
    /// Bit-planes added by the region of interest shift.
    roi: u32,
    style: u8,
    /// The dequantisation factor a magnitude at twice its value takes,
    /// in the `f32` both Tier-1 decoders' samples are dequantised in.
    factor: f32,
    width: usize,
    stride: usize,
    samples: Vec<T>,
    /// The subband rows the strip holds.
    y0: u32,
    y1: u32,
    /// The next row of code-blocks to decode.
    next: u32,
}

impl<T: Lane> Strip<T> {
    fn setup(&mut self, band: Band, roi: u32, style: u8, factor: f64) {
        self.band = band;
        self.roi = roi;
        self.style = style;
        self.factor = factor as f32;
        self.width = band.rect.width() as usize;
        self.stride = self.width;
        self.y0 = band.rect.y0;
        self.y1 = band.rect.y0;
        self.next = 0;
    }

    /// Subband row `v`.
    fn row(&mut self, v: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        if self.width == 0 {
            return Ok(&[]);
        }
        while v >= self.y1 && self.next < self.band.bh {
            self.decode_row(ops, ctx)?;
        }
        debug_assert!(v >= self.y0 && v < self.y1, "row {v} outside the strip");
        let i = (v.saturating_sub(self.y0) as usize).min((self.y1 - self.y0) as usize - 1);
        Ok(&self.samples[i * self.stride..i * self.stride + self.width])
    }

    /// Decodes the next row of code-blocks into the strip.
    fn decode_row(&mut self, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<(), Error> {
        let band = self.band;
        let k = self.next;
        self.next += 1;
        let ycb = u32::from(band.ycb);
        let y0 = ((band.by0 + k) << ycb).max(band.rect.y0);
        let y1 = ((u64::from(band.by0 + k) + 1) << ycb).min(u64::from(band.rect.y1)) as u32;
        self.y0 = y0;
        self.y1 = y1;
        let rows = (y1 - y0) as usize;
        if self.samples.len() < rows * self.stride {
            self.samples.resize(rows * self.stride, T::default());
        }
        let first = (band.blocks + k * band.bw) as usize;
        let tile = ctx.tile;
        for cb in &tile.blocks[first..first + band.bw as usize] {
            let ox = (cb.rect.x0 - band.rect.x0) as usize;
            let oy = (cb.rect.y0 - y0) as usize;
            let (bw, bh) = (cb.rect.width() as usize, cb.rect.height() as usize);
            if !ctx.decode_block(&band, cb, self.roi, self.style)? {
                for y in oy..oy + bh {
                    let row = y * self.stride + ox;
                    self.samples[row..row + bw].fill(T::default());
                }
                continue;
            }
            let roi = self.roi;
            if roi == 0 && ctx.t1.fast_used() {
                for y in 0..bh {
                    let row = (oy + y) * self.stride + ox;
                    (ops.transfer)(
                        ctx.level,
                        &mut self.samples[row..row + bw],
                        ctx.t1.fast_row(y),
                        self.factor,
                    );
                }
            } else {
                for y in 0..bh {
                    let row = (oy + y) * self.stride + ox;
                    for x in 0..bw {
                        let (m, neg) = ctx.coefficient(x, y, roi);
                        self.samples[row + x] = (ops.sample)(m, neg, self.factor);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Index `i` reflected into `lo..hi` (PSE_O, F.3.7); `hi - lo` at least 2.
fn reflect(i: i64, lo: i64, hi: i64) -> i64 {
    let n = hi - lo;
    let period = 2 * (n - 1);
    let m = (i - lo).rem_euclid(period);
    lo + if m >= n { period - m } else { m }
}

/// One level of synthesis: the resolution `rect`, from the level below and
/// three subbands.
#[derive(Debug, Default)]
struct Level<T> {
    rect: Rect,
    width: usize,
    stride: usize,
    ring: Vec<T>,
    /// The line each ring slot holds, or `u32::MAX`.
    held: [u32; RING],
    /// The lifting steps each slot's line has had.
    stage: [u8; RING],
    lo: Vec<T>,
    hi: Vec<T>,
    /// The factor lines from the level below take as they enter.
    below_factor: f32,
}

impl<T: Lane> Level<T> {
    fn setup(&mut self, rect: Rect, below_factor: f32) {
        self.rect = rect;
        self.width = rect.width() as usize;
        self.stride = self.width;
        if self.ring.len() < RING * self.stride {
            self.ring.resize(RING * self.stride, T::default());
        }
        let half = PAD + self.width.div_ceil(2) + MARGIN as usize;
        if self.lo.len() < half {
            self.lo.resize(half, T::default());
            self.hi.resize(half, T::default());
        }
        self.held = [u32::MAX; RING];
        self.stage = [0; RING];
        self.below_factor = below_factor;
    }

    fn line(&self, slot: usize) -> &[T] {
        &self.ring[slot * self.stride..slot * self.stride + self.width]
    }

    /// The stage at which line `y` is final.
    fn last_stage(&self, y: u32, ops: &Ops<T>) -> u8 {
        if self.rect.height() < 2 {
            0
        } else {
            ops.steps.len() as u8 - u8::from(y.is_multiple_of(2))
        }
    }

    /// Synthesises a line horizontally from its low-pass half `lo` and
    /// high-pass half `hi`, already in the halves' buffers, into `slot`.
    fn horizontal(&mut self, slot: usize, ops: &Ops<T>, level: Isa) {
        let n = self.width;
        let x0 = i64::from(self.rect.x0);
        let x1 = i64::from(self.rect.x1);
        let even_first = x0 % 2 == 0;
        let nl = (x1 + 1) / 2 - (x0 + 1) / 2;
        let nh = n as i64 - nl;
        let out = slot * self.stride;
        if n == 0 {
            return;
        }
        if n == 1 {
            self.ring[out] = if even_first {
                self.lo[PAD]
            } else {
                (ops.lone)(self.hi[PAD])
            };
            return;
        }
        // The halves' first positions, and the extension's margins.
        let xl = x0 + i64::from(!even_first);
        let xh = x0 + i64::from(even_first);
        for (half, first, count) in [(&mut self.lo, xl, nl), (&mut self.hi, xh, nh)] {
            for i in (-MARGIN..0).chain(count as isize..count as isize + MARGIN) {
                let p = reflect(first + 2 * i as i64, x0, x1);
                half[(PAD as isize + i) as usize] = half[PAD + ((p - first) / 2) as usize];
            }
        }
        for (s, step) in ops.steps.iter().enumerate() {
            let s = s as i64 + 1;
            // Positions this step updates: of its parity, within
            // x0 - 4 + s..x1 + 4 - s.
            let (lo, hi) = (x0 - 4 + s, x1 + 4 - s);
            let updates_even = s % 2 == 1;
            let first = if updates_even { xl } else { xh };
            let i0 = (lo - first).div_euclid(2) + i64::from((lo - first).rem_euclid(2) != 0);
            let i1 = (hi - first + 1).div_euclid(2);
            if i1 <= i0 {
                continue;
            }
            // The other half's offset: the neighbour before is at
            // index i - 1 when this half starts first, else at i.
            let off = if updates_even == even_first { -1 } else { 0 };
            let (x, other) = if updates_even {
                (&mut self.lo, &self.hi)
            } else {
                (&mut self.hi, &self.lo)
            };
            let len = (i1 - i0) as usize;
            let xs = (PAD as i64 + i0) as usize;
            let os = (PAD as i64 + i0 + off) as usize;
            step(
                level,
                &mut x[xs..xs + len],
                &other[os..os + len],
                &other[os + 1..os + 1 + len],
            );
        }
        (ops.restore)(level, &mut self.hi[PAD..PAD + nh as usize]);
        (ops.interleave)(
            level,
            &mut self.ring[out..out + n],
            &self.lo[PAD..PAD + nl as usize],
            &self.hi[PAD..PAD + nh as usize],
            even_first,
        );
    }
}

/// The subbands and levels of one tile-component, rooted at the resolution
/// a decode asks for.
#[derive(Debug, Default)]
pub(crate) struct Chain<T: 'static> {
    /// The levels in use come first; the rest are kept for later decodes.
    levels: Vec<Level<T>>,
    level_count: usize,
    /// The lowest resolution's subband, then each level's three.
    strips: Vec<Strip<T>>,
    /// The resolution handed out.
    rect: Rect,
}

/// How a tile-component is decoded.
pub(crate) struct Setup<'a> {
    pub(crate) tile: &'a Tile,
    pub(crate) comp: usize,
    /// The resolution to hand out.
    pub(crate) top: u8,
    pub(crate) precision: u8,
    pub(crate) roi: u8,
    pub(crate) style: u8,
}

impl<T: Lane> Chain<T> {
    /// Lays the chain out for a tile-component.
    pub(crate) fn setup(&mut self, s: &Setup<'_>, ops: &Ops<T>, fixed: bool) {
        let res = s.tile.comp_resolutions(s.comp);
        let top = usize::from(s.top);
        self.level_count = top;
        if self.levels.len() < top {
            self.levels.resize_with(top, Level::default);
        }
        let strips = 1 + 3 * top;
        if self.strips.len() < strips {
            self.strips.resize_with(strips, Strip::default);
        }
        self.rect = res[top].rect;
        // Each level's factors for its even and odd lines in each
        // direction: the 9/7's K and 1 / K, or for a line of one sample,
        // 1 and the halving F.3.7 gives it.
        let half = if ops.odd_half { 0.5 } else { 1.0 };
        let factors = |r: &Rect| -> (f64, f64, f64, f64) {
            if ops.reversible {
                return (1.0, 1.0, 1.0, 1.0);
            }
            let dim = |n: u32| if n >= 2 { (K, half / K) } else { (1.0, 0.5) };
            let (he, ho) = dim(r.width());
            let (ve, vo) = dim(r.height());
            (he, ho, ve, vo)
        };
        // Magnitudes are at twice their value; 16-bit samples carry the
        // fixed point's fraction bits for the component's range.
        let unit = if fixed {
            (f64::from(FIX) - f64::from(s.precision)).exp2() / 2.0
        } else {
            0.5
        };
        let roi = u32::from(s.roi);
        let bands = s.tile.res_bands(&res[0]);
        let ll_factor = if top >= 1 {
            let (he, _, ve, _) = factors(&res[1].rect);
            he * ve
        } else {
            1.0
        };
        self.strips[0].setup(bands[0], roi, s.style, bands[0].step * unit * ll_factor);
        for (r, level) in res.iter().enumerate().take(top + 1).skip(1) {
            let (he, ho, ve, vo) = factors(&level.rect);
            let bands = s.tile.res_bands(level);
            for (b, band) in bands.iter().enumerate() {
                let f = match band.orient {
                    Orient::Hl => ho * ve,
                    Orient::Lh => he * vo,
                    Orient::Hh => ho * vo,
                    Orient::Ll => 1.0,
                };
                self.strips[1 + 3 * (r - 1) + b].setup(*band, roi, s.style, band.step * unit * f);
            }
            let below = if r == 1 { 1.0 } else { he * ve };
            self.levels[r - 1].setup(level.rect, below as f32);
        }
    }

    /// The resolution's area.
    pub(crate) fn rect(&self) -> Rect {
        self.rect
    }

    /// Line `y` of the resolution handed out. Lines must be asked for in
    /// order.
    pub(crate) fn line(&mut self, y: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        let n = self.level_count;
        if n == 0 {
            return self.strips[0].row(y, ops, ctx);
        }
        let slot = pull(&mut self.levels[..n], &mut self.strips, n - 1, y, ops, ctx)?;
        Ok(self.levels[n - 1].line(slot))
    }
}

/// Makes line `y` of level `j` final, giving its ring slot.
fn pull<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: u32,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<usize, Error> {
    let stage = levels[j].last_stage(y, ops);
    ensure(levels, strips, j, i64::from(y), stage, ops, ctx)
}

/// Brings line `y` of level `j`, reflected into the level, to `stage`
/// lifting steps, giving its ring slot.
fn ensure<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: i64,
    stage: u8,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<usize, Error> {
    let rect = levels[j].rect;
    let (y0, y1) = (i64::from(rect.y0), i64::from(rect.y1));
    let y = if y1 - y0 >= 2 { reflect(y, y0, y1) } else { y0 } as u32;
    let slot = y as usize % RING;
    if levels[j].held[slot] != y {
        load(levels, strips, j, y, ops, ctx)?;
    }
    while levels[j].stage[slot] < stage {
        let have = levels[j].stage[slot];
        let next = if have == 0 {
            2 - u8::from(y.is_multiple_of(2))
        } else {
            have + 2
        };
        let a = ensure(levels, strips, j, i64::from(y) - 1, next - 1, ops, ctx)?;
        let b = ensure(levels, strips, j, i64::from(y) + 1, next - 1, ops, ctx)?;
        let lv = &mut levels[j];
        let (s, width) = (lv.stride, lv.width);
        let (x, a, b) = three(&mut lv.ring, s, slot, a, b);
        let (x, a, b) = (&mut x[..width], &a[..width], &b[..width]);
        ops.steps[usize::from(next) - 1](ctx.level, x, a, b);
        if usize::from(next) == ops.steps.len() {
            (ops.restore)(ctx.level, x);
        }
        lv.stage[slot] = next;
    }
    Ok(slot)
}

/// The ring's slot `x` mutably and slots `a` and `b` shared, `x` distinct
/// from both.
fn three<T>(ring: &mut [T], stride: usize, x: usize, a: usize, b: usize) -> (&mut [T], &[T], &[T]) {
    debug_assert!(x != a && x != b);
    let (before, rest) = ring.split_at_mut(x * stride);
    let (xs, after) = rest.split_at_mut(stride);
    let (before, after) = (&*before, &*after);
    let slot = |i: usize| -> std::ops::Range<usize> {
        if i < x {
            i * stride..(i + 1) * stride
        } else {
            (i - x - 1) * stride..(i - x) * stride
        }
    };
    let a = if a < x {
        &before[slot(a)]
    } else {
        &after[slot(a)]
    };
    let b = if b < x {
        &before[slot(b)]
    } else {
        &after[slot(b)]
    };
    (xs, a, b)
}

/// Loads line `y` of level `j`: its two halves from the level below or the
/// subbands, synthesised horizontally.
fn load<T: Lane>(
    levels: &mut [Level<T>],
    strips: &mut [Strip<T>],
    j: usize,
    y: u32,
    ops: &Ops<T>,
    ctx: &mut Ctx<'_>,
) -> Result<(), Error> {
    let (below, rest) = levels.split_at_mut(j);
    let lv = &mut rest[0];
    let slot = y as usize % RING;
    lv.held[slot] = y;
    lv.stage[slot] = 0;
    let v = y / 2;
    let x0 = lv.rect.x0;
    let nl = (lv.rect.x1.div_ceil(2) - x0.div_ceil(2)) as usize;
    let nh = lv.width - nl;
    // This level's subbands, HL, LH and HH, follow those below it.
    let (strips_low, own) = strips.split_at_mut(1 + 3 * j);
    if y.is_multiple_of(2) {
        if j == 0 {
            let row = strips_low[0].row(v, ops, ctx)?;
            lv.lo[PAD..PAD + nl].copy_from_slice(&row[..nl]);
        } else {
            let s = pull(below, strips_low, j - 1, v, ops, ctx)?;
            lv.lo[PAD..PAD + nl].copy_from_slice(&below[j - 1].line(s)[..nl]);
            if lv.below_factor != 1.0 {
                (ops.scale)(ctx.level, &mut lv.lo[PAD..PAD + nl], lv.below_factor);
            }
        }
        let row = own[0].row(v, ops, ctx)?;
        lv.hi[PAD..PAD + nh].copy_from_slice(&row[..nh]);
    } else {
        let row = own[1].row(v, ops, ctx)?;
        lv.lo[PAD..PAD + nl].copy_from_slice(&row[..nl]);
        let row = own[2].row(v, ops, ctx)?;
        lv.hi[PAD..PAD + nh].copy_from_slice(&row[..nh]);
    }
    lv.horizontal(slot, ops, ctx.level);
    // A column of one line: an odd line is halved (F.3.7).
    if lv.rect.height() == 1 && y % 2 == 1 {
        let s = slot * lv.stride;
        for v in &mut lv.ring[s..s + lv.width] {
            *v = (ops.lone)(*v);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
