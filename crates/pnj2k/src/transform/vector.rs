//! Vector kernels for line-based synthesis. The decoder selects SSE2,
//! SSE4.2, AVX2, AVX-512, NEON or WASM simd128 through [`fearless_simd`].
//! Other targets run the same functions through its scalar fallback.
//!
//! Each kernel matches its scalar reference in [`kernels`], with identical
//! operations in the same order. This applies to the floating-point 9/7,
//! 16-bit fixed-point 9/7, 16-bit integer 5/3, colour transforms, Tier-1
//! transfers and pixel packing. Decoded output is the same on every machine.
//!
//! Kernels take as many samples at a time as one AVX-512 register holds,
//! which is two or four registers of a narrower instruction set: 16 of 32
//! bits, an `f32x16`, and 32 of 16 bits, an `i16x32`, with a step of 16
//! for what that leaves of a line. Scalar kernels handle the remaining
//! samples at the end of a line.
//!
//! What costs as much as a kernel's loop over a short line is getting to
//! it, so the work of one line or one code-block shares a dispatch: a
//! line's horizontal synthesis is its lifting steps, the doubling of its
//! odd samples and the interleaving of its halves under one
//! ([`kernels::across`]), and a code-block's transfer is every row of it
//! ([`kernels::block`]). At AVX-512 a line of the 9/7 is synthesised in
//! one sweep, each sample read once and each result written once, with the
//! steps between held in registers: in 16-bit fixed point ([`sweep_fix`])
//! and in floating point ([`sweep_f32`]).
//!
//! The 16-bit fixed point multiplies with a rounding high multiply, which
//! `fearless_simd` has no operation for. On x86 from SSSE3 on it is one
//! instruction, `pmulhrsw`, and on AArch64 one, `sqrdmulh`, each taken
//! through `fearless_simd::kernel!`, which makes the instruction safe to
//! call for whoever holds the token of an instruction set that has it;
//! elsewhere it is made of the operations there are ([`Lanes::mulhrs`]).

use fearless_simd::prelude::*;
use fearless_simd::{
    Level, dispatch, f32x16, i16x16, i16x32, i32x8, i32x16, mask32x16, u8x16, u8x64, u32x16, u64x2,
};

use super::kernels::{self, ALPHA, Across, BETA, DELTA, GAMMA, Groups};
use crate::tier1::fast::NEG;

#[cfg(feature = "rows")]
pub(crate) mod halve;
pub(crate) mod packs;
pub(crate) mod rev32;

const N: usize = 16;

/// `x -= c * (a + b)`, sample by sample.
#[inline(always)]
fn step<S: Simd>(simd: S, c: f32, x: &mut [f32], a: &[f32], b: &[f32]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let cv = f32x16::splat(simd, c);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = f32x16::from_slice(simd, a) + f32x16::from_slice(simd, b);
        (f32x16::from_slice(simd, x) - cv * s).store_slice(x);
    }
    kernels::irr_step_f32(xr, ar, br, c);
}

pub(crate) fn delta_f32(level: Level, x: &mut [f32], a: &[f32], b: &[f32]) {
    dispatch!(level, simd => step(simd, DELTA, x, a, b));
}

pub(crate) fn gamma_f32(level: Level, x: &mut [f32], a: &[f32], b: &[f32]) {
    dispatch!(level, simd => step(simd, GAMMA, x, a, b));
}

pub(crate) fn beta_f32(level: Level, x: &mut [f32], a: &[f32], b: &[f32]) {
    dispatch!(level, simd => step(simd, BETA, x, a, b));
}

pub(crate) fn alpha_f32(level: Level, x: &mut [f32], a: &[f32], b: &[f32]) {
    dispatch!(level, simd => step(simd, ALPHA, x, a, b));
}

#[inline(always)]
fn scale<S: Simd>(simd: S, x: &mut [f32], f: f32) {
    let fv = f32x16::splat(simd, f);
    let (xs, xr) = x.as_chunks_mut::<N>();
    for x in xs {
        (f32x16::from_slice(simd, x) * fv).store_slice(x);
    }
    kernels::scale_f32(xr, f);
}

pub(crate) fn scale_f32(level: Level, x: &mut [f32], f: f32) {
    dispatch!(level, simd => scale(simd, x, f));
}

/// Tier-1's magnitudes, the sign in the top bit, times `f`.
#[inline(always)]
fn transfer<S: Simd>(simd: S, out: &mut [f32], mags: &[u32], f: f32) {
    let len = out.len().min(mags.len());
    let (out, mags) = (&mut out[..len], &mags[..len]);
    let fv = f32x16::splat(simd, f);
    let magnitude = u32x16::splat(simd, !NEG);
    let sign = u32x16::splat(simd, NEG);
    let (os, or) = out.as_chunks_mut::<N>();
    let (ms, mr) = mags.as_chunks::<N>();
    for (o, m) in os.iter_mut().zip(ms) {
        let m = u32x16::from_slice(simd, m);
        let whole: i32x16<S> = (m & magnitude).bitcast();
        let v = f32x16::float_from(whole) * fv;
        let bits: u32x16<S> = v.bitcast();
        let signed: f32x16<S> = (bits | (m & sign)).bitcast();
        signed.store_slice(o);
    }
    kernels::transfer_irr_f32(or, mr, f);
}

/// A code-block's rows from Tier-1 ([`kernels::block`]), each as
/// [`kernels::transfer_irr_f32`] takes it, under one dispatch for them all:
/// a block has 64 rows of 64 samples at most, and a dispatch for each row
/// would cost more than the row.
pub(crate) fn transfer_f32(
    level: Level,
    out: &mut [f32],
    stride: usize,
    mags: &[u32],
    width: usize,
    f: f32,
) {
    dispatch!(level, simd => kernels::block(
        out,
        stride,
        mags,
        width,
        #[inline(always)]
        |o, m| transfer(simd, o, m, f),
    ));
}

/// `out` from `lo` and `hi` alternately, `lo` first when `lo_first`.
#[inline(always)]
fn interleave<S: Simd>(simd: S, out: &mut [f32], lo: &[f32], hi: &[f32], lo_first: bool) {
    let (first, second) = if lo_first { (lo, hi) } else { (hi, lo) };
    let pairs = (out.len() / 2).min(first.len()).min(second.len());
    let whole = pairs / N * N;
    let (os, _) = out[..2 * whole].as_chunks_mut::<{ 2 * N }>();
    let (fs, _) = first[..whole].as_chunks::<N>();
    let (ss, _) = second[..whole].as_chunks::<N>();
    for ((o, f), s) in os.iter_mut().zip(fs).zip(ss) {
        let (low, high) = f32x16::from_slice(simd, f).interleave(f32x16::from_slice(simd, s));
        low.store_slice(&mut o[..N]);
        high.store_slice(&mut o[N..]);
    }
    // Each pair took one sample of each half.
    let (lo, hi) = (&lo[whole.min(lo.len())..], &hi[whole.min(hi.len())..]);
    kernels::interleave(&mut out[2 * whole..], lo, hi, lo_first);
}

#[cfg(test)]
pub(crate) fn interleave_f32(
    level: Level,
    out: &mut [f32],
    lo: &[f32],
    hi: &[f32],
    lo_first: bool,
) {
    dispatch!(level, simd => interleave(simd, out, lo, hi, lo_first));
}

/// A line of the 9/7 in floating point synthesised horizontally, the
/// samples [`kernels::across`] gives: in one sweep ([`sweep_f32`]) at
/// AVX-512, where the halves hold what a sweep reads ([`Across::sweep`]),
/// which a decoder's do, and otherwise step by step
/// ([`across_f32_steps`]). A sweep leaves the halves as they were.
///
/// As in 16 bits ([`across_fix`]), the narrower instruction sets take more
/// instructions to move a register's samples along than a sweep saves: at
/// AVX2 a decode's horizontal synthesis took 16 to 32% longer swept than
/// step by step, so those sets keep the steps.
pub(crate) fn across_f32(
    level: Level,
    lo: &mut [f32],
    hi: &mut [f32],
    out: &mut [f32],
    plan: &Across,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx512) = level.as_avx512()
        && let Some((l, h)) = plan.sweep(N, lo.len(), hi.len(), out.len())
    {
        avx512.vectorize(
            #[inline(always)]
            || sweep_f32(avx512, lo, hi, out, l, h, plan.lo_first),
        );
        return;
    }
    across_f32_steps(level, lo, hi, out, plan);
}
/// A level's lines held whole lifted down the columns in floating point
/// ([`kernels::lift_lines`]), under one dispatch.
pub(crate) fn lift_f32(
    level: Level,
    even: &mut [f32],
    odd: &mut [f32],
    w: usize,
    even_first: bool,
) {
    dispatch!(level, simd => kernels::lift_lines(
        even,
        odd,
        w,
        even_first,
        4,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => step(simd, DELTA, x, a, b),
            1 => step(simd, GAMMA, x, a, b),
            2 => step(simd, BETA, x, a, b),
            _ => step(simd, ALPHA, x, a, b),
        },
    ));
}

/// A level's lines synthesised horizontally in floating point from halves
/// that lie in groups, as [`across_groups`] synthesises lines of 16-bit
/// samples: their halves `plan.group` samples each, as many as the line has,
/// so that a vector of [`N`] lanes holds whole lines, and the steps'
/// arithmetic that of [`kernels::irr_step_f32`], which [`across_f32_tight`]
/// takes from halves extended at their margins.
pub(crate) fn across_f32_groups(
    level: Level,
    lo: &[f32],
    hi: &[f32],
    out: &mut [f32],
    plan: &Groups,
) {
    dispatch!(level, simd => groups_f32(simd, lo, hi, out, plan));
}

/// Each lane's index, of a vector of 32-bit lanes.
const LANES32: [i32; N] = {
    let mut lanes = [0; N];
    let mut j = 0;
    while j < N {
        lanes[j] = j as i32;
        j += 1;
    }
    lanes
};

#[inline(always)]
fn groups_f32<S: Simd>(simd: S, lo: &[f32], hi: &[f32], out: &mut [f32], plan: &Groups) {
    let g = plan.group;
    let fits = g.is_power_of_two()
        && g <= N
        && plan.lo == g
        && plan.hi == g
        && out.len() == plan.lines * 2 * g;
    debug_assert!(
        fits,
        "{} samples of lines in groups of {N}: {plan:?}",
        out.len()
    );
    if !fits {
        return;
    }
    // Each lane's place in its group, and where its group starts.
    let lane = i32x16::from_slice(simd, &LANES32);
    let place = lane & (g as i32 - 1);
    let start = lane - place;
    // A step reads the sample of the other half at its own place and the
    // one before it or after it ([`across_groups`]): the low-pass half's
    // the one before where a line starts with a low-pass sample, else the
    // one after, and the high-pass half's the other. Here each half has a
    // group's samples, so only the second takes a swizzle, of each lane's
    // four bytes, `4k` to `4k + 3`, kept within the group.
    let off = if plan.lo_first { -1 } else { 1 };
    let (zero, end) = (i32x16::splat(simd, 0), i32x16::splat(simd, g as i32 - 1));
    let lo_k = (place + off).max(zero).min(end);
    let hi_k = (place - off).max(zero).min(end);
    let lo_from = ((start + lo_k) * 0x0404_0404 + 0x0302_0100).to_bytes();
    let hi_from = ((start + hi_k) * 0x0404_0404 + 0x0302_0100).to_bytes();
    // Where the instruction set swizzles by blocks ([`block_swizzles`]),
    // those samples are the vector's moved a lane along, each lane at its
    // group's first or last place keeping its own ([`beside`]): the same
    // samples in the same lanes, in a fixed move a register and a blend.
    let slides = block_swizzles(simd);
    let (first, last) = (place.simd_eq(zero), place.simd_eq(end));
    let (lo_edge, hi_edge) = if plan.lo_first {
        (first, last)
    } else {
        (last, first)
    };
    let steps = [
        f32x16::splat(simd, DELTA),
        f32x16::splat(simd, GAMMA),
        f32x16::splat(simd, BETA),
        f32x16::splat(simd, ALPHA),
    ];
    for (c, rows) in out.chunks_mut(2 * N).enumerate() {
        let at = c * N;
        let (Some(l), Some(h)) = (lo.get(at..at + N), hi.get(at..at + N)) else {
            debug_assert!(
                false,
                "halves of {} and {} for {plan:?}",
                lo.len(),
                hi.len()
            );
            return;
        };
        let (mut l, mut h) = (f32x16::from_slice(simd, l), f32x16::from_slice(simd, h));
        for (s, &cv) in steps.iter().enumerate() {
            // The two samples' sum, which takes them in either order.
            if s % 2 == 0 {
                let other = if slides {
                    beside(h, lo_edge, plan.lo_first)
                } else {
                    h.swizzle_dyn(lo_from)
                };
                l -= cv * (other + h);
            } else {
                let other = if slides {
                    beside(l, hi_edge, !plan.lo_first)
                } else {
                    l.swizzle_dyn(hi_from)
                };
                h -= cv * (other + l);
            }
        }
        let (x, y) = if plan.lo_first {
            l.interleave(h)
        } else {
            h.interleave(l)
        };
        if rows.len() == 2 * N {
            x.store_slice(&mut rows[..N]);
            y.store_slice(&mut rows[N..]);
        } else {
            let mut whole = [0f32; 2 * N];
            x.store_slice(&mut whole[..N]);
            y.store_slice(&mut whole[N..]);
            let len = rows.len();
            rows.copy_from_slice(&whole[..len]);
        }
    }
}

/// The lanes of `v` each moved one place along, every lane taking the one
/// before it where `before` and else the one after it, but its own where
/// `edge`: the lane a group's swizzle in [`groups_f32`] takes, where
/// `edge` holds the lanes at that end of their group.
#[inline(always)]
fn beside<S: Simd>(v: f32x16<S>, edge: mask32x16<S>, before: bool) -> f32x16<S> {
    let moved = if before {
        v.slide::<{ N - 1 }>(v)
    } else {
        v.slide::<1>(v)
    };
    edge.select(v, moved)
}

/// A level's lines synthesised horizontally at once in floating point, each
/// as [`across_f32`] synthesises a line ([`kernels::across_tight`]): their
/// halves `stride` samples apart in `lo` and `hi`, the lines one after
/// another in `out`.
pub(crate) fn across_f32_tight(
    level: Level,
    lo: &mut [f32],
    hi: &mut [f32],
    stride: usize,
    out: &mut [f32],
    out_stride: usize,
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across_tight(
        lo,
        hi,
        stride,
        out,
        out_stride,
        plan,
        4,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => step(simd, DELTA, x, a, b),
            1 => step(simd, GAMMA, x, a, b),
            2 => step(simd, BETA, x, a, b),
            _ => step(simd, ALPHA, x, a, b),
        },
        |_| {},
        #[inline(always)]
        |out, lo, hi, (l, h), first| {
            interleave(simd, &mut out[..l + h], &lo[..l], &hi[..h], first);
        },
    ));
}

/// A line's horizontal synthesis in floating point in one sweep, as
/// [`sweep_fix`] makes one in 16-bit fixed point, [`N`] pairs of samples
/// at a time: the four steps and the interleaving, each sample read once
/// and each result written once. The odd samples are held at their value,
/// so there is nothing to double back. Each step's arithmetic is that of
/// [`kernels::irr_step_f32`], its operands in the same order.
#[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn sweep_f32<S: Simd>(
    simd: S,
    lo: &[f32],
    hi: &[f32],
    out: &mut [f32],
    l: usize,
    h: usize,
    lo_first: bool,
) {
    let blocks = out.len().div_ceil(2 * N);
    let (los, _) = lo[l + 2 - N..l + 2 + N * blocks].as_chunks::<N>();
    let (befores, _) = hi[h + 1 - N..h + 1 + N * blocks].as_chunks::<N>();
    let (afters, _) = hi[h + 2 - N..h + 2 + N * blocks].as_chunks::<N>();
    let mut blocks = los.iter().zip(befores).zip(afters);
    let zero = f32x16::splat(simd, 0.0);
    let mut held = [zero; 3];
    if let Some(((lo, before), after)) = blocks.next() {
        sweep_block_f32(simd, &mut held, lo, before, after, lo_first);
    }
    for (o, ((lo, before), after)) in out.chunks_mut(2 * N).zip(blocks) {
        let (low, high) = sweep_block_f32(simd, &mut held, lo, before, after, lo_first);
        if let Ok(o) = <&mut [f32; 2 * N]>::try_from(&mut *o) {
            low.store_slice(&mut o[..N]);
            high.store_slice(&mut o[N..]);
        } else {
            // The line's last pairs, fewer than a block.
            let mut pairs = [0f32; 2 * N];
            low.store_slice(&mut pairs[..N]);
            high.store_slice(&mut pairs[N..]);
            o.copy_from_slice(&pairs[..o.len()]);
        }
    }
}

/// A block of a floating-point sweep ([`sweep_f32`]), as [`sweep_block`]
/// is of a sweep in 16 bits: its pairs, as the two vectors the line takes
/// them in, from `lo`, `before` and `after` and the block before's results
/// in `held`, which is left with this block's.
#[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn sweep_block_f32<S: Simd>(
    simd: S,
    held: &mut [f32x16<S>; 3],
    lo: &[f32; N],
    before: &[f32; N],
    after: &[f32; N],
    lo_first: bool,
) -> (f32x16<S>, f32x16<S>) {
    let before = f32x16::from_slice(simd, before);
    let odd = before + f32x16::from_slice(simd, after);
    let a = lift(simd, DELTA, f32x16::from_slice(simd, lo), odd);
    let even = held[0].slide::<{ N - 1 }>(a);
    let b = lift(simd, GAMMA, before, even + a);
    let odd = held[1].slide::<{ N - 1 }>(b);
    let c = lift(simd, BETA, even, odd + b);
    let even = held[2].slide::<{ N - 1 }>(c);
    let d = lift(simd, ALPHA, odd, even + c);
    *held = [a, b, c];
    if lo_first {
        even.interleave(d)
    } else {
        d.interleave(c)
    }
}

/// A lifting step on the lanes `x`, `s` being the sum of the two samples
/// each is updated from: `x - c * s`, as [`kernels::irr_step_f32`] takes it.
#[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn lift<S: Simd>(simd: S, c: f32, x: f32x16<S>, s: f32x16<S>) -> f32x16<S> {
    x - f32x16::splat(simd, c) * s
}

/// A line of the 9/7 in floating point synthesised horizontally
/// ([`kernels::across`]): its four steps and the interleaving of its
/// halves.
pub(crate) fn across_f32_steps(
    level: Level,
    lo: &mut [f32],
    hi: &mut [f32],
    out: &mut [f32],
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across(
        lo,
        hi,
        out,
        plan,
        4,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => step(simd, DELTA, x, a, b),
            1 => step(simd, GAMMA, x, a, b),
            2 => step(simd, BETA, x, a, b),
            _ => step(simd, ALPHA, x, a, b),
        },
        |_| {},
        #[inline(always)]
        |out, lo, hi, lo_first| interleave(simd, out, lo, hi, lo_first),
    ));
}

/// Sixteen pixels through the irreversible colour transform, as
/// [`kernels::ict_pixel_f32`] takes one: red, green and blue of luma `l`
/// and chroma `cu` and `cv`.
#[inline(always)]
fn ict_lanes<S: Simd>(simd: S, l: f32x16<S>, cu: f32x16<S>, cv: f32x16<S>) -> [f32x16<S>; 3] {
    let k = |v: f32| f32x16::splat(simd, v);
    [
        l + k(kernels::CR_R) * cv,
        l - k(kernels::CB_G) * cu - k(kernels::CR_G) * cv,
        l + k(kernels::CB_B) * cu,
    ]
}

/// The irreversible colour transform in place.
#[inline(always)]
fn ict<S: Simd>(simd: S, y: &mut [f32], cb: &mut [f32], cr: &mut [f32]) {
    let len = y.len().min(cb.len()).min(cr.len());
    let (y, cb, cr) = (&mut y[..len], &mut cb[..len], &mut cr[..len]);
    let (ys, yr) = y.as_chunks_mut::<N>();
    let (us, ur) = cb.as_chunks_mut::<N>();
    let (vs, vr) = cr.as_chunks_mut::<N>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let [r, g, b] = ict_lanes(
            simd,
            f32x16::from_slice(simd, y),
            f32x16::from_slice(simd, u),
            f32x16::from_slice(simd, v),
        );
        r.store_slice(y);
        g.store_slice(u);
        b.store_slice(v);
    }
    kernels::ict_f32(yr, ur, vr);
}

pub(crate) fn ict_f32(level: Level, y: &mut [f32], cb: &mut [f32], cr: &mut [f32]) {
    dispatch!(level, simd => ict(simd, y, cb, cr));
}

/// Writes the low `n` bytes of each of sixteen words to `out`, word after
/// word and low byte first: sixteen pixels of `n` channels, 1 to 4, each
/// pixel a word with a channel in each byte from the lowest.
///
/// Pixels of three and four channels, which most are, go from the register
/// to `out` where a word's bytes lie low byte first: of four channels as
/// the words stand, in one store, and of three by a shuffle that closes
/// each four pixels up to their twelve bytes, in five. Pixels of one and
/// two channels are the words narrowed to their low halves, as
/// [`spread_pairs`] writes them.
#[inline(always)]
fn spread<S: Simd>(simd: S, out: &mut [u8], words: i32x16<S>, n: usize) {
    /// Where each byte of four pixels of three channels comes from among
    /// the sixteen of their words; the last four are not kept.
    const CLOSE: [u8; N] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 15, 15, 15, 15];
    if cfg!(target_endian = "little") && n == 4 {
        words.to_bytes().store_slice(&mut out[..4 * N]);
    } else if cfg!(target_endian = "little") && n == 3 {
        let close = u8x64::block_splat(u8x16::simd_from(simd, CLOSE));
        let closed = simd.swizzle_dyn_within_blocks_u8x64(words.to_bytes(), close);
        let (low, high) = closed.split();
        let (a, b) = low.split();
        let (c, d) = high.split();
        // Each store but the last two runs four bytes into the pixels
        // after its own, which the next then writes. The last twelve bytes
        // go out from the register as eight and four, not through a copy
        // of the block on the stack, a store and two loads more.
        let out = &mut out[..3 * N];
        a.store_slice(&mut out[..16]);
        b.store_slice(&mut out[12..28]);
        c.store_slice(&mut out[24..40]);
        let [low, high]: [u64; 2] = d.bitcast::<u64x2<S>>().into();
        out[36..44].copy_from_slice(&low.to_le_bytes());
        out[44..].copy_from_slice(&(high as u32).to_le_bytes());
    } else if n <= 2 {
        let (low, high) = words.split();
        spread_pairs(out, low.narrow(high), n);
    } else {
        let words: [i32; N] = words.into();
        for (p, w) in out.chunks_exact_mut(n).zip(words) {
            p.copy_from_slice(&w.to_le_bytes()[..n]);
        }
    }
}

/// Writes sixteen pixels of `n` channels, 1 or 2, to `out`: lane `i` of
/// `pairs` holds pixel `i`'s first channel in its low byte and its second
/// in its high byte.
///
/// One channel is the lanes narrowed to their low bytes, and two are the
/// lanes as they stand where their bytes lie low byte first: a store each.
/// Written a pixel at a time, as [`spread`] writes others, the length of
/// each pixel is not known where it is compiled, and each was a call to
/// the C runtime's `memcpy`.
#[inline(always)]
fn spread_pairs<S: Simd>(out: &mut [u8], pairs: i16x16<S>, n: usize) {
    if n == 1 {
        let (low, high) = pairs.split();
        low.narrow(high).to_bytes().store_slice(&mut out[..N]);
    } else if cfg!(target_endian = "little") {
        pairs.to_bytes().store_slice(&mut out[..2 * N]);
    } else {
        let pairs: [i16; N] = pairs.into();
        for (p, w) in out.as_chunks_mut::<2>().0.iter_mut().zip(pairs) {
            *p = w.to_le_bytes();
        }
    }
}

/// Rows of floating-point samples of 8-bit components to interleaved
/// bytes, as [`kernels::pack_f32`] does, or where `mct`, the first three
/// through the colour transform on their way, as [`kernels::ict_pack_f32`]
/// does; where `rgba`, rows of one to three channels to RGBA pixels
/// ([`rgba_words`]).
#[inline(always)]
fn pack<S: Simd>(simd: S, mct: bool, rgba: bool, out: &mut [u8], rows: &[&[f32]], width: usize) {
    let n = rows.len();
    assert!(n <= 4, "{n} channels packed into pixels of at most 4");
    assert!(!mct || n >= 3, "{n} rows for a colour transform of three");
    assert!(!rgba || n < 4, "{n} channels widened to RGBA");
    let size = if rgba { 4 } else { n };
    let whole = width / N * N;
    for x0 in (0..whole).step_by(N) {
        pack_lanes(simd, mct, rgba, out, rows, x0);
    }
    let tail: [&[f32]; 4] = std::array::from_fn(|c| rows.get(c).map_or(&[][..], |r| &r[whole..]));
    let (out, tail) = (&mut out[whole * size..], &tail[..n]);
    match (mct, rgba) {
        (true, false) => kernels::ict_pack_f32(out, tail, width - whole),
        (false, false) => kernels::pack_f32(out, tail, width - whole),
        (true, true) => kernels::ict_pack_f32_rgba(out, tail, width - whole),
        (false, true) => kernels::pack_f32_rgba(out, tail, width - whole),
    }
}

/// Sixteen pixels of `n` channels, 1 to 3, each a word with a channel in
/// each byte from the lowest, as RGBA: one channel is grey, put into red,
/// green and blue; two are grey and alpha; three are red, green and blue.
/// Alpha is 255 where the pixels have none.
#[inline(always)]
fn rgba_words<S: Simd>(simd: S, words: i32x16<S>, n: usize) -> i32x16<S> {
    let opaque = i32x16::splat(simd, (0xFF_u32 << 24).cast_signed());
    match n {
        1 => words | (words << 8) | (words << 16) | opaque,
        2 => {
            let grey = words & i32x16::splat(simd, 0xFF);
            grey | (grey << 8) | (grey << 16) | ((words & i32x16::splat(simd, 0xFF00)) << 16)
        }
        _ => words | opaque,
    }
}

/// Sixteen pixels from `x0` on, as [`pack`] packs them.
///
/// Each channel is its own variable, so that all stay in registers: held
/// in an array of the channels and taken in a loop over the rows there
/// are, which the compiler does not know the number of, they were each
/// written to memory and read back, and written again around the colour
/// transform.
#[inline(always)]
fn pack_lanes<S: Simd>(simd: S, mct: bool, rgba: bool, out: &mut [u8], rows: &[&[f32]], x0: usize) {
    let n = rows.len();
    let (mut first, mut second, mut third) = (
        load(simd, rows, 0, x0),
        load(simd, rows, 1, x0),
        load(simd, rows, 2, x0),
    );
    if mct {
        [first, second, third] = ict_lanes(simd, first, second, third);
    }
    let mut pixels = byte(simd, first);
    if n > 1 {
        pixels |= byte(simd, second) << 8;
    }
    if n > 2 {
        pixels |= byte(simd, third) << 16;
    }
    if n > 3 {
        pixels |= byte(simd, load(simd, rows, 3, x0)) << 24;
    }
    if rgba {
        let pixels = rgba_words(simd, pixels, n);
        spread(simd, &mut out[x0 * 4..(x0 + N) * 4], pixels, 4);
    } else {
        spread(simd, &mut out[x0 * n..(x0 + N) * n], pixels, n);
    }
}

/// Sixteen samples of row `c` from `x0` on, or zeros where there is no
/// such row.
#[inline(always)]
fn load<S: Simd>(simd: S, rows: &[&[f32]], c: usize, x0: usize) -> f32x16<S> {
    match rows.get(c) {
        Some(row) => f32x16::from_slice(simd, &row[x0..x0 + N]),
        None => f32x16::splat(simd, 0.0),
    }
}

/// Sixteen samples of an 8-bit component as bytes, each in the low byte of
/// its lane and the rest 0: level shifted, rounded half to even and
/// clamped, as [`kernels::pack_f32`] makes them. A lane keeps its low byte
/// alone, as a cast to `u8` does, so that whatever an instruction set's
/// conversion makes of a NaN the clamp let through stays out of the
/// pixel's other channels.
#[inline(always)]
fn byte<S: Simd>(simd: S, v: f32x16<S>) -> i32x16<S> {
    let v = (v.round_ties_even() + f32x16::splat(simd, 128.0))
        .max(f32x16::splat(simd, 0.0))
        .min(f32x16::splat(simd, 255.0));
    i32x16::truncate_from(v) & i32x16::splat(simd, 0xFF)
}

pub(crate) fn pack_f32(level: Level, out: &mut [u8], rows: &[&[f32]], width: usize) {
    dispatch!(level, simd => pack(simd, false, false, out, rows, width));
}

/// Rows of floating-point samples of one to three 8-bit components to
/// RGBA pixels ([`rgba_words`]), as [`pack_f32`] packs them, or where
/// `mct`, three through the colour transform, as [`ict_pack_f32`].
pub(crate) fn pack_f32_rgba(
    level: Level,
    mct: bool,
    out: &mut [u8],
    rows: &[&[f32]],
    width: usize,
) {
    dispatch!(level, simd => pack(simd, mct, true, out, rows, width));
}

/// Rows of luma, the two chroma and any channel after them to interleaved
/// bytes, as [`ict_f32`] and then [`pack_f32`] give them.
pub(crate) fn ict_pack_f32(level: Level, out: &mut [u8], rows: &[&[f32]], width: usize) {
    dispatch!(level, simd => pack(simd, true, false, out, rows, width));
}

/// The level shift and the ends of the range below this far from 0, the
/// sum of a rounded sample and the shift is whole and exact in an `f32`
/// wherever it lies within the range.
const PLANE_EXACT: i64 = 1 << 24;

/// A line of floating-point samples as a plane's integer samples, as
/// [`kernels::plane_f32`] makes them, where `dc`, `lo` and `hi` lie within
/// [`PLANE_EXACT`] of 0, as they do of components of up to 24 bits.
///
/// The kernel works in `f32`: a sample is rounded, or taken as 0 where it
/// is not finite, the shift added and the sum clamped. Where the exact sum
/// lies within the range, the `f32` sum is that whole number; past an end,
/// the `f32` sum, rounded towards it at most, lies at or past that end, so
/// the clamp gives the end, as the scalar form's whole-number sum does.
pub(crate) fn plane_f32(level: Level, out: &mut [i32], line: &[f32], dc: i64, lo: i64, hi: i64) {
    assert!(
        [dc, lo, hi].iter().all(|v| v.abs() < PLANE_EXACT),
        "a shift of {dc} and a range of {lo} to {hi} past whole numbers in an f32"
    );
    dispatch!(level, simd => plane(simd, out, line, [dc, lo, hi]));
}

#[inline(always)]
fn plane<S: Simd>(simd: S, out: &mut [i32], line: &[f32], [dc, lo, hi]: [i64; 3]) {
    let len = out.len().min(line.len());
    let (os, or) = out[..len].as_chunks_mut::<N>();
    let (ls, lr) = line[..len].as_chunks::<N>();
    let infinity = f32x16::splat(simd, f32::INFINITY);
    let zero = f32x16::splat(simd, 0.0);
    // Each within 2^24 of 0, so exact in an f32.
    let (shift, least, most) = (
        f32x16::splat(simd, dc as f32),
        f32x16::splat(simd, lo as f32),
        f32x16::splat(simd, hi as f32),
    );
    for (o, s) in os.iter_mut().zip(ls) {
        let v = f32x16::from_slice(simd, s);
        let finite = v.abs().simd_lt(infinity);
        let r = finite.select(v.round_ties_even(), zero);
        let t = (r + shift).max(least).min(most);
        i32x16::truncate_from(t).store_slice(o);
    }
    kernels::plane_f32(or, lr, dc, lo, hi);
}

// The kernels in 16 bits.

/// The 16-bit lanes a kernel takes at a time where a line has as many: one
/// AVX-512 register, and two or four of a narrower instruction set's.
const W: usize = 32;

/// A vector of 16-bit lanes the kernels run on: [`W`] lanes, and [`N`] for
/// what that leaves of a line, so that a line's scalar tail stays under 16
/// samples.
trait Lanes<S: Simd>: SimdInt<S, Element = i16> {
    /// A rounding high multiply of each lane by `q`, as [`kernels::mulhrs`].
    fn mulhrs(self, simd: S, q: i16) -> Self;

    /// Stores pixels of `n` channels, 1 to 4, to `out`: a lane of `self`
    /// has a pixel's first channel in its low byte and its second in its
    /// high byte, and a lane of `last` its third and fourth.
    fn spread(self, simd: S, last: Self, out: &mut [u8], n: usize);
}

impl<S: Simd> Lanes<S> for i16x16<S> {
    /// One instruction where the instruction set has it: x86's `pmulhrsw`
    /// from SSSE3 on, whose arithmetic [`kernels::mulhrs`] is, and
    /// AArch64's `sqrdmulh`, which differs from it in one product alone,
    /// that of -32768 by itself, where it saturates and `pmulhrsw` wraps;
    /// so it takes every factor but that one. Elsewhere, where a 32-bit
    /// lane's low half is the first of the two 16-bit lanes it lies over,
    /// the products are taken a pair of lanes at a time ([`mulhrs_pairs`]),
    /// which is the shorter way, and otherwise widened and narrowed back
    /// ([`mulhrs_wide`]).
    ///
    /// Inlined only without debug assertions, as is the wider vector's: an
    /// unoptimised build inlines it too, a frame of its own at each use,
    /// and at the scalar fallback level, whose vectors are arrays, the
    /// copies in [`fix_lanes`] and [`pack_fix_lanes`] took a decode past a
    /// main thread's stack.
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn mulhrs(self, simd: S, q: i16) -> Self {
        #[cfg(target_arch = "aarch64")]
        if q != i16::MIN
            && let Some(neon) = simd.level().as_neon()
        {
            let (a, b) = self.split();
            let a: fearless_simd::i16x8<S> = native::mulhrs_128(neon, a.into(), q).simd_into(simd);
            let b: fearless_simd::i16x8<S> = native::mulhrs_128(neon, b.into(), q).simd_into(simd);
            return a.combine(b);
        }
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let level = simd.level();
            if let Some(avx2) = level.as_avx2() {
                return native::mulhrs_256(avx2, self.into(), q).simd_into(simd);
            }
            if let Some(sse) = level.as_sse4_2() {
                let (a, b) = self.split();
                let a: fearless_simd::i16x8<S> =
                    native::mulhrs_128(sse, a.into(), q).simd_into(simd);
                let b: fearless_simd::i16x8<S> =
                    native::mulhrs_128(sse, b.into(), q).simd_into(simd);
                return a.combine(b);
            }
        }
        if cfg!(target_endian = "little") {
            mulhrs_pairs(simd, self, q)
        } else {
            mulhrs_wide(simd, self, q)
        }
    }

    #[inline(always)]
    fn spread(self, simd: S, last: Self, out: &mut [u8], n: usize) {
        if n > 2 {
            spread(simd, out, join(simd, self, last), n);
        } else {
            spread_pairs(out, self, n);
        }
    }
}

impl<S: Simd> Lanes<S> for i16x32<S> {
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn mulhrs(self, simd: S, q: i16) -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if let Some(avx512) = simd.level().as_avx512() {
            return native::mulhrs_512(avx512, self.into(), q).simd_into(simd);
        }
        let (a, b) = self.split();
        a.mulhrs(simd, q).combine(b.mulhrs(simd, q))
    }

    #[inline(always)]
    fn spread(self, simd: S, last: Self, out: &mut [u8], n: usize) {
        let (a, b) = self.split();
        let (c, d) = last.split();
        let (low, high) = out.split_at_mut(N * n);
        a.spread(simd, c, low, n);
        b.spread(simd, d, high, n);
    }
}

/// The rounding high multiply as x86 has it in one instruction, called
/// through `fearless_simd`'s kernels, which take an instruction set's token
/// as the proof that the instruction is there.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod native {
    #[cfg(target_arch = "x86")]
    use core::arch::x86::{
        __m128i, __m256i, __m512i, _mm_mulhrs_epi16, _mm_set1_epi16, _mm256_mulhrs_epi16,
        _mm256_set1_epi16, _mm512_mulhrs_epi16, _mm512_set1_epi16,
    };
    #[cfg(target_arch = "x86_64")]
    use core::arch::x86_64::{
        __m128i, __m256i, __m512i, _mm_mulhrs_epi16, _mm_set1_epi16, _mm256_mulhrs_epi16,
        _mm256_set1_epi16, _mm512_mulhrs_epi16, _mm512_set1_epi16,
    };

    fearless_simd::kernel!(
        #[inline(always)]
        pub(super) fn mulhrs_128(_sse: Sse4_2, v: __m128i, q: i16) -> __m128i {
            _mm_mulhrs_epi16(v, _mm_set1_epi16(q))
        }
    );

    fearless_simd::kernel!(
        #[inline(always)]
        pub(super) fn mulhrs_256(_avx2: Avx2, v: __m256i, q: i16) -> __m256i {
            _mm256_mulhrs_epi16(v, _mm256_set1_epi16(q))
        }
    );

    fearless_simd::kernel!(
        #[inline(always)]
        pub(super) fn mulhrs_512(_avx512: Avx512, v: __m512i, q: i16) -> __m512i {
            _mm512_mulhrs_epi16(v, _mm512_set1_epi16(q))
        }
    );
}

/// The rounding high multiply as AArch64 has it in one instruction, which
/// doubles the product, rounds it and keeps its high half, saturating: the
/// arithmetic of [`kernels::mulhrs`] wherever the doubled product fits 32
/// bits, which every one does but that of -32768 by itself.
#[cfg(target_arch = "aarch64")]
mod native {
    use core::arch::aarch64::{int16x8_t, vqrdmulhq_n_s16};

    fearless_simd::kernel!(
        #[inline(always)]
        pub(super) fn mulhrs_128(_neon: Neon, v: int16x8_t, q: i16) -> int16x8_t {
            vqrdmulhq_n_s16(v, q)
        }
    );
}

/// A lifting step: `x` updated from the sum of `a` and `b`, [`W`] samples
/// at a time by `wide`, then [`N`] by `half` where as many are left, and
/// the rest by `tail`. `wide` and `half` take a vector of `x` and the
/// vectors of `a` and `b` over it, which each takes as its wavelet does:
/// the 5/3 halving their sum worked out whole, the 9/7 saturating it.
#[inline(always)]
fn lift_lines<S: Simd>(
    simd: S,
    x: &mut [i16],
    a: &[i16],
    b: &[i16],
    wide: impl Fn(i16x32<S>, i16x32<S>, i16x32<S>) -> i16x32<S>,
    half: impl Fn(i16x16<S>, i16x16<S>, i16x16<S>) -> i16x16<S>,
    tail: impl Fn(&mut [i16], &[i16], &[i16]),
) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let (xs, x) = x.as_chunks_mut::<W>();
    let (av, a) = a.as_chunks::<W>();
    let (bv, b) = b.as_chunks::<W>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let (a, b) = (i16x32::from_slice(simd, a), i16x32::from_slice(simd, b));
        wide(i16x32::from_slice(simd, x), a, b).store_slice(x);
    }
    let (xs, x) = x.as_chunks_mut::<N>();
    let (av, a) = a.as_chunks::<N>();
    let (bv, b) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let (a, b) = (i16x16::from_slice(simd, a), i16x16::from_slice(simd, b));
        half(i16x16::from_slice(simd, x), a, b).store_slice(x);
    }
    tail(x, a, b);
}

/// A line changed in place: [`W`] samples at a time by `wide`, then [`N`]
/// by `half` where as many are left, giving the rest.
#[inline(always)]
fn each<S: Simd>(
    simd: S,
    x: &mut [i16],
    wide: impl Fn(i16x32<S>) -> i16x32<S>,
    half: impl Fn(i16x16<S>) -> i16x16<S>,
) -> &mut [i16] {
    let (xs, x) = x.as_chunks_mut::<W>();
    for x in xs {
        wide(i16x32::from_slice(simd, x)).store_slice(x);
    }
    let (xs, x) = x.as_chunks_mut::<N>();
    for x in xs {
        half(i16x16::from_slice(simd, x)).store_slice(x);
    }
    x
}

/// The 5/3's steps in 16 bits: the update `x -= (a + b + 2) >> 2` of even
/// samples, or the prediction `x += (a + b) >> 1` of odd ones, the term
/// worked out whole and `x` saturating, as the scalar kernels do.
#[inline(always)]
fn rev_step<S: Simd>(simd: S, update: bool, x: &mut [i16], a: &[i16], b: &[i16]) {
    let step = |x: &mut [i16], a: &[i16], b: &[i16]| {
        if update {
            kernels::rev_update_i16(x, a, b);
        } else {
            kernels::rev_predict_i16(x, a, b);
        }
    };
    lift_lines(
        simd,
        x,
        a,
        b,
        #[inline(always)]
        |v: i16x32<S>, a, b| rev_lanes(update, v, a, b),
        #[inline(always)]
        |v: i16x16<S>, a, b| rev_lanes(update, v, a, b),
        step,
    );
}

/// `floor((a + b) / 2)` of each lane, as [`kernels::half_sum`].
#[inline(always)]
fn half_sum<S: Simd, V: Lanes<S>>(a: V, b: V) -> V {
    (a & b) + ((a ^ b) >> 1)
}

/// A step of the 5/3 on the lanes `v`, updated from the two lines `a` and
/// `b`, as [`kernels::rev_update_i16`] and [`kernels::rev_predict_i16`]
/// take each.
#[inline(always)]
fn rev_lanes<S: Simd, V: Lanes<S>>(update: bool, v: V, a: V, b: V) -> V {
    let h = half_sum(a, b);
    if update {
        v.saturating_sub(h - (h >> 1))
    } else {
        v.saturating_add(h)
    }
}

pub(crate) fn rev_update_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => rev_step(simd, true, x, a, b));
}

pub(crate) fn rev_predict_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => rev_step(simd, false, x, a, b));
}

#[inline(always)]
fn interleave16<S: Simd>(simd: S, out: &mut [i16], lo: &[i16], hi: &[i16], lo_first: bool) {
    let (first, second) = if lo_first { (lo, hi) } else { (hi, lo) };
    let pairs = (out.len() / 2).min(first.len()).min(second.len());
    // The pairs taken 32 at a time, and with them those taken 16 at a time.
    let wide = pairs / W * W;
    let whole = pairs / N * N;
    let (os, _) = out[..2 * wide].as_chunks_mut::<{ 2 * W }>();
    let (fs, _) = first[..wide].as_chunks::<W>();
    let (ss, _) = second[..wide].as_chunks::<W>();
    for ((o, f), s) in os.iter_mut().zip(fs).zip(ss) {
        let (low, high) = i16x32::from_slice(simd, f).interleave(i16x32::from_slice(simd, s));
        low.store_slice(&mut o[..W]);
        high.store_slice(&mut o[W..]);
    }
    let (os, _) = out[2 * wide..2 * whole].as_chunks_mut::<{ 2 * N }>();
    let (fs, _) = first[wide..whole].as_chunks::<N>();
    let (ss, _) = second[wide..whole].as_chunks::<N>();
    for ((o, f), s) in os.iter_mut().zip(fs).zip(ss) {
        let (low, high) = i16x16::from_slice(simd, f).interleave(i16x16::from_slice(simd, s));
        low.store_slice(&mut o[..N]);
        high.store_slice(&mut o[N..]);
    }
    let (lo, hi) = (&lo[whole.min(lo.len())..], &hi[whole.min(hi.len())..]);
    kernels::interleave(&mut out[2 * whole..], lo, hi, lo_first);
}

/// A line's halves interleaved into its row `out` of a level of 16-bit
/// samples held whole, as [`interleave16`] interleaves them: `lo` and
/// `hi` hold the halves from their first samples on, `l` and `h` of them
/// the line's. Where the row runs on to a whole vector past the line and
/// the halves hold whole vectors past the line's, as a level held whole
/// lays them out, the line is written a whole vector at a time, with no
/// sample moved alone: the samples it writes past the line's lie between
/// the lines, never read as a line's.
#[inline(always)]
fn interleave16_row<S: Simd>(
    simd: S,
    out: &mut [i16],
    lo: &[i16],
    hi: &[i16],
    (l, h): (usize, usize),
    lo_first: bool,
) {
    let width = l + h;
    let pairs = width.div_ceil(2);
    let reach = pairs.next_multiple_of(N);
    if out.len() < width.next_multiple_of(N) || lo.len() < reach || hi.len() < reach {
        interleave16(simd, &mut out[..width], &lo[..l], &hi[..h], lo_first);
        return;
    }
    let (first, second) = if lo_first { (lo, hi) } else { (hi, lo) };
    let mut k = 0;
    while pairs - k >= W {
        let f = i16x32::from_slice(simd, &first[k..k + W]);
        let s = i16x32::from_slice(simd, &second[k..k + W]);
        let (low, high) = f.interleave(s);
        low.store_slice(&mut out[2 * k..2 * k + W]);
        high.store_slice(&mut out[2 * k + W..2 * k + 2 * W]);
        k += W;
    }
    while k < pairs {
        let f = i16x16::from_slice(simd, &first[k..k + N]);
        let s = i16x16::from_slice(simd, &second[k..k + N]);
        let (low, high) = f.interleave(s);
        low.store_slice(&mut out[2 * k..2 * k + N]);
        // The second vector's pairs, where the line has any: the row runs
        // on to the whole vector either store ends at.
        if pairs - k > N / 2 {
            high.store_slice(&mut out[2 * k + N..2 * k + 2 * N]);
        }
        k += N;
    }
}

#[cfg(test)]
pub(crate) fn interleave_i16(
    level: Level,
    out: &mut [i16],
    lo: &[i16],
    hi: &[i16],
    lo_first: bool,
) {
    dispatch!(level, simd => interleave16(simd, out, lo, hi, lo_first));
}

/// A level's lines of the 5/3 in 16 bits held whole lifted down the
/// columns ([`kernels::lift_lines`]), under one dispatch.
pub(crate) fn lift_rev_i16(
    level: Level,
    even: &mut [i16],
    odd: &mut [i16],
    w: usize,
    even_first: bool,
) {
    dispatch!(level, simd => kernels::lift_lines(
        even,
        odd,
        w,
        even_first,
        2,
        #[inline(always)]
        |s, x, a, b| rev_step(simd, s == 0, x, a, b),
    ));
}

/// A level's lines of the 9/7 in 16-bit fixed point held whole lifted down
/// the columns, every sample at its own value ([`kernels::lift_lines`]),
/// under one dispatch.
pub(crate) fn lift_fix(
    level: Level,
    even: &mut [i16],
    odd: &mut [i16],
    w: usize,
    even_first: bool,
) {
    dispatch!(level, simd => kernels::lift_lines(
        even,
        odd,
        w,
        even_first,
        4,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => fix_step(simd, Lift::DeltaWhole, x, a, b),
            1 => fix_step(simd, Lift::GammaWhole, x, a, b),
            2 => fix_step(simd, Lift::BetaWhole, x, a, b),
            _ => fix_step(simd, Lift::AlphaWhole, x, a, b),
        },
    ));
}

/// A level's lines of the 5/3 in 16 bits synthesised horizontally at once
/// ([`kernels::across_tight`]): their halves `stride` samples apart in `lo`
/// and `hi`, the lines one after another in `out`.
pub(crate) fn across_rev_i16_tight(
    level: Level,
    lo: &mut [i16],
    hi: &mut [i16],
    stride: usize,
    out: &mut [i16],
    out_stride: usize,
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across_tight(
        lo,
        hi,
        stride,
        out,
        out_stride,
        plan,
        2,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => rev_step(simd, true, x, a, b),
            _ => rev_step(simd, false, x, a, b),
        },
        |_| {},
        #[inline(always)]
        |out, lo, hi, lens, first| interleave16_row(simd, out, lo, hi, lens, first),
    ));
}

/// A level's lines of the 9/7 in 16-bit fixed point synthesised
/// horizontally at once, each as [`across_fix`] synthesises a line
/// ([`kernels::across_tight`]): their halves `stride` samples apart in `lo`
/// and `hi`, the lines one after another in `out`.
pub(crate) fn across_fix_tight(
    level: Level,
    lo: &mut [i16],
    hi: &mut [i16],
    stride: usize,
    out: &mut [i16],
    out_stride: usize,
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across_tight(
        lo,
        hi,
        stride,
        out,
        out_stride,
        plan,
        4,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => fix_step(simd, Lift::Delta, x, a, b),
            1 => fix_step(simd, Lift::Gamma, x, a, b),
            2 => fix_step(simd, Lift::Beta, x, a, b),
            _ => fix_step(simd, Lift::Alpha, x, a, b),
        },
        #[inline(always)]
        |x| double16(simd, x),
        #[inline(always)]
        |out, lo, hi, lens, first| interleave16_row(simd, out, lo, hi, lens, first),
    ));
}

/// The wavelet of a level's lines synthesised in groups ([`across_groups`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wavelet {
    /// The 9/7 in 16-bit fixed point, odd samples held at half their value
    /// through the steps and doubled after them ([`fix_lanes`]).
    Fix,
    /// The 5/3 in 16 bits ([`rev_lanes`]).
    Rev,
}

/// A level's lines of the 9/7 in 16-bit fixed point synthesised
/// horizontally in groups ([`across_groups`]), as [`across_fix_tight`]
/// synthesises them from halves extended at their margins.
pub(crate) fn across_fix_groups(
    level: Level,
    lo: &[i16],
    hi: &[i16],
    out: &mut [i16],
    plan: &Groups,
) {
    dispatch!(level, simd => groups16(simd, Wavelet::Fix, lo, hi, out, plan));
}

/// A level's lines of the 5/3 in 16 bits synthesised horizontally in groups
/// ([`across_groups`]), as [`across_rev_i16_tight`] synthesises them from
/// halves extended at their margins.
pub(crate) fn across_rev_i16_groups(
    level: Level,
    lo: &[i16],
    hi: &[i16],
    out: &mut [i16],
    plan: &Groups,
) {
    dispatch!(level, simd => groups16(simd, Wavelet::Rev, lo, hi, out, plan));
}

/// [`across_groups`] in the widest vector the instruction set has: one
/// AVX-512 register, else 16 lanes; its swizzles within each 128-bit block
/// where a group lies inside one and the instruction set swizzles so
/// ([`in_blocks`]).
#[inline(always)]
fn groups16<S: Simd>(
    simd: S,
    wavelet: Wavelet,
    lo: &[i16],
    hi: &[i16],
    out: &mut [i16],
    plan: &Groups,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if simd.level().as_avx512().is_some() {
        across_groups::<S, i16x32<S>, false>(simd, wavelet, lo, hi, out, plan);
        return;
    }
    if in_blocks(simd, 2 * plan.group) {
        across_groups::<S, i16x16<S>, true>(simd, wavelet, lo, hi, out, plan);
    } else {
        across_groups::<S, i16x16<S>, false>(simd, wavelet, lo, hi, out, plan);
    }
}

/// A swizzle's bytes that take for each lane, `place` in a group that
/// starts at lane `start`, the lane of its group `off` places from its
/// own, kept within the group's first `len`: a lane's two bytes, `2k` and
/// `2k + 1`, in each of its own. `None` where each of the group's first
/// `own` lanes would take itself, which is where the other half has as
/// many samples as this one and more and `off` is 0. Where `in_blocks`
/// ([`in_blocks`]) the swizzle is taken within each 128-bit block, which
/// holds the whole group, and `k` counts from the block's first lane.
#[inline(always)]
fn neighbours<S: Simd, V: Lanes<S>>(
    simd: S,
    place: V,
    start: V,
    off: i16,
    (own, len): (usize, usize),
    in_blocks: bool,
) -> Option<<V as Bytes>::Bytes> {
    if off == 0 && own <= len {
        return None;
    }
    let k = (place + V::splat(simd, off))
        .max(V::splat(simd, 0))
        .min(V::splat(simd, len as i16 - 1));
    let k = if in_blocks {
        (start + k) & (BLOCK16 as i16 - 1)
    } else {
        start + k
    };
    Some((k * V::splat(simd, 514) + V::splat(simd, 256)).to_bytes())
}

/// The lanes of `v` that `from` swizzles each lane's from
/// ([`neighbours`]), or `v` itself: within each 128-bit block where
/// `in_blocks`.
#[inline(always)]
fn take<S: Simd, V: Lanes<S>>(v: V, from: Option<<V as Bytes>::Bytes>, in_blocks: bool) -> V {
    match from {
        Some(from) if in_blocks => v.swizzle_dyn_within_blocks(from),
        Some(from) => v.swizzle_dyn(from),
        None => v,
    }
}

/// The 16-bit lanes of a 128-bit block.
const BLOCK16: usize = 8;

/// Whether a level's groups of `bytes` bytes each take their swizzles
/// within each 128-bit block of a vector: where a group lies inside one
/// and the instruction set swizzles by blocks ([`block_swizzles`]).
#[inline(always)]
fn in_blocks<S: Simd>(simd: S, bytes: usize) -> bool {
    bytes <= 16 && block_swizzles(simd)
}

/// Whether the instruction set swizzles a 128-bit block's bytes in one
/// instruction and a whole vector's of several blocks only in several:
/// SSE4.2 (`pshufb`) and AVX2 (`vpshufb`; across a vector of two blocks
/// four instructions, and of four blocks sixteen, besides loads of their
/// indices). AVX-512 swizzles a whole vector's bytes in one (`vpermb`).
#[inline(always)]
fn block_swizzles<S: Simd>(simd: S) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        let level = simd.level();
        level.as_sse4_2().is_some() && level.as_avx512().is_none()
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        let _ = simd;
        false
    }
}

/// Step `s` of `wavelet` on the lanes `v` from the lanes `a` and `b` either
/// side of each ([`fix_lanes`], [`rev_lanes`]).
#[inline(always)]
fn group_step<S: Simd, V: Lanes<S>>(simd: S, wavelet: Wavelet, s: usize, v: V, a: V, b: V) -> V {
    match (wavelet, s) {
        (Wavelet::Fix, 0) => fix_lanes(simd, Lift::Delta, v, a, b),
        (Wavelet::Fix, 1) => fix_lanes(simd, Lift::Gamma, v, a, b),
        (Wavelet::Fix, 2) => fix_lanes(simd, Lift::Beta, v, a, b),
        (Wavelet::Fix, _) => fix_lanes(simd, Lift::Alpha, v, a, b),
        (Wavelet::Rev, s) => rev_lanes(s == 0, v, a, b),
    }
}

/// Each lane's index, of the widest vector of 16-bit lanes.
const LANES: [i16; W] = {
    let mut lanes = [0; W];
    let mut j = 0;
    while j < W {
        lanes[j] = j as i16;
        j += 1;
    }
    lanes
};

/// A level's lines of 16-bit samples synthesised horizontally, a vector of
/// lines at a time: their halves lie as `plan` says ([`Groups`]), a group
/// of a vector's lanes each, and the vector's lines are lifted together,
/// the odd samples restored and the halves interleaved in registers, then
/// stored a vector of the rows `out` holds at a time, `2 * plan.group`
/// samples a row.
///
/// A step updates each sample of a half from the two samples of the other
/// half either side of it, which a swizzle takes from their group. Past
/// either end of a line, the symmetric extension (F.3.7) gives the sample
/// of the other half at that end: of a line of two samples and more, the
/// position one past an end reflects to the one before it. The extension
/// of [`kernels::across_tight`] keeps its margins at the samples they
/// reflect, step by step, for each step makes a margin's sample from the
/// reflections of what it makes the sample from, in the other order, which
/// the steps' sums do not depend on: so the lines come to the same samples
/// with no margin to fill, and no lane spent on one. The lanes past a
/// half's samples are of no line, and land only where the row runs on past
/// the line's.
///
/// On short lines that leaves a few instructions a line, where the steps
/// over lines extended at their margins spent most of theirs on the
/// margins, on lanes between the lines' and on interleaving each line
/// alone.
///
/// Where `BLOCKS` a group lies inside a 128-bit block and the swizzles
/// are taken within each block ([`in_blocks`]).
///
/// Inlined only without debug assertions: an unoptimised build inlines
/// it too, a frame of its own for each of [`groups16`]'s three, and at the
/// scalar fallback level, whose vectors are arrays, they took
/// [`across_fix_groups`]' frame to 0.7 MB, past a main thread's stack.
#[cfg_attr(not(debug_assertions), inline(always))]
fn across_groups<S: Simd, V: Lanes<S>, const BLOCKS: bool>(
    simd: S,
    wavelet: Wavelet,
    lo: &[i16],
    hi: &[i16],
    out: &mut [i16],
    plan: &Groups,
) {
    let (n, g) = (V::LEN, plan.group);
    let fits = g.is_power_of_two()
        && g <= n
        && (1..=g).contains(&plan.lo)
        && (1..=g).contains(&plan.hi)
        && out.len() == plan.lines * 2 * g;
    debug_assert!(
        fits,
        "{} samples of lines in groups of {n}: {plan:?}",
        out.len()
    );
    if !fits {
        return;
    }
    // Each lane's place in its group, and where its group starts.
    let lane = V::from_slice(simd, &LANES[..n]);
    let place = lane & (g as i16 - 1);
    let start = lane - place;
    // The low-pass half's steps read the high-pass samples before and at a
    // sample's place where a line starts with a low-pass sample, else at
    // and after it; the high-pass half's the other way about.
    let (lo_off, hi_off) = if plan.lo_first { (-1, 0) } else { (0, -1) };
    let (lo_len, hi_len) = (plan.lo, plan.hi);
    let lo_from = [
        neighbours(simd, place, start, lo_off, (lo_len, hi_len), BLOCKS),
        neighbours(simd, place, start, lo_off + 1, (lo_len, hi_len), BLOCKS),
    ];
    let hi_from = [
        neighbours(simd, place, start, hi_off, (hi_len, lo_len), BLOCKS),
        neighbours(simd, place, start, hi_off + 1, (hi_len, lo_len), BLOCKS),
    ];
    let steps = match wavelet {
        Wavelet::Fix => 4,
        Wavelet::Rev => 2,
    };
    // A vector of each half holds `n / g` lines, which make `2 * n`
    // samples of rows.
    for (c, rows) in out.chunks_mut(2 * n).enumerate() {
        let at = c * n;
        let (Some(l), Some(h)) = (lo.get(at..at + n), hi.get(at..at + n)) else {
            debug_assert!(
                false,
                "halves of {} and {} for {plan:?}",
                lo.len(),
                hi.len()
            );
            return;
        };
        let (mut l, mut h) = (V::from_slice(simd, l), V::from_slice(simd, h));
        for s in 0..steps {
            if s % 2 == 0 {
                let [a, b] = lo_from;
                l = group_step(simd, wavelet, s, l, take(h, a, BLOCKS), take(h, b, BLOCKS));
            } else {
                let [a, b] = hi_from;
                h = group_step(simd, wavelet, s, h, take(l, a, BLOCKS), take(l, b, BLOCKS));
            }
        }
        if wavelet == Wavelet::Fix {
            h = h.saturating_add(h);
        }
        let (x, y) = if plan.lo_first {
            l.interleave(h)
        } else {
            h.interleave(l)
        };
        if rows.len() == 2 * n {
            x.store_slice(&mut rows[..n]);
            y.store_slice(&mut rows[n..]);
        } else {
            // The last lines, fewer than a vector holds.
            let mut whole = [0i16; 2 * W];
            x.store_slice(&mut whole[..n]);
            y.store_slice(&mut whole[n..2 * n]);
            let len = rows.len();
            rows.copy_from_slice(&whole[..len]);
        }
    }
}

/// A line of the 5/3 in 16 bits synthesised horizontally
/// ([`kernels::across`]): its two steps and the interleaving of its halves.
pub(crate) fn across_rev_i16(
    level: Level,
    lo: &mut [i16],
    hi: &mut [i16],
    out: &mut [i16],
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across(
        lo,
        hi,
        out,
        plan,
        2,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => rev_step(simd, true, x, a, b),
            _ => rev_step(simd, false, x, a, b),
        },
        |_| {},
        #[inline(always)]
        |out, lo, hi, lo_first| interleave16(simd, out, lo, hi, lo_first),
    ));
}
/// A line of the 9/7 in 16-bit fixed point synthesised horizontally, the
/// samples [`kernels::across`] gives: in one sweep ([`sweep_fix`]) at
/// AVX-512, where the halves hold what a sweep reads ([`Across::sweep`]),
/// which a decoder's do, and otherwise step by step
/// ([`across_fix_steps`]). A sweep leaves the halves as they were.
///
/// A sweep moves a step's results a sample along from one register to the
/// next, which a register of 512 bits does in an instruction or two. The
/// narrower sets take two for each 256 bits, and as many again to
/// interleave them: at AVX2 a sweep is slower than the steps on lines of
/// 512 samples and more, so those sets keep the steps.
pub(crate) fn across_fix(
    level: Level,
    lo: &mut [i16],
    hi: &mut [i16],
    out: &mut [i16],
    plan: &Across,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx512) = level.as_avx512()
        && let Some((l, h)) = plan.sweep(W, lo.len(), hi.len(), out.len())
    {
        avx512.vectorize(
            #[inline(always)]
            || sweep_fix(avx512, lo, hi, out, l, h, plan.lo_first),
        );
        return;
    }
    across_fix_steps(level, lo, hi, out, plan);
}
/// A line's horizontal synthesis in one sweep: the four steps, the odd
/// samples doubled back and the interleaving, [`W`] pairs of samples at a
/// time, each sample read once and each result written once.
///
/// A step updates one half from the other read at two places a sample
/// apart, so a block of a step's results waits for one sample of the next
/// block of the step before. Rather than wait, each step runs a sample
/// behind the one before it: the block it needs is then the last sample of
/// the block before and all but the last of this one, which the registers
/// hold. Counting pairs from the columns' first, with `b` the place of a
/// block's first pair, a block makes
///
/// - the even samples after the first step from `b + 2`,
/// - the odd samples after the second from `b + 1`,
/// - the even samples after the third from `b + 1`,
/// - the odd samples after the fourth from `b`,
///
/// and its pairs are those from `b`. The block before the columns' first
/// only primes the registers: of what it makes, the last few samples are
/// true, which are those the first block of the line takes. `l` and `h`
/// are the places of pair 0 in the halves ([`Across::sweep`]).
#[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn sweep_fix<S: Simd>(
    simd: S,
    lo: &[i16],
    hi: &[i16],
    out: &mut [i16],
    l: usize,
    h: usize,
    lo_first: bool,
) {
    let blocks = out.len().div_ceil(2 * W);
    let (los, _) = lo[l + 2 - W..l + 2 + W * blocks].as_chunks::<W>();
    let (befores, _) = hi[h + 1 - W..h + 1 + W * blocks].as_chunks::<W>();
    let (afters, _) = hi[h + 2 - W..h + 2 + W * blocks].as_chunks::<W>();
    let mut blocks = los.iter().zip(befores).zip(afters);
    let zero = i16x32::splat(simd, 0);
    let mut held = [zero; 3];
    if let Some(((lo, before), after)) = blocks.next() {
        sweep_block(simd, &mut held, lo, before, after, lo_first);
    }
    for (o, ((lo, before), after)) in out.chunks_mut(2 * W).zip(blocks) {
        let (low, high) = sweep_block(simd, &mut held, lo, before, after, lo_first);
        if let Ok(o) = <&mut [i16; 2 * W]>::try_from(&mut *o) {
            low.store_slice(&mut o[..W]);
            high.store_slice(&mut o[W..]);
        } else {
            // The line's last pairs, fewer than a block.
            let mut pairs = [0i16; 2 * W];
            low.store_slice(&mut pairs[..W]);
            high.store_slice(&mut pairs[W..]);
            o.copy_from_slice(&pairs[..o.len()]);
        }
    }
}

/// A block of a sweep ([`sweep_fix`]): its pairs, as the two vectors the
/// line takes them in. `lo` holds the block's even samples from two past
/// its first pair, `before` its odd samples from one past and `after`
/// those from two past; `held` has the block before's even samples after
/// the first step, odd after the second and even after the third, and is
/// left with this block's.
#[cfg(any(test, target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn sweep_block<S: Simd>(
    simd: S,
    held: &mut [i16x32<S>; 3],
    lo: &[i16; W],
    before: &[i16; W],
    after: &[i16; W],
    lo_first: bool,
) -> (i16x32<S>, i16x32<S>) {
    let before = i16x32::from_slice(simd, before);
    let after = i16x32::from_slice(simd, after);
    let a = fix_lanes(
        simd,
        Lift::Delta,
        i16x32::from_slice(simd, lo),
        before,
        after,
    );
    let even = held[0].slide::<{ W - 1 }>(a);
    let b = fix_lanes(simd, Lift::Gamma, before, even, a);
    let odd = held[1].slide::<{ W - 1 }>(b);
    let c = fix_lanes(simd, Lift::Beta, even, odd, b);
    let even = held[2].slide::<{ W - 1 }>(c);
    let d = fix_lanes(simd, Lift::Alpha, odd, even, c);
    *held = [a, b, c];
    let d = d.saturating_add(d);
    if lo_first {
        even.interleave(d)
    } else {
        d.interleave(c)
    }
}

/// A line of the 9/7 in 16-bit fixed point synthesised horizontally
/// ([`kernels::across`]): its four steps, the odd samples doubled back, and
/// the interleaving of its halves.
pub(crate) fn across_fix_steps(
    level: Level,
    lo: &mut [i16],
    hi: &mut [i16],
    out: &mut [i16],
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across(
        lo,
        hi,
        out,
        plan,
        4,
        #[inline(always)]
        |s, x, a, b| match s {
            0 => fix_step(simd, Lift::Delta, x, a, b),
            1 => fix_step(simd, Lift::Gamma, x, a, b),
            2 => fix_step(simd, Lift::Beta, x, a, b),
            _ => fix_step(simd, Lift::Alpha, x, a, b),
        },
        #[inline(always)]
        |x| double16(simd, x),
        #[inline(always)]
        |out, lo, hi, lo_first| interleave16(simd, out, lo, hi, lo_first),
    ));
}

/// Sixteen pixels through the reversible colour transform, as
/// [`kernels::rct_pixel_i16`] takes one: red, green and blue of luma `l`
/// and chroma `cu` and `cv`, saturating.
#[inline(always)]
fn rct_lanes<S: Simd, V: Lanes<S>>(l: V, cu: V, cv: V) -> [V; 3] {
    let g = l.saturating_sub(half_sum(cu, cv) >> 1);
    [cv.saturating_add(g), g, cu.saturating_add(g)]
}

/// The reversible colour transform in place.
#[inline(always)]
fn rct<S: Simd>(simd: S, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    let (y, cb, cr) = colour(
        simd,
        y,
        cb,
        cr,
        #[inline(always)]
        |l: i16x32<S>, cu, cv| rct_lanes(l, cu, cv),
        #[inline(always)]
        |l: i16x16<S>, cu, cv| rct_lanes(l, cu, cv),
    );
    kernels::rct_i16(y, cb, cr);
}

/// A colour transform of three lines in place: [`W`] pixels at a time by
/// `wide`, then [`N`] by `half` where as many are left, giving the rest of
/// each line. `wide` and `half` take luma and the two chroma and give red,
/// green and blue.
#[inline(always)]
fn colour<'t, S: Simd>(
    simd: S,
    y: &'t mut [i16],
    cb: &'t mut [i16],
    cr: &'t mut [i16],
    wide: impl Fn(i16x32<S>, i16x32<S>, i16x32<S>) -> [i16x32<S>; 3],
    half: impl Fn(i16x16<S>, i16x16<S>, i16x16<S>) -> [i16x16<S>; 3],
) -> (&'t mut [i16], &'t mut [i16], &'t mut [i16]) {
    let len = y.len().min(cb.len()).min(cr.len());
    let (y, cb, cr) = (&mut y[..len], &mut cb[..len], &mut cr[..len]);
    let (ys, y) = y.as_chunks_mut::<W>();
    let (us, cb) = cb.as_chunks_mut::<W>();
    let (vs, cr) = cr.as_chunks_mut::<W>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let [r, g, b] = wide(
            i16x32::from_slice(simd, y),
            i16x32::from_slice(simd, u),
            i16x32::from_slice(simd, v),
        );
        r.store_slice(y);
        g.store_slice(u);
        b.store_slice(v);
    }
    let (ys, y) = y.as_chunks_mut::<N>();
    let (us, cb) = cb.as_chunks_mut::<N>();
    let (vs, cr) = cr.as_chunks_mut::<N>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let [r, g, b] = half(
            i16x16::from_slice(simd, y),
            i16x16::from_slice(simd, u),
            i16x16::from_slice(simd, v),
        );
        r.store_slice(y);
        g.store_slice(u);
        b.store_slice(v);
    }
    (y, cb, cr)
}

pub(crate) fn rct_i16(level: Level, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    dispatch!(level, simd => rct(simd, y, cb, cr));
}

/// Sixteen pixels as words, from their channels held two to a 16-bit lane:
/// a lane of `first` has the pixel's first channel in its low byte and its
/// second in its high byte, and a lane of `last` its third and fourth.
#[inline(always)]
fn join<S: Simd>(simd: S, first: i16x16<S>, last: i16x16<S>) -> i32x16<S> {
    let (a, b) = first.widen();
    let (c, d) = last.widen();
    // Widening carries a lane's top bit through the word's upper half: the
    // mask takes it from the first two channels, and the shift from the
    // last two.
    (a.combine(b) & i32x16::splat(simd, 0xFFFF)) | (c.combine(d) << 16)
}

/// A vector's samples of each of up to four rows from `x0` on, and zeros
/// for the rows there are not.
#[inline(always)]
fn load16<S: Simd, V: Lanes<S>>(simd: S, rows: &[&[i16]], x0: usize) -> [V; 4] {
    let mut channels = [V::splat(simd, 0); 4];
    for (v, row) in channels.iter_mut().zip(rows) {
        *v = V::from_slice(simd, &row[x0..x0 + V::LEN]);
    }
    channels
}

/// Rows of 16-bit integer samples of 8-bit components to interleaved
/// bytes, as [`kernels::pack_int`] does, or where `mct`, the first three
/// through the colour transform on their way, as [`kernels::rct_pack_int`]
/// does.
#[inline(always)]
fn pack16<S: Simd>(simd: S, mct: bool, rgba: bool, out: &mut [u8], rows: &[&[i16]], width: usize) {
    let n = rows.len();
    assert!(n <= 4, "{n} channels packed into pixels of at most 4");
    assert!(!mct || n >= 3, "{n} rows for a colour transform of three");
    assert!(!rgba || n < 4, "{n} channels widened to RGBA");
    let size = if rgba { 4 } else { n };
    let wide = width / W * W;
    let whole = width / N * N;
    for x0 in (0..wide).step_by(W) {
        pack16_lanes::<S, i16x32<S>>(simd, (mct, rgba), out, rows, x0);
    }
    for x0 in (wide..whole).step_by(N) {
        pack16_lanes::<S, i16x16<S>>(simd, (mct, rgba), out, rows, x0);
    }
    let tail: [&[i16]; 4] = std::array::from_fn(|c| rows.get(c).map_or(&[][..], |r| &r[whole..]));
    let (out, tail) = (&mut out[whole * size..], &tail[..n]);
    match (mct, rgba) {
        (true, false) => kernels::rct_pack_int(out, tail, width - whole),
        (false, false) => kernels::pack_int(out, tail, width - whole),
        (true, true) => kernels::rct_pack_int_rgba(out, tail, width - whole),
        (false, true) => kernels::pack_int_rgba(out, tail, width - whole),
    }
}

/// A vector's pixels of `n` channels, 1 to 3, as [`Lanes::spread`] takes
/// them, a lane of `first` with a pixel's first channel in its low byte
/// and its second in its high byte and a lane of `last` its third, as
/// RGBA, as [`rgba_words`] makes them.
#[inline(always)]
fn rgba_pairs<S: Simd, V: Lanes<S>>(simd: S, [first, last]: [V; 2], n: usize) -> [V; 2] {
    // Alpha of 255 in a lane's high byte.
    let opaque = V::splat(simd, (0xFF00_u16).cast_signed());
    match n {
        1 => [first | (first << 8), first | opaque],
        2 => {
            let grey = first & V::splat(simd, 0xFF);
            [grey | (grey << 8), grey | (first & opaque)]
        }
        _ => [first, last | opaque],
    }
}

/// A vector's pixels from `x0` on, as [`pack16`] packs them. Inlined only
/// without debug assertions, as [`pack_fix_lanes`].
#[cfg_attr(not(debug_assertions), inline(always))]
fn pack16_lanes<S: Simd, V: Lanes<S>>(
    simd: S,
    (mct, rgba): (bool, bool),
    out: &mut [u8],
    rows: &[&[i16]],
    x0: usize,
) {
    let n = rows.len();
    let (low, high, level) = (V::splat(simd, 0), V::splat(simd, 255), V::splat(simd, 128));
    let mut channels = load16::<S, V>(simd, rows, x0);
    if mct {
        let [l, cu, cv, _] = channels;
        let [r, g, b] = rct_lanes(l, cu, cv);
        (channels[0], channels[1], channels[2]) = (r, g, b);
    }
    // Channels 0 and 1 of each pixel, then channels 2 and 3.
    let mut pairs = [low; 2];
    for (c, v) in channels[..n].iter().enumerate() {
        let v = v.saturating_add(level).max(low).min(high);
        pairs[c / 2] |= v << (8 * (c % 2) as u32);
    }
    if rgba {
        let [first, last] = rgba_pairs(simd, pairs, n);
        first.spread(simd, last, &mut out[x0 * 4..(x0 + V::LEN) * 4], 4);
    } else {
        pairs[0].spread(simd, pairs[1], &mut out[x0 * n..(x0 + V::LEN) * n], n);
    }
}

pub(crate) fn pack_i16(level: Level, out: &mut [u8], rows: &[&[i16]], width: usize) {
    dispatch!(level, simd => pack16(simd, false, false, out, rows, width));
}

/// Rows of 16-bit integer samples of one to three 8-bit components to
/// RGBA pixels ([`rgba_words`]), as [`pack_i16`] packs them, or where
/// `mct`, three through the colour transform, as [`rct_pack_i16`].
pub(crate) fn pack_i16_rgba(
    level: Level,
    mct: bool,
    out: &mut [u8],
    rows: &[&[i16]],
    width: usize,
) {
    dispatch!(level, simd => pack16(simd, mct, true, out, rows, width));
}

/// Rows of luma, the two chroma and any channel after them to interleaved
/// bytes, as [`rct_i16`] and then [`pack_i16`] give them.
pub(crate) fn rct_pack_i16(level: Level, out: &mut [u8], rows: &[&[i16]], width: usize) {
    dispatch!(level, simd => pack16(simd, true, false, out, rows, width));
}

// The irreversible wavelet and colour transform in 16-bit fixed point.

/// A rounding high multiply of each lane by `q`, as [`kernels::mulhrs`],
/// with the products widened to 32 bits, rounded, shifted and narrowed
/// back.
#[inline(always)]
fn mulhrs_wide<S: Simd>(simd: S, v: i16x16<S>, q: i16) -> i16x16<S> {
    let (low, high) = v.widening_mul(i16x16::splat(simd, q));
    let round = i32x8::splat(simd, 1 << 14);
    ((low + round) >> 15).narrow((high + round) >> 15)
}

/// A rounding high multiply of each lane by `q`, as [`kernels::mulhrs`],
/// on a little-endian target.
///
/// The products of the even lanes, and then those of the odd lanes, are
/// each taken whole in 32 bits as sums of adjacent products with every
/// other factor 0, which is one instruction where there is a multiply and
/// add of pairs (x86's `pmaddwd`). They are rounded and shifted there and
/// laid back side by side, an even lane in the low half of its 32 bits and
/// the odd lane after it in the high half.
#[inline(always)]
fn mulhrs_pairs<S: Simd>(simd: S, v: i16x16<S>, q: i16) -> i16x16<S> {
    let pairs = |first: i16, second: i16| {
        let factors: [i16; N] = std::array::from_fn(|i| if i % 2 == 0 { first } else { second });
        v.pairwise_dot_product(i16x16::from_slice(simd, &factors))
    };
    let round = i32x8::splat(simd, 1 << 14);
    let even = (pairs(q, 0) + round) >> 15;
    let odd = (pairs(0, q) + round) >> 15;
    ((even & i32x8::splat(simd, 0xFFFF)) | (odd << 16)).bitcast()
}

/// The 9/7's lifting steps in 16 bits, as [`kernels::irr_delta_i16`] and
/// its siblings do them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lift {
    Delta,
    Gamma,
    Beta,
    Alpha,
    /// The steps on samples all at their value, as
    /// [`kernels::irr_delta_whole_i16`] and its siblings do them.
    DeltaWhole,
    GammaWhole,
    BetaWhole,
    AlphaWhole,
}

#[inline(always)]
fn fix_step<S: Simd>(simd: S, lift: Lift, x: &mut [i16], a: &[i16], b: &[i16]) {
    let tail = |x: &mut [i16], a: &[i16], b: &[i16]| match lift {
        Lift::Delta => kernels::irr_delta_i16(x, a, b),
        Lift::Gamma => kernels::irr_gamma_i16(x, a, b),
        Lift::Beta => kernels::irr_beta_i16(x, a, b),
        Lift::Alpha => kernels::irr_alpha_i16(x, a, b),
        Lift::DeltaWhole => kernels::irr_delta_whole_i16(x, a, b),
        Lift::GammaWhole => kernels::irr_gamma_whole_i16(x, a, b),
        Lift::BetaWhole => kernels::irr_beta_whole_i16(x, a, b),
        Lift::AlphaWhole => kernels::irr_alpha_whole_i16(x, a, b),
    };
    lift_lines(
        simd,
        x,
        a,
        b,
        #[inline(always)]
        |v: i16x32<S>, a, b| fix_lanes(simd, lift, v, a, b),
        #[inline(always)]
        |v: i16x16<S>, a, b| fix_lanes(simd, lift, v, a, b),
        tail,
    );
}

/// A step of the 9/7 in 16 bits on the lanes `v`, updated from the two
/// lines `a` and `b`. Their sum saturates, and so does what `v` becomes,
/// as the scalar kernels' do.
///
/// Every function between here and the vector operations is a generic
/// `#[inline(always)]` one, never a closure bound with `let`: a closure
/// the compiler leaves out of line has no target features, and each
/// vector operation in it becomes a call (the third step did this at
/// AVX2 and SSE4.2).
///
/// Inlined only where debug assertions are off, as in release builds. An
/// unoptimised build keeps every arm of the match in each copy and gives
/// each copy stack of its own: inlined at the eight places a level's
/// steps take it, it made [`lift_fix`]'s frame 1.2 MB at SSE2 and SSE4.2,
/// past the 1 MB a Windows main thread has.
#[cfg_attr(not(debug_assertions), inline(always))]
fn fix_lanes<S: Simd, V: Lanes<S>>(simd: S, lift: Lift, v: V, a: V, b: V) -> V {
    match lift {
        Lift::Delta => v.saturating_sub(fix_sum(a, b).mulhrs(simd, kernels::Q_DELTA)),
        Lift::Gamma => v.saturating_sub(fix_sum(a, b).mulhrs(simd, kernels::Q_GAMMA)),
        Lift::Beta => fix_beta(simd, v, a, b, kernels::Q_BETA),
        Lift::Alpha => v.saturating_add(fix_sum(a, b).mulhrs(simd, kernels::Q_ALPHA)),
        Lift::DeltaWhole => v.saturating_sub(fix_sum(a, b).mulhrs(simd, kernels::Q_DELTA_WHOLE)),
        Lift::GammaWhole => v.saturating_sub(fix_sum(a, b).mulhrs(simd, kernels::Q_GAMMA_WHOLE)),
        Lift::BetaWhole => fix_beta(simd, v, a, b, kernels::Q_BETA_WHOLE),
        Lift::AlphaWhole => {
            let s = fix_sum(a, b);
            v.saturating_add(s.mulhrs(simd, kernels::Q_ALPHA_WHOLE))
                .saturating_add(s)
        }
    }
}

/// The two neighbours' sum, saturated.
///
/// Inlined only where debug assertions are off, as in release builds: an
/// unoptimised build gives each inlined copy stack of its own, and copies
/// of this and [`fix_beta`] in every step of [`lift_fix`] took its frame
/// at AVX-512 from 0.6 MB to 1.1 MB, past the 1 MB a Windows main thread
/// has.
#[cfg_attr(not(debug_assertions), inline(always))]
fn fix_sum<S: Simd, V: Lanes<S>>(a: V, b: V) -> V {
    a.saturating_add(b)
}

/// The third step: its term at 8 times its value, each line's product
/// summed, and rounded by the sample's last bit, as the scalar kernels
/// take it. Inlined only where debug assertions are off, as [`fix_sum`].
#[cfg_attr(not(debug_assertions), inline(always))]
fn fix_beta<S: Simd, V: Lanes<S>>(simd: S, v: V, a: V, b: V, q: i16) -> V {
    let term = a.mulhrs(simd, q).saturating_add(b.mulhrs(simd, q));
    v.saturating_add(term.saturating_add((v & 1) + 3) >> 3)
}

#[cfg(test)]
pub(crate) fn delta_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Delta, x, a, b));
}

#[cfg(test)]
pub(crate) fn gamma_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Gamma, x, a, b));
}

#[cfg(test)]
pub(crate) fn beta_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Beta, x, a, b));
}

#[cfg(test)]
pub(crate) fn alpha_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Alpha, x, a, b));
}

// The steps down the columns, whose samples are all at their value.

pub(crate) fn delta_whole_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::DeltaWhole, x, a, b));
}

pub(crate) fn gamma_whole_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::GammaWhole, x, a, b));
}

pub(crate) fn beta_whole_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::BetaWhole, x, a, b));
}

pub(crate) fn alpha_whole_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::AlphaWhole, x, a, b));
}

/// Multiplies by a factor between 1 and 2, as [`kernels::scale_i16`].
#[inline(always)]
fn scale16<S: Simd>(simd: S, x: &mut [i16], f: f32) {
    let q = kernels::q15(f64::from(f) - 1.0);
    let rest = each(
        simd,
        x,
        #[inline(always)]
        |v| v.saturating_add(v.mulhrs(simd, q)),
        #[inline(always)]
        |v| v.saturating_add(v.mulhrs(simd, q)),
    );
    kernels::scale_i16(rest, f);
}

pub(crate) fn scale_i16(level: Level, x: &mut [i16], f: f32) {
    dispatch!(level, simd => scale16(simd, x, f));
}

/// Doubles odd samples held at half their value, as
/// [`kernels::double_i16`].
#[inline(always)]
fn double16<S: Simd>(simd: S, x: &mut [i16]) {
    let rest = each(
        simd,
        x,
        #[inline(always)]
        |v| v.saturating_add(v),
        #[inline(always)]
        |v| v.saturating_add(v),
    );
    kernels::double_i16(rest);
}

#[cfg(test)]
pub(crate) fn double_i16(level: Level, x: &mut [i16]) {
    dispatch!(level, simd => double16(simd, x));
}

/// 16 of Tier-1's magnitudes, the sign in the top bit, times `f`, rounded
/// and saturated, as [`kernels::transfer_irr_i16`] takes each.
#[inline(always)]
fn irr16<S: Simd>(simd: S, m: u32x16<S>, f: f32) -> i16x16<S> {
    let fv = f32x16::splat(simd, f);
    let top = f32x16::splat(simd, 32767.0);
    let magnitude = u32x16::splat(simd, !NEG);
    let sign = u32x16::splat(simd, NEG);
    let zero = i32x16::splat(simd, 0);
    let whole: i32x16<S> = (m & magnitude).bitcast();
    let v = (f32x16::float_from(whole) * fv).round_ties_even().min(top);
    let v = i32x16::truncate_from(v);
    let negative = (m & sign).simd_ne(u32x16::splat(simd, 0));
    let v = negative.select(zero - v, v);
    let (low, high) = v.split();
    low.narrow(high)
}

/// Tier-1's magnitudes, the sign in the top bit, times `f`, rounded and
/// saturated, as [`kernels::transfer_irr_i16`].
#[inline(always)]
fn transfer16<S: Simd>(simd: S, out: &mut [i16], mags: &[u32], f: f32) {
    let len = out.len().min(mags.len());
    let (out, mags) = (&mut out[..len], &mags[..len]);
    let (os, or) = out.as_chunks_mut::<N>();
    let (ms, mr) = mags.as_chunks::<N>();
    for (o, m) in os.iter_mut().zip(ms) {
        irr16(simd, u32x16::from_slice(simd, m), f).store_slice(o);
    }
    kernels::transfer_irr_i16(or, mr, f);
}

/// A code-block's rows of 16-bit samples from Tier-1, as
/// [`kernels::block`] gives each to `row`. A row narrower than a vector
/// would be taken a sample at a time; where the rows are 8 or 4 samples
/// wide, the magnitudes of 2 or 4 of them, which lie one after the other,
/// are taken as one vector by `vector` and each row stored whole from it.
/// The rows left over are given to `row`.
#[inline(always)]
fn block16<S: Simd>(
    simd: S,
    out: &mut [i16],
    stride: usize,
    mags: &[u32],
    width: usize,
    vector: impl Fn(u32x16<S>) -> i16x16<S>,
    row: impl Fn(&mut [i16], &[u32]),
) {
    let done = match width {
        8 => rows_by_vector::<S, 8>(simd, out, stride, mags, &vector),
        4 => rows_by_vector::<S, 4>(simd, out, stride, mags, &vector),
        _ => 0,
    };
    let at = (done * stride).min(out.len());
    let from = (done * width).min(mags.len());
    kernels::block(&mut out[at..], stride, &mags[from..], width, row);
}

/// The rows of `W` samples a vector's 16 magnitudes hold, as many vectors
/// as the block's magnitudes fill: each row stored whole, `stride` samples
/// after the one before. Gives how many rows it stored.
#[inline(always)]
fn rows_by_vector<S: Simd, const W: usize>(
    simd: S,
    out: &mut [i16],
    stride: usize,
    mags: &[u32],
    vector: &impl Fn(u32x16<S>) -> i16x16<S>,
) -> usize {
    let per = N / W;
    let (chunks, _) = mags.as_chunks::<N>();
    for (k, m) in chunks.iter().enumerate() {
        let mut samples = [0i16; N];
        vector(u32x16::from_slice(simd, m)).store_slice(&mut samples);
        let (rows, _) = samples.as_chunks::<W>();
        for (r, row) in rows.iter().enumerate() {
            let at = (k * per + r) * stride;
            out[at..at + W].copy_from_slice(row);
        }
    }
    chunks.len() * per
}

/// A code-block's rows from Tier-1 ([`kernels::block`]), each as
/// [`kernels::transfer_irr_i16`] takes it, under one dispatch for them all.
pub(crate) fn transfer_i16(
    level: Level,
    out: &mut [i16],
    stride: usize,
    mags: &[u32],
    width: usize,
    f: f32,
) {
    dispatch!(level, simd => block16(
        simd,
        out,
        stride,
        mags,
        width,
        #[inline(always)]
        |m| irr16(simd, m, f),
        #[inline(always)]
        |o, m| transfer16(simd, o, m, f),
    ));
}

/// 16 of Tier-1's magnitudes, the sign in the top bit, with the half bit
/// dropped and saturated, as [`kernels::transfer_rev_i16`] takes each.
#[inline(always)]
fn rev16<S: Simd>(simd: S, m: u32x16<S>) -> i16x16<S> {
    let magnitude = u32x16::splat(simd, !NEG);
    let top = i32x16::splat(simd, i32::from(i16::MAX));
    let whole: i32x16<S> = ((m & magnitude) >> 1).bitcast();
    let v = whole.min(top);
    // Every bit set where the sign is: `(v ^ s) - s` is then `-v`.
    let signed: i32x16<S> = m.bitcast();
    let s = signed >> 31;
    let v = (v ^ s) - s;
    let (low, high) = v.split();
    low.narrow(high)
}

/// Tier-1's magnitudes, the sign in the top bit, with the half bit dropped
/// and saturated, as [`kernels::transfer_rev_i16`].
#[inline(always)]
fn transfer_rev16<S: Simd>(simd: S, out: &mut [i16], mags: &[u32]) {
    let len = out.len().min(mags.len());
    let (out, mags) = (&mut out[..len], &mags[..len]);
    let (os, or) = out.as_chunks_mut::<N>();
    let (ms, mr) = mags.as_chunks::<N>();
    for (o, m) in os.iter_mut().zip(ms) {
        rev16(simd, u32x16::from_slice(simd, m)).store_slice(o);
    }
    kernels::transfer_rev_i16(or, mr, 0.0);
}

/// A code-block's rows from Tier-1 ([`kernels::block`]), each as
/// [`kernels::transfer_rev_i16`] takes it, under one dispatch for them all.
/// The 5/3 has no factor.
pub(crate) fn transfer_rev_i16(
    level: Level,
    out: &mut [i16],
    stride: usize,
    mags: &[u32],
    width: usize,
    _: f32,
) {
    dispatch!(level, simd => block16(
        simd,
        out,
        stride,
        mags,
        width,
        #[inline(always)]
        |m| rev16(simd, m),
        #[inline(always)]
        |o, m| transfer_rev16(simd, o, m),
    ));
}

/// A vector's pixels through the irreversible colour transform in 16-bit
/// fixed point, as [`kernels::ict_pixel_i16`] takes one: red, green and
/// blue of luma `l` and chroma `cu` and `cv`.
#[inline(always)]
fn ict16_lanes<S: Simd, V: Lanes<S>>(simd: S, l: V, cu: V, cv: V) -> [V; 3] {
    let r = l
        .saturating_add(cv)
        .saturating_add(cv.mulhrs(simd, kernels::Q_CR_R));
    let chroma = cu
        .mulhrs(simd, kernels::Q_CB_G)
        .saturating_add(cv.mulhrs(simd, kernels::Q_CR_G));
    let g = l.saturating_sub(chroma);
    let b = l
        .saturating_add(cu)
        .saturating_add(cu.mulhrs(simd, kernels::Q_CB_B));
    [r, g, b]
}

/// The irreversible colour transform in 16-bit fixed point in place, as
/// [`kernels::ict_i16`].
#[inline(always)]
fn ict16<S: Simd>(simd: S, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    let (y, cb, cr) = colour(
        simd,
        y,
        cb,
        cr,
        #[inline(always)]
        |l: i16x32<S>, cu, cv| ict16_lanes(simd, l, cu, cv),
        #[inline(always)]
        |l: i16x16<S>, cu, cv| ict16_lanes(simd, l, cu, cv),
    );
    kernels::ict_i16(y, cb, cr);
}

pub(crate) fn ict_i16(level: Level, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    dispatch!(level, simd => ict16(simd, y, cb, cr));
}

/// Rows of 16-bit fixed-point samples of 8-bit components to interleaved
/// bytes, as [`kernels::pack_fix`] does: level shifted, rounded half to
/// even and clamped. The additions saturate, which changes only samples
/// far above the clamp. Where `mct`, the first three go through the colour
/// transform on their way, as [`kernels::ict_pack_fix`] does.
#[inline(always)]
fn pack_fix16<S: Simd>(
    simd: S,
    mct: bool,
    rgba: bool,
    out: &mut [u8],
    rows: &[&[i16]],
    width: usize,
) {
    let n = rows.len();
    assert!(n <= 4, "{n} channels packed into pixels of at most 4");
    assert!(!mct || n >= 3, "{n} rows for a colour transform of three");
    assert!(!rgba || n < 4, "{n} channels widened to RGBA");
    let size = if rgba { 4 } else { n };
    let wide = width / W * W;
    let whole = width / N * N;
    for x0 in (0..wide).step_by(W) {
        pack_fix_lanes::<S, i16x32<S>>(simd, (mct, rgba), out, rows, x0);
    }
    for x0 in (wide..whole).step_by(N) {
        pack_fix_lanes::<S, i16x16<S>>(simd, (mct, rgba), out, rows, x0);
    }
    let tail: [&[i16]; 4] = std::array::from_fn(|c| rows.get(c).map_or(&[][..], |r| &r[whole..]));
    let (out, tail) = (&mut out[whole * size..], &tail[..n]);
    match (mct, rgba) {
        (true, false) => kernels::ict_pack_fix(out, tail, width - whole),
        (false, false) => kernels::pack_fix(out, tail, width - whole),
        (true, true) => kernels::ict_pack_fix_rgba(out, tail, width - whole),
        (false, true) => kernels::pack_fix_rgba(out, tail, width - whole),
    }
}

/// A vector's pixels from `x0` on, as [`pack_fix16`] packs them.
///
/// Inlined only without debug assertions, as is [`pack16_lanes`]: an
/// unoptimised build inlines them too, a frame of its own for each width
/// of vector at each call, and at the scalar fallback level they took
/// [`level16_lanes`]' frame to 0.5 MB and [`pack_fix_floats`]' to 0.55 MB,
/// past a main thread's stack with the frames that call them.
#[cfg_attr(not(debug_assertions), inline(always))]
fn pack_fix_lanes<S: Simd, V: Lanes<S>>(
    simd: S,
    (mct, rgba): (bool, bool),
    out: &mut [u8],
    rows: &[&[i16]],
    x0: usize,
) {
    const SHIFT: u32 = kernels::FIX - 8;
    let n = rows.len();
    let k = |v: i16| V::splat(simd, v);
    let (low, high, level, half) = (k(0), k(255), k(128 << SHIFT), k((1 << (SHIFT - 1)) - 1));
    let mut channels = load16::<S, V>(simd, rows, x0);
    if mct {
        let [l, cu, cv, _] = channels;
        let [r, g, b] = ict16_lanes(simd, l, cu, cv);
        (channels[0], channels[1], channels[2]) = (r, g, b);
    }
    // Channels 0 and 1 of each pixel, then channels 2 and 3.
    let mut pairs = [low; 2];
    for (c, v) in channels[..n].iter().enumerate() {
        let v = v.saturating_add(level);
        let odd = (v >> SHIFT) & 1;
        let v = v.saturating_add(half).saturating_add(odd) >> SHIFT;
        pairs[c / 2] |= v.max(low).min(high) << (8 * (c % 2) as u32);
    }
    if rgba {
        let [first, last] = rgba_pairs(simd, pairs, n);
        first.spread(simd, last, &mut out[x0 * 4..(x0 + V::LEN) * 4], 4);
    } else {
        pairs[0].spread(simd, pairs[1], &mut out[x0 * n..(x0 + V::LEN) * n], n);
    }
}

pub(crate) fn pack_fix(level: Level, out: &mut [u8], rows: &[&[i16]], width: usize) {
    dispatch!(level, simd => pack_fix16(simd, false, false, out, rows, width));
}

/// Rows of 16-bit fixed-point samples of one to three 8-bit components to
/// RGBA pixels ([`rgba_words`]), as [`pack_fix`] packs them, or where
/// `mct`, three through the colour transform, as [`ict_pack_fix`].
pub(crate) fn pack_fix_rgba(
    level: Level,
    mct: bool,
    out: &mut [u8],
    rows: &[&[i16]],
    width: usize,
) {
    dispatch!(level, simd => pack_fix16(simd, mct, true, out, rows, width));
}

/// Floating-point samples of an 8-bit component as the 16-bit fixed-point
/// samples that pack to the same bytes, as [`kernels::f32_as_fix`]: the
/// byte [`pack`] makes of each, less the level shift, at the fixed point's
/// scale.
#[inline(always)]
fn as_fix<S: Simd>(simd: S, out: &mut [i16], v: &[f32]) {
    let len = out.len().min(v.len());
    let whole = len / N * N;
    let (out, rest) = out[..len].split_at_mut(whole);
    as_fix_whole(simd, out, &v[..whole]);
    kernels::f32_as_fix(rest, &v[whole..len]);
}

/// [`as_fix`] of the whole vectors of [`N`] samples `out` and `v` hold.
#[inline(always)]
fn as_fix_whole<S: Simd>(simd: S, out: &mut [i16], v: &[f32]) {
    let (low, high, level) = (
        f32x16::splat(simd, 0.0),
        f32x16::splat(simd, 255.0),
        f32x16::splat(simd, 128.0),
    );
    let (byte, shift) = (i32x16::splat(simd, 0xFF), i32x16::splat(simd, 128));
    let (os, _) = out.as_chunks_mut::<N>();
    let (vs, _) = v.as_chunks::<N>();
    for (o, v) in os.iter_mut().zip(vs) {
        let v = f32x16::from_slice(simd, v);
        let v = (v.round_ties_even() + level).max(low).min(high);
        let s = ((i32x16::truncate_from(v) & byte) - shift) << (kernels::FIX - 8);
        let (low, high) = s.split();
        low.narrow(high).store_slice(o);
    }
}

pub(crate) fn f32_as_fix(level: Level, out: &mut [i16], v: &[f32]) {
    dispatch!(level, simd => as_fix(simd, out, v));
}

/// The samples of a line [`pack_fix_floats`] makes the fixed point's at a
/// time: whole vectors of either width, in a buffer of its own.
const PART: usize = 256;

/// A channel's line packed beside others in fixed point: its samples in
/// 16-bit fixed point, or in floating point, which [`pack_fix_floats`]
/// makes the fixed point's.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Line<'a> {
    Fix(&'a [i16]),
    Float(&'a [f32]),
}

/// Lines of 16-bit fixed-point samples and of floating-point samples, a
/// channel's each in any order, to interleaved bytes, as [`f32_as_fix`]
/// on each line in floating point and then [`pack_fix`] give them, or
/// [`ict_pack_fix`] where `mct`: the lines in floating point are made the
/// fixed point's a part of the line at a time, under the one dispatch, and
/// each part packed with the others' from there. Each pixel is packed
/// alone, so the parts give the bytes the whole line gives.
pub(crate) fn pack_fix_floats(
    level: Level,
    mct: bool,
    out: &mut [u8],
    lines: &[Line<'_>],
    width: usize,
) {
    dispatch!(level, simd => pack_fix_floats16(simd, (mct, false), out, lines, width));
}

/// [`pack_fix_floats`] of one to three channels into RGBA pixels
/// ([`rgba_words`]).
pub(crate) fn pack_fix_floats_rgba(
    level: Level,
    mct: bool,
    out: &mut [u8],
    lines: &[Line<'_>],
    width: usize,
) {
    dispatch!(level, simd => pack_fix_floats16(simd, (mct, true), out, lines, width));
}

#[inline(always)]
fn pack_fix_floats16<S: Simd>(
    simd: S,
    (mct, rgba): (bool, bool),
    out: &mut [u8],
    lines: &[Line<'_>],
    width: usize,
) {
    let n = lines.len();
    let size = if rgba { 4 } else { n };
    assert!(n <= 4, "{n} channels packed into pixels of at most 4");
    let mut made = [[0i16; PART]; 4];
    for x0 in (0..width).step_by(PART) {
        let len = PART.min(width - x0);
        let mut part: [&[i16]; 4] = [&[]; 4];
        for ((p, line), made) in part.iter_mut().zip(lines).zip(&mut made) {
            *p = match *line {
                Line::Fix(r) => &r[x0..x0 + len],
                Line::Float(v) => {
                    as_fix(simd, &mut made[..len], &v[x0..x0 + len]);
                    &made[..len]
                }
            };
        }
        let out = &mut out[x0 * size..(x0 + len) * size];
        pack_fix16(simd, mct, rgba, out, &part[..n], len);
    }
}

/// Rows of luma, the two chroma and any channel after them to interleaved
/// bytes, as [`ict_i16`] and then [`pack_fix`] give them.
pub(crate) fn ict_pack_fix(level: Level, out: &mut [u8], rows: &[&[i16]], width: usize) {
    dispatch!(level, simd => pack_fix16(simd, true, false, out, rows, width));
}

/// How [`pack_level`] packs each line of 16-bit samples into pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Packer {
    /// Fixed point, as [`pack_fix`] packs it, or [`ict_pack_fix`] through
    /// the colour transform.
    Fix,
    /// Fixed point and the channels [`Level16::float`] names in floating
    /// point, as [`pack_fix_floats`] packs them.
    FixFloat,
    /// Integers, as [`pack_i16`] packs it, or [`rct_pack_i16`] through the
    /// colour transform.
    Int,
}

/// The lines of a level held whole in each channel, as the level lays
/// them out: its even lines one after another and then its odd lines,
/// `width` samples each, of which a vector of [`N`] lanes takes a whole
/// number; the lines of `lines` from `y0`, of which `evens` are even.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Level16<'r> {
    /// The lines of each of the [`channels`](Self::channels) in fixed
    /// point or integers, but those [`float`](Self::float) names.
    pub(crate) rows: [&'r [i16]; 4],
    /// The lines of the channels [`float`](Self::float) names, in floating
    /// point, for [`Packer::FixFloat`].
    pub(crate) floats: [&'r [f32]; 4],
    /// The channels in floating point, bit `k` for channel `k`.
    pub(crate) float: u32,
    pub(crate) channels: usize,
    pub(crate) width: usize,
    pub(crate) y0: u32,
    pub(crate) lines: usize,
    pub(crate) evens: usize,
}

/// The widest line [`pack_level`] packs: that of the widest level held
/// whole (`pipeline::WHOLE`).
pub(crate) const LEVEL_WIDTH: usize = 256;

/// The lines of a level held whole packed into pixels under one dispatch,
/// each as `packer` packs a line alone, through the colour transform where
/// `mct`: the lines of `level` from line `from` on, line `y`'s bytes at
/// `first + (y - from) * step` of `out`.
///
/// Packing a short line costs more in getting to its packer than in packing
/// it: the dispatch, the vectors of constants it loads and the checks for
/// its tail. Here they come once for all the lines, which are read in the
/// order they lie and are of whole vectors, with no tail.
///
/// Channels in floating point ([`Packer::FixFloat`]) go through a packer of
/// their own, so that the others pay nothing for them: no buffer for their
/// lines made the fixed point's, and no test of each channel a line.
pub(crate) fn pack_level(
    level: Level,
    (packer, mct): (Packer, bool),
    out: &mut [u8],
    (first, step): (usize, isize),
    lines: &Level16<'_>,
    from: u32,
) {
    let place = (first, step);
    if packer == Packer::FixFloat {
        dispatch!(level, simd => match lines.channels {
            1 => level16_floats::<_, 1>(simd, mct, out, place, lines, from),
            2 => level16_floats::<_, 2>(simd, mct, out, place, lines, from),
            3 => level16_floats::<_, 3>(simd, mct, out, place, lines, from),
            _ => level16_floats::<_, 4>(simd, mct, out, place, lines, from),
        });
        return;
    }
    dispatch!(level, simd => match lines.channels {
        1 => level16::<_, 1>(simd, (packer, mct), out, place, lines, from),
        2 => level16::<_, 2>(simd, (packer, mct), out, place, lines, from),
        3 => level16::<_, 3>(simd, (packer, mct), out, place, lines, from),
        _ => level16::<_, 4>(simd, (packer, mct), out, place, lines, from),
    });
}

/// [`pack_level`] of lines in fixed point or integers alone.
///
/// Inlined only without debug assertions, as are [`level16_floats`] and
/// [`level_f32`]: an unoptimised build inlines them too, a frame of its
/// own for each count of channels, and at the scalar fallback level they
/// took [`pack_level`]'s frame to 0.7 MB, past a main thread's stack.
#[cfg_attr(not(debug_assertions), inline(always))]
fn level16<S: Simd, const C: usize>(
    simd: S,
    (packer, mct): (Packer, bool),
    out: &mut [u8],
    (first, step): (usize, isize),
    lines: &Level16<'_>,
    from: u32,
) {
    let (width, y0) = (lines.width, lines.y0);
    let fits = width.is_multiple_of(N) && width <= LEVEL_WIDTH && lines.channels == C;
    assert!(
        fits,
        "lines of {width} pixels packed by whole vectors: {lines:?}"
    );
    assert!(!mct || C >= 3, "{C} rows for a colour transform of three");
    for i in 0..lines.lines {
        let y = level_line(i, y0, lines.evens);
        if y < from {
            continue;
        }
        let start = first.wrapping_add_signed(step * (y - from) as isize);
        let out = &mut out[start..start + width * C];
        let at = i * width;
        let mut rows: [&[i16]; C] = [&[]; C];
        for (r, channel) in rows.iter_mut().zip(&lines.rows[..C]) {
            *r = &channel[at..at + width];
        }
        // A vector of `W` lanes at a time, then one of `N` for what is
        // left: a line of 32 samples, a 32 by 32 texture's, is one pass
        // with no loop to leave, where its two passes of `N` had a loop
        // whose exit, taken every other pass, a decode's one packing of
        // such a level paid for in mispredictions, more or less as the
        // code lay.
        let wide = width / W * W;
        for x0 in (0..wide).step_by(W) {
            level16_lanes::<S, i16x32<S>>(simd, (packer, mct), out, &rows, x0);
        }
        if wide < width {
            level16_lanes::<S, i16x16<S>>(simd, (packer, mct), out, &rows, wide);
        }
    }
}

/// A vector's pixels of a line from `x0` on, as `packer` packs them.
///
/// Inlined only without debug assertions: an unoptimised build inlines
/// it too, a frame of its own for each width of vector in each of
/// [`pack_level`]'s instantiations, and they took a decode past a main
/// thread's stack.
#[cfg_attr(not(debug_assertions), inline(always))]
fn level16_lanes<S: Simd, V: Lanes<S>>(
    simd: S,
    (packer, mct): (Packer, bool),
    out: &mut [u8],
    rows: &[&[i16]],
    x0: usize,
) {
    if packer == Packer::Int {
        pack16_lanes::<S, V>(simd, (mct, false), out, rows, x0);
    } else {
        pack_fix_lanes::<S, V>(simd, (mct, false), out, rows, x0);
    }
}

/// [`pack_level`] of lines in fixed point and the channels
/// [`Level16::float`] names in floating point ([`Packer::FixFloat`]).
/// Inlined only without debug assertions, as [`level16`].
#[cfg_attr(not(debug_assertions), inline(always))]
fn level16_floats<S: Simd, const C: usize>(
    simd: S,
    mct: bool,
    out: &mut [u8],
    (first, step): (usize, isize),
    lines: &Level16<'_>,
    from: u32,
) {
    let (width, y0, float) = (lines.width, lines.y0, lines.float);
    let fits = width.is_multiple_of(N) && width <= LEVEL_WIDTH && lines.channels == C;
    assert!(
        fits,
        "lines of {width} pixels packed by whole vectors: {lines:?}"
    );
    // A channel in floating point, made fixed point, is one of the three
    // the colour transform takes where it is among them, as
    // [`pack_fix_floats`] takes it.
    assert!(!mct || C >= 3, "{C} rows for a colour transform of three");
    let mut made = [[0i16; LEVEL_WIDTH]; C];
    for i in 0..lines.lines {
        let y = level_line(i, y0, lines.evens);
        if y < from {
            continue;
        }
        let start = first.wrapping_add_signed(step * (y - from) as isize);
        let out = &mut out[start..start + width * C];
        let at = i * width;
        let mut rows: [&[i16]; C] = [&[]; C];
        let channels = lines.rows.iter().zip(&lines.floats).zip(&mut made);
        for (k, (r, ((fixed, floating), made))) in rows.iter_mut().zip(channels).enumerate() {
            *r = if float >> k & 1 == 0 {
                &fixed[at..at + width]
            } else {
                as_fix_whole(simd, &mut made[..width], &floating[at..at + width]);
                &made[..width]
            };
        }
        for x0 in (0..width).step_by(N) {
            pack_fix_lanes::<S, i16x16<S>>(simd, (mct, false), out, &rows, x0);
        }
    }
}

/// Line `i` of a level laid out as its lines are held whole, from line
/// `y0`, of which `evens` are even: its place among the lines of its
/// parity, the even lines first.
#[inline(always)]
fn level_line(i: usize, y0: u32, evens: usize) -> u32 {
    if i < evens {
        2 * (y0.div_ceil(2) + i as u32)
    } else {
        2 * (y0 / 2 + (i - evens) as u32) + 1
    }
}

/// The lines of a level held whole in each channel in floating point, as
/// [`Level16`] holds those of 16-bit samples: `channels` of `rows`, each
/// its level's even lines and then its odd lines, `width` samples each.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LevelF32<'r> {
    pub(crate) rows: [&'r [f32]; 4],
    pub(crate) channels: usize,
    pub(crate) width: usize,
    pub(crate) y0: u32,
    pub(crate) lines: usize,
    pub(crate) evens: usize,
}

/// The lines of a level held whole in floating point packed into pixels
/// under one dispatch, as [`pack_f32`] packs each line alone, or
/// [`ict_pack_f32`] where `mct`: as [`pack_level`] packs the lines of
/// 16-bit samples, from line `from` on, line `y`'s bytes at
/// `first + (y - from) * step` of `out`.
pub(crate) fn pack_level_f32(
    level: Level,
    mct: bool,
    out: &mut [u8],
    (first, step): (usize, isize),
    lines: &LevelF32<'_>,
    from: u32,
) {
    let place = (first, step);
    dispatch!(level, simd => match lines.channels {
        1 => level_f32::<_, 1>(simd, mct, out, place, lines, from),
        2 => level_f32::<_, 2>(simd, mct, out, place, lines, from),
        3 => level_f32::<_, 3>(simd, mct, out, place, lines, from),
        _ => level_f32::<_, 4>(simd, mct, out, place, lines, from),
    });
}

/// [`pack_level_f32`] of `C` channels. Inlined only without debug
/// assertions, as [`level16`].
#[cfg_attr(not(debug_assertions), inline(always))]
fn level_f32<S: Simd, const C: usize>(
    simd: S,
    mct: bool,
    out: &mut [u8],
    (first, step): (usize, isize),
    lines: &LevelF32<'_>,
    from: u32,
) {
    let (width, y0) = (lines.width, lines.y0);
    let fits = width.is_multiple_of(N) && width <= LEVEL_WIDTH && lines.channels == C;
    assert!(
        fits,
        "lines of {width} pixels packed by whole vectors: {lines:?}"
    );
    assert!(!mct || C >= 3, "{C} rows for a colour transform of three");
    for i in 0..lines.lines {
        let y = level_line(i, y0, lines.evens);
        if y < from {
            continue;
        }
        let start = first.wrapping_add_signed(step * (y - from) as isize);
        let out = &mut out[start..start + width * C];
        let at = i * width;
        let mut rows: [&[f32]; C] = [&[]; C];
        for (r, channel) in rows.iter_mut().zip(&lines.rows[..C]) {
            *r = &channel[at..at + width];
        }
        for x0 in (0..width).step_by(N) {
            pack_lanes(simd, mct, false, out, &rows, x0);
        }
    }
}

pub(crate) mod strips;

#[cfg(test)]
mod tests;
