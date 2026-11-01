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
//! row of code-blocks per subband and a few lines per level, never a plane,
//! and nothing of the levels and subbands above the resolution asked for
//! is made.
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
//!
//! A decode of part of the resolution, a window, asks only for the window's
//! lines, and each level synthesises only the columns the level above it
//! needs: the window's at the top, and below each level the samples of the
//! positions four either side of its columns, as far as the lifting steps
//! reach. Every kernel works sample by sample, so a window's samples are
//! those of the whole decode. Strips decode only the code-blocks under
//! their columns, and only the rows of code-blocks that lines are asked
//! of.

use std::fmt::Debug;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::codestream::Rect;
use crate::error::Warnings;
use crate::tier1::{self, Block, MAX_PLANES};
use crate::tile::{Band, CodeBlock, Contribution, Orient, Tile};
use crate::transform::kernels::{self, FIX, K};
use crate::transform::{reflect, vector};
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
    /// Synthesis of a line of one odd-indexed sample (1D_SR, F.3.6).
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

#[cfg(test)]
thread_local! {
    /// Code-blocks Tier-1 has decoded on this thread, for tests of what a
    /// decode skips.
    pub(crate) static BLOCKS_DECODED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Samples reserved before each half-line, at least [`MARGIN`].
const PAD: usize = 8;
/// The extension's margin on either side of a half-line, in samples.
const MARGIN: isize = 4;
/// The lines each level keeps in its ring.
const RING: usize = 8;
/// Lines a level keeps for a window that starts below the resolution's
/// first line. Its first line asks each level below for the lines it
/// needs from the last down, about 18 at most, where the image's first
/// line reflects into a few. Each line's steps wait on its neighbours'
/// earlier ones, so a ring that holds them all lifts each line once, in
/// whatever order lines are asked for; a line lifted again would take
/// neighbours already past the step it needs.
const DEEP_RING: usize = 32;

/// The lines a level `height` lines high keeps in its ring: [`RING`], or
/// [`DEEP_RING`] for a window that starts below the resolution's first
/// line, but no more than the level's lines rounded up to a power of two,
/// which hold every one of them, so that a short level's ring is no larger
/// than the level.
fn ring_slots(height: u32, deep: bool) -> usize {
    let slots = if deep { DEEP_RING } else { RING };
    height
        .checked_next_power_of_two()
        .map_or(slots, |lines| slots.min(lines as usize))
}

/// The most samples the levels of a tile-component hold in their rings and
/// in the halves they lift a line in, for a tile `width` by `height`
/// decoded with `reduce` levels discarded, `deep` where the decode asks
/// for a window. The level synthesising the resolution of `d` discarded
/// levels is at most `width` by `height` halved `d` times, rounding up,
/// and a tile-component has at most 32 levels.
pub(crate) fn line_samples(width: u32, height: u32, reduce: u8, deep: bool) -> u64 {
    let half_margins = (PAD + MARGIN as usize) as u64;
    (u32::from(reduce)..MAX_RESOLUTIONS as u32 - 1)
        .map(|d| {
            let w = u64::from(width).div_ceil(1 << d);
            let h = u64::from(height).div_ceil(1 << d) as u32;
            ring_slots(h, deep) as u64 * w + 2 * (w.div_ceil(2) + half_margins)
        })
        .sum()
}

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
        #[cfg(test)]
        BLOCKS_DECODED.with(|n| n.set(n.get() + 1));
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
    /// The row of code-blocks the strip holds, or `u32::MAX`.
    held: u32,
    /// The subband columns a decode needs; only the code-blocks over them
    /// are decoded.
    cols: (u32, u32),
}

impl<T: Lane> Strip<T> {
    fn setup(&mut self, band: Band, roi: u32, style: u8, factor: f64, cols: (u32, u32)) {
        self.band = band;
        self.roi = roi;
        self.style = style;
        self.factor = factor as f32;
        self.width = band.rect.width() as usize;
        self.stride = self.width;
        self.y0 = band.rect.y0;
        self.y1 = band.rect.y0;
        self.held = u32::MAX;
        self.cols = (cols.0.max(band.rect.x0), cols.1.min(band.rect.x1));
    }

    /// Subband row `v`, its row of code-blocks decoded where the strip
    /// holds another. A decode asks for rows in order but for a few before
    /// the first it needs, so rows of code-blocks it never needs are never
    /// decoded, and one is decoded twice at most.
    fn row(&mut self, v: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        if self.width == 0 {
            return Ok(&[]);
        }
        let band = self.band;
        let k = (v >> band.ycb)
            .saturating_sub(band.by0)
            .min(band.bh.saturating_sub(1));
        if (v < self.y0 || v >= self.y1) && self.held != k {
            self.decode_row(k, ops, ctx)?;
        }
        let i = (v.saturating_sub(self.y0) as usize).min((self.y1 - self.y0) as usize - 1);
        Ok(&self.samples[i * self.stride..i * self.stride + self.width])
    }

    /// Decodes row `k` of code-blocks into the strip.
    fn decode_row(&mut self, k: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<(), Error> {
        let band = self.band;
        self.held = k;
        let ycb = u32::from(band.ycb);
        let y0 = ((band.by0 + k) << ycb).max(band.rect.y0);
        let y1 = ((u64::from(band.by0 + k) + 1) << ycb).min(u64::from(band.rect.y1)) as u32;
        self.y0 = y0;
        self.y1 = y1;
        let rows = (y1 - y0) as usize;
        if self.samples.len() < rows * self.stride {
            self.samples.resize(rows * self.stride, T::default());
        }
        if self.cols.0 >= self.cols.1 {
            return Ok(());
        }
        // The code-blocks over the columns the decode needs.
        let xcb = u32::from(band.xcb);
        let c0 = (self.cols.0 >> xcb).saturating_sub(band.bx0);
        let c1 = (((self.cols.1 - 1) >> xcb).saturating_sub(band.bx0) + 1).min(band.bw);
        let first = (band.blocks + k * band.bw) as usize;
        let tile = ctx.tile;
        for cb in &tile.blocks[first + c0 as usize..first + c1 as usize] {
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

/// One level of synthesis: the resolution `rect`, from the level below and
/// three subbands.
#[derive(Debug, Default)]
struct Level<T> {
    rect: Rect,
    width: usize,
    stride: usize,
    ring: Vec<T>,
    /// The lines the ring holds ([`ring_slots`]).
    slots: usize,
    /// The line each ring slot holds, or `u32::MAX`.
    held: [u32; DEEP_RING],
    /// The lifting steps each slot's line has had.
    stage: [u8; DEEP_RING],
    lo: Vec<T>,
    hi: Vec<T>,
    /// The factor lines from the level below take as they enter.
    below_factor: f32,
    /// The columns a decode needs of this level's lines; only they are
    /// synthesised.
    cols: (u32, u32),
}

impl<T: Lane> Level<T> {
    fn setup(&mut self, rect: Rect, below_factor: f32, cols: (u32, u32), slots: usize) {
        self.rect = rect;
        self.cols = cols;
        self.slots = slots;
        self.width = rect.width() as usize;
        self.stride = self.width;
        if self.ring.len() < slots * self.stride {
            self.ring.resize(slots * self.stride, T::default());
        }
        let half = PAD + self.width.div_ceil(2) + MARGIN as usize;
        if self.lo.len() < half {
            self.lo.resize(half, T::default());
            self.hi.resize(half, T::default());
        }
        self.held = [u32::MAX; DEEP_RING];
        self.stage = [0; DEEP_RING];
        self.below_factor = below_factor;
    }

    fn line(&self, slot: usize) -> &[T] {
        &self.ring[slot * self.stride..slot * self.stride + self.width]
    }

    /// The ring slot line `y` takes; the ring's lines are a power of two.
    fn slot(&self, y: u32) -> usize {
        y as usize & (self.slots - 1)
    }

    /// The samples of the halves the columns need, as ranges of the
    /// low-pass and high-pass halves.
    fn halves(&self) -> (Range<usize>, Range<usize>) {
        let n = needed(self.rect, self.cols);
        let (l, h) = (low(n), high(n));
        let (l0, h0) = (self.rect.x0.div_ceil(2), self.rect.x0 / 2);
        (
            (l.0 - l0) as usize..(l.1 - l0) as usize,
            (h.0 - h0) as usize..(h.1 - h0) as usize,
        )
    }

    /// The columns as a range of a line.
    fn span(&self) -> Range<usize> {
        (self.cols.0 - self.rect.x0) as usize..(self.cols.1 - self.rect.x0) as usize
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
        // The columns synthesised: each step's results reach one position
        // further in, so the columns' own are exact from the halves'
        // samples four positions either side of them, which may be the
        // extension's.
        let (c0, c1) = (i64::from(self.cols.0), i64::from(self.cols.1));
        for (s, step) in ops.steps.iter().enumerate() {
            let s = s as i64 + 1;
            // Positions this step updates: of its parity, within
            // c0 - 4 + s..c1 + 4 - s.
            let (lo, hi) = (c0 - 4 + s, c1 + 4 - s);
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
        // The columns' samples of each half, restored and interleaved.
        let lo_at = PAD + ((c0 + 1) / 2 - (x0 + 1) / 2) as usize;
        let hi_at = PAD + (c0 / 2 - x0 / 2) as usize;
        let lo_len = ((c1 + 1) / 2 - (c0 + 1) / 2) as usize;
        let hi_len = (c1 - c0) as usize - lo_len;
        (ops.restore)(level, &mut self.hi[hi_at..hi_at + hi_len]);
        (ops.interleave)(
            level,
            &mut self.ring[out + (c0 - x0) as usize..out + (c1 - x0) as usize],
            &self.lo[lo_at..lo_at + lo_len],
            &self.hi[hi_at..hi_at + hi_len],
            c0 % 2 == 0,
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
    /// The part of it a decode asks for.
    window: Rect,
}

/// How a tile-component is decoded.
pub(crate) struct Setup<'a> {
    pub(crate) tile: &'a Tile,
    pub(crate) comp: usize,
    /// The resolution to hand out.
    pub(crate) top: u8,
    /// The part of that resolution to hand out.
    pub(crate) window: Rect,
    pub(crate) precision: u8,
    pub(crate) roi: u8,
    pub(crate) style: u8,
}

/// The most resolutions a tile-component has: 32 levels and the lowest.
const MAX_RESOLUTIONS: usize = 33;

/// The positions of a level's halves that its columns `cols` need: their
/// own and four on either side, which the four lifting steps reach,
/// within the level's area `rect`.
fn needed(rect: Rect, cols: (u32, u32)) -> (u32, u32) {
    let n0 = cols.0.saturating_sub(4).max(rect.x0);
    let n1 = cols.1.saturating_add(4).min(rect.x1).max(n0);
    (n0, n1)
}

/// The low-pass samples of positions `n0..n1`: those of even positions.
fn low((n0, n1): (u32, u32)) -> (u32, u32) {
    (n0.div_ceil(2), n1.div_ceil(2))
}

/// The high-pass samples of positions `n0..n1`: those of odd positions.
fn high((n0, n1): (u32, u32)) -> (u32, u32) {
    (n0 / 2, n1 / 2)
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
        let rect = res[top].rect;
        self.rect = rect;
        self.window = Rect {
            x0: s.window.x0.clamp(rect.x0, rect.x1),
            y0: s.window.y0.clamp(rect.y0, rect.y1),
            x1: s.window.x1.clamp(rect.x0, rect.x1),
            y1: s.window.y1.clamp(rect.y0, rect.y1),
        };
        // Each resolution's columns the decode needs, from the top down:
        // the window's, then below each level the low-pass samples of the
        // positions its columns need.
        let mut cols = [(0u32, 0u32); MAX_RESOLUTIONS];
        cols[top] = (self.window.x0, self.window.x1.max(self.window.x0));
        for r in (1..=top).rev() {
            cols[r - 1] = low(needed(res[r].rect, cols[r]));
        }
        let deep = self.window.y0 > rect.y0;
        // Each level's factors for its even and odd lines in each
        // direction: the 9/7's K and 1 / K, or for a line of one sample,
        // 1 and the halving 1D_SR (F.3.6) gives it.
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
        let ll = bands[0].step * unit * ll_factor;
        self.strips[0].setup(bands[0], roi, s.style, ll, cols[0]);
        for (r, level) in res.iter().enumerate().take(top + 1).skip(1) {
            let (he, ho, ve, vo) = factors(&level.rect);
            let bands = s.tile.res_bands(level);
            let n = needed(level.rect, cols[r]);
            for (b, band) in bands.iter().enumerate() {
                let (f, band_cols) = match band.orient {
                    Orient::Hl => (ho * ve, high(n)),
                    Orient::Lh => (he * vo, low(n)),
                    Orient::Hh => (ho * vo, high(n)),
                    Orient::Ll => (1.0, low(n)),
                };
                let factor = band.step * unit * f;
                self.strips[1 + 3 * (r - 1) + b].setup(*band, roi, s.style, factor, band_cols);
            }
            let below = if r == 1 { 1.0 } else { he * ve };
            let slots = ring_slots(level.rect.height(), deep);
            self.levels[r - 1].setup(level.rect, below as f32, cols[r], slots);
        }
    }

    /// The part of the resolution handed out that a decode asks for.
    pub(crate) fn window(&self) -> Rect {
        self.window
    }

    /// Line `y` of the part of the resolution handed out. Lines must be
    /// asked for in order.
    pub(crate) fn line(&mut self, y: u32, ops: &Ops<T>, ctx: &mut Ctx<'_>) -> Result<&[T], Error> {
        let n = self.level_count;
        let at = (self.window.x0 - self.rect.x0) as usize;
        let len = self.window.width() as usize;
        if n == 0 {
            let row = self.strips[0].row(y, ops, ctx)?;
            return Ok(&row[at.min(row.len())..(at + len).min(row.len())]);
        }
        let slot = pull(&mut self.levels[..n], &mut self.strips, n - 1, y, ops, ctx)?;
        Ok(&self.levels[n - 1].line(slot)[at..at + len])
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
    let slot = levels[j].slot(y);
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
        let (s, span) = (lv.stride, lv.span());
        let (x, a, b) = three(&mut lv.ring, s, slot, a, b);
        let (x, a, b) = (&mut x[span.clone()], &a[span.clone()], &b[span]);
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
    let slot = lv.slot(y);
    lv.held[slot] = y;
    lv.stage[slot] = 0;
    let v = y / 2;
    // The samples of each half the level's columns need.
    let (lw, hw) = lv.halves();
    let lo = PAD + lw.start..PAD + lw.end;
    let hi = PAD + hw.start..PAD + hw.end;
    // This level's subbands, HL, LH and HH, follow those below it.
    let (strips_low, own) = strips.split_at_mut(1 + 3 * j);
    if y.is_multiple_of(2) {
        if j == 0 {
            let row = strips_low[0].row(v, ops, ctx)?;
            lv.lo[lo.clone()].copy_from_slice(&row[lw]);
        } else {
            let s = pull(below, strips_low, j - 1, v, ops, ctx)?;
            lv.lo[lo.clone()].copy_from_slice(&below[j - 1].line(s)[lw]);
            if lv.below_factor != 1.0 {
                (ops.scale)(ctx.level, &mut lv.lo[lo], lv.below_factor);
            }
        }
        let row = own[0].row(v, ops, ctx)?;
        lv.hi[hi].copy_from_slice(&row[hw]);
    } else {
        let row = own[1].row(v, ops, ctx)?;
        lv.lo[lo].copy_from_slice(&row[lw]);
        let row = own[2].row(v, ops, ctx)?;
        lv.hi[hi].copy_from_slice(&row[hw]);
    }
    lv.horizontal(slot, ops, ctx.level);
    // A column of one line: an odd line is halved (1D_SR, F.3.6).
    if lv.rect.height() == 1 && y % 2 == 1 {
        let s = slot * lv.stride;
        let (c0, c1) = (lv.cols.0 - lv.rect.x0, lv.cols.1 - lv.rect.x0);
        for v in &mut lv.ring[s + c0 as usize..s + c1 as usize] {
            *v = (ops.lone)(*v);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
