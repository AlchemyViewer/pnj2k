//! Vector kernels of the deep paths: the reversible 5/3 in 32 bits, its
//! colour transform and its transfer from Tier-1, each the operations of
//! its scalar form in [`kernels`] on sixteen samples at a time, wrapping as
//! they wrap; and a line of 32-bit samples into 16-bit pixels' samples
//! ([`scale16_line`]).

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, i32x16, u32x16};

use super::super::kernels::{self, Across};
use crate::output::Scale16;
use crate::tier1::fast::NEG;

const N: usize = 16;

/// The 5/3's steps in 32 bits: the update `x -= (a + b + 2) >> 2` of even
/// samples, or the prediction `x += (a + b) >> 1` of odd ones, wrapping, as
/// [`kernels::rev_update_i32`] and [`kernels::rev_predict_i32`] take them.
#[inline(always)]
fn rev_step<S: Simd>(simd: S, update: bool, x: &mut [i32], a: &[i32], b: &[i32]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    if update {
        let two = i32x16::splat(simd, 2);
        for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
            let s = i32x16::from_slice(simd, a) + i32x16::from_slice(simd, b);
            (i32x16::from_slice(simd, x) - ((s + two) >> 2)).store_slice(x);
        }
        kernels::rev_update_i32(xr, ar, br);
    } else {
        for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
            let s = i32x16::from_slice(simd, a) + i32x16::from_slice(simd, b);
            (i32x16::from_slice(simd, x) + (s >> 1)).store_slice(x);
        }
        kernels::rev_predict_i32(xr, ar, br);
    }
}

pub(crate) fn rev_update_i32(level: Level, x: &mut [i32], a: &[i32], b: &[i32]) {
    dispatch!(level, simd => rev_step(simd, true, x, a, b));
}

pub(crate) fn rev_predict_i32(level: Level, x: &mut [i32], a: &[i32], b: &[i32]) {
    dispatch!(level, simd => rev_step(simd, false, x, a, b));
}

/// `lo` and `hi` interleaved into `out`, as [`kernels::interleave`] does.
#[inline(always)]
fn interleave32<S: Simd>(simd: S, out: &mut [i32], lo: &[i32], hi: &[i32], lo_first: bool) {
    let (first, second) = if lo_first { (lo, hi) } else { (hi, lo) };
    let pairs = (out.len() / 2).min(first.len()).min(second.len());
    let whole = pairs / N * N;
    let (os, _) = out[..2 * whole].as_chunks_mut::<{ 2 * N }>();
    let (fs, _) = first[..whole].as_chunks::<N>();
    let (ss, _) = second[..whole].as_chunks::<N>();
    for ((o, f), s) in os.iter_mut().zip(fs).zip(ss) {
        let (low, high) = i32x16::from_slice(simd, f).interleave(i32x16::from_slice(simd, s));
        low.store_slice(&mut o[..N]);
        high.store_slice(&mut o[N..]);
    }
    let (lo, hi) = (&lo[whole.min(lo.len())..], &hi[whole.min(hi.len())..]);
    kernels::interleave(&mut out[2 * whole..], lo, hi, lo_first);
}

/// A level's lines of the 5/3 in 32 bits held whole lifted down the
/// columns ([`kernels::lift_lines`]), under one dispatch.
pub(crate) fn lift_rev_i32(
    level: Level,
    even: &mut [i32],
    odd: &mut [i32],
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

/// A line of the 5/3 in 32 bits synthesised horizontally
/// ([`kernels::across`]): its two steps and the interleaving of its halves.
pub(crate) fn across_rev_i32(
    level: Level,
    lo: &mut [i32],
    hi: &mut [i32],
    out: &mut [i32],
    plan: &Across,
) {
    dispatch!(level, simd => kernels::across(
        lo,
        hi,
        out,
        plan,
        2,
        #[inline(always)]
        |s, x, a, b| rev_step(simd, s == 0, x, a, b),
        |_| {},
        #[inline(always)]
        |out, lo, hi, lo_first| interleave32(simd, out, lo, hi, lo_first),
    ));
}

/// A level's lines of the 5/3 in 32 bits synthesised horizontally at once
/// ([`kernels::across_tight`]): their halves `stride` samples apart in `lo`
/// and `hi`, the lines one after another in `out`.
pub(crate) fn across_rev_i32_tight(
    level: Level,
    lo: &mut [i32],
    hi: &mut [i32],
    stride: usize,
    out: &mut [i32],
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
        |s, x, a, b| rev_step(simd, s == 0, x, a, b),
        |_| {},
        #[inline(always)]
        |out, lo, hi, (l, h), first| {
            interleave32(simd, &mut out[..l + h], &lo[..l], &hi[..h], first);
        },
    ));
}

/// Tier-1's magnitudes, the sign in the top bit, with the half bit dropped,
/// as [`kernels::transfer_rev_i32`] takes them.
#[inline(always)]
fn transfer_row<S: Simd>(simd: S, out: &mut [i32], mags: &[u32]) {
    let len = out.len().min(mags.len());
    let (out, mags) = (&mut out[..len], &mags[..len]);
    let (os, or) = out.as_chunks_mut::<N>();
    let (ms, mr) = mags.as_chunks::<N>();
    let magnitude = u32x16::splat(simd, !NEG);
    for (o, m) in os.iter_mut().zip(ms) {
        let m = u32x16::from_slice(simd, m);
        let v: i32x16<S> = ((m & magnitude) >> 1).bitcast();
        // Every bit set where the sign is: `(v ^ s) - s` is then `-v`.
        let s: i32x16<S> = m.bitcast();
        let s = s >> 31;
        ((v ^ s) - s).store_slice(o);
    }
    kernels::transfer_rev_i32(or, mr, 0.0);
}

/// A code-block's rows from Tier-1 ([`kernels::block`]), each as
/// [`kernels::transfer_rev_i32`] takes it, under one dispatch for them all.
/// The 5/3 has no factor.
pub(crate) fn transfer_rev_i32(
    level: Level,
    out: &mut [i32],
    stride: usize,
    mags: &[u32],
    width: usize,
    _: f32,
) {
    dispatch!(level, simd => kernels::block(
        out,
        stride,
        mags,
        width,
        #[inline(always)]
        |o, m| transfer_row(simd, o, m),
    ));
}

/// The reversible colour transform on rows of 32-bit samples, as
/// [`kernels::rct_i32`].
#[inline(always)]
fn rct<S: Simd>(simd: S, y: &mut [i32], cb: &mut [i32], cr: &mut [i32]) {
    let len = y.len().min(cb.len()).min(cr.len());
    let (ys, yr) = y[..len].as_chunks_mut::<N>();
    let (us, ur) = cb[..len].as_chunks_mut::<N>();
    let (vs, vr) = cr[..len].as_chunks_mut::<N>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let (l, cu, cv) = (
            i32x16::from_slice(simd, y),
            i32x16::from_slice(simd, u),
            i32x16::from_slice(simd, v),
        );
        let g = l - ((cu + cv) >> 2);
        (cv + g).store_slice(y);
        g.store_slice(u);
        (cu + g).store_slice(v);
    }
    kernels::rct_i32(yr, ur, vr);
}

pub(crate) fn rct_i32(level: Level, y: &mut [i32], cb: &mut [i32], cr: &mut [i32]) {
    dispatch!(level, simd => rct(simd, y, cb, cr));
}

/// A line of 32-bit samples as samples of 16-bit pixels: each sample `v`
/// clamped to `least..=most` and `add` added, which makes it a sample of
/// the component's plane within its range, then made the pixels' as
/// `scale` makes it ([`Scale16::apply`]).
pub(crate) fn scale16_line(
    level: Level,
    out: &mut [u16],
    line: &[i32],
    clamp: (i32, i32, i32),
    scale: Scale16,
) {
    dispatch!(level, simd => scale16(simd, out, line, clamp, scale));
}

#[inline(always)]
fn scale16<S: Simd>(
    simd: S,
    out: &mut [u16],
    line: &[i32],
    (least, most, add): (i32, i32, i32),
    scale: Scale16,
) {
    let len = out.len().min(line.len());
    let (os, _) = out[..len].as_chunks_mut::<{ 2 * N }>();
    let (ls, _) = line[..len].as_chunks::<{ 2 * N }>();
    let whole = os.len() * 2 * N;
    let (offset, rescale) = scale.terms();
    let bounds = Bounds {
        least: i32x16::splat(simd, least),
        most: i32x16::splat(simd, most),
        up: i32x16::splat(simd, add.wrapping_add(offset)),
    };
    match rescale {
        None => {
            for (o, l) in os.iter_mut().zip(ls) {
                let a = unsigned(simd, &bounds, &l[..N]);
                let b = unsigned(simd, &bounds, &l[N..]);
                simd.narrow_u32x16(a, b).store_slice(o);
            }
        }
        Some([most_out, half, m, shift]) => {
            let terms = Terms {
                most_out: u32x16::splat(simd, most_out),
                half: u32x16::splat(simd, half),
                m: u32x16::splat(simd, m),
                shift,
            };
            for (o, l) in os.iter_mut().zip(ls) {
                let a = rescaled(simd, &terms, unsigned(simd, &bounds, &l[..N]));
                let b = rescaled(simd, &terms, unsigned(simd, &bounds, &l[N..]));
                simd.narrow_u32x16(a, b).store_slice(o);
            }
        }
    }
    for (o, &v) in out[whole..len].iter_mut().zip(&line[whole..len]) {
        *o = scale.apply(v.clamp(least, most).wrapping_add(add));
    }
}

/// The clamp of [`scale16_line`], and what then makes a sample unsigned.
pub(super) struct Bounds<S: Simd> {
    pub(super) least: i32x16<S>,
    pub(super) most: i32x16<S>,
    pub(super) up: i32x16<S>,
}

/// A rescaling's terms ([`Scale16::terms`]).
pub(super) struct Terms<S: Simd> {
    pub(super) most_out: u32x16<S>,
    pub(super) half: u32x16<S>,
    pub(super) m: u32x16<S>,
    pub(super) shift: u32,
}

/// Sixteen samples clamped and made unsigned.
#[inline(always)]
pub(super) fn unsigned<S: Simd>(simd: S, b: &Bounds<S>, line: &[i32]) -> u32x16<S> {
    let v = i32x16::from_slice(simd, line);
    (v.max(b.least).min(b.most) + b.up).bitcast()
}

/// Sixteen unsigned samples rescaled: `(u * most_out + half) * m >> shift`.
#[inline(always)]
pub(super) fn rescaled<S: Simd>(simd: S, t: &Terms<S>, u: u32x16<S>) -> u32x16<S> {
    let n = u * t.most_out + t.half;
    let (low, high) = simd.widening_mul_u32x16(n, t.m);
    simd.narrow_u64x8(low >> t.shift, high >> t.shift)
}
