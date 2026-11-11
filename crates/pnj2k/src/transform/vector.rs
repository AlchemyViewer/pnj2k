//! Vector kernels for line-based synthesis. The decoder selects SSE2,
//! SSE4.2, AVX2, AVX-512, NEON or WASM simd128 through [`fearless_simd`].
//! Other targets run the same functions through its scalar fallback.
//!
//! Each kernel matches its scalar reference in [`kernels`], with identical
//! operations in the same order. This applies to the floating-point 9/7,
//! 16-bit fixed-point 9/7, 16-bit integer 5/3, colour transforms, Tier-1
//! transfers and pixel packing. Decoded output is the same on every machine.
//!
//! Kernels process 16 samples at a time. An `f32x16` fits one AVX-512
//! register or two or four registers on other targets. Scalar kernels
//! handle the remaining samples at the end of a line.

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, f32x16, i16x16, i32x8, i32x16, u32x16};

use super::kernels::{self, ALPHA, BETA, DELTA, GAMMA};
use crate::tier1::fast::NEG;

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

pub(crate) fn transfer_f32(level: Level, out: &mut [f32], mags: &[u32], f: f32) {
    dispatch!(level, simd => transfer(simd, out, mags, f));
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

pub(crate) fn interleave_f32(
    level: Level,
    out: &mut [f32],
    lo: &[f32],
    hi: &[f32],
    lo_first: bool,
) {
    dispatch!(level, simd => interleave(simd, out, lo, hi, lo_first));
}

/// The irreversible colour transform in place.
#[inline(always)]
fn ict<S: Simd>(simd: S, y: &mut [f32], cb: &mut [f32], cr: &mut [f32]) {
    let len = y.len().min(cb.len()).min(cr.len());
    let (y, cb, cr) = (&mut y[..len], &mut cb[..len], &mut cr[..len]);
    let k = |v: f32| f32x16::splat(simd, v);
    let (cr_r, cb_g, cr_g, cb_b) = (k(1.402), k(0.344_136), k(0.714_136), k(1.772));
    let (ys, yr) = y.as_chunks_mut::<N>();
    let (us, ur) = cb.as_chunks_mut::<N>();
    let (vs, vr) = cr.as_chunks_mut::<N>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let (l, cu, cv) = (
            f32x16::from_slice(simd, y),
            f32x16::from_slice(simd, u),
            f32x16::from_slice(simd, v),
        );
        (l + cr_r * cv).store_slice(y);
        (l - cb_g * cu - cr_g * cv).store_slice(u);
        (l + cb_b * cu).store_slice(v);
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
/// A pixel's bytes are stored together, which costs a store for each pixel
/// rather than one for each of its channels.
#[inline(always)]
fn spread(out: &mut [u8], words: &[i32; N], n: usize) {
    match n {
        4 => {
            let (pixels, _) = out.as_chunks_mut::<4>();
            for (p, w) in pixels.iter_mut().zip(words) {
                *p = w.to_le_bytes();
            }
        }
        3 => {
            // A word is stored whole. Its fourth byte falls on the next
            // pixel's first, which that pixel's word then writes; the last
            // pixel has none after it, and stores its three bytes alone.
            let out = &mut out[..3 * N];
            for (x, w) in words[..N - 1].iter().enumerate() {
                out[3 * x..3 * x + 4].copy_from_slice(&w.to_le_bytes());
            }
            out[3 * (N - 1)..].copy_from_slice(&words[N - 1].to_le_bytes()[..3]);
        }
        2 => {
            let (pixels, _) = out.as_chunks_mut::<2>();
            for (p, w) in pixels.iter_mut().zip(words) {
                *p = (*w as u16).to_le_bytes();
            }
        }
        _ => {
            for (p, w) in out.iter_mut().zip(words) {
                *p = *w as u8;
            }
        }
    }
}

/// Rows of floating-point samples of 8-bit components to interleaved
/// bytes, as [`kernels::pack_f32`] does.
#[inline(always)]
fn pack<S: Simd>(simd: S, out: &mut [u8], rows: &[&[f32]], width: usize) {
    let n = rows.len();
    assert!(n <= 4, "{n} channels packed into pixels of at most 4");
    let whole = width / N * N;
    let (low, high, level) = (
        f32x16::splat(simd, 0.0),
        f32x16::splat(simd, 255.0),
        f32x16::splat(simd, 128.0),
    );
    // A channel's low byte alone, as a cast to `u8` keeps it: whatever an
    // instruction set's conversion makes of a NaN the clamp let through
    // stays out of the pixel's other channels.
    let byte = i32x16::splat(simd, 0xFF);
    let mut words = [0i32; N];
    for x0 in (0..whole).step_by(N) {
        let mut pixels = i32x16::splat(simd, 0);
        for (c, row) in rows.iter().enumerate() {
            let v = f32x16::from_slice(simd, &row[x0..x0 + N]);
            let v = (v.round_ties_even() + level).max(low).min(high);
            pixels |= (i32x16::truncate_from(v) & byte) << (8 * c as u32);
        }
        pixels.store_slice(&mut words);
        spread(&mut out[x0 * n..(x0 + N) * n], &words, n);
    }
    let tail: [&[f32]; 4] = std::array::from_fn(|c| rows.get(c).map_or(&[][..], |r| &r[whole..]));
    kernels::pack_f32(&mut out[whole * n..], &tail[..n], width - whole);
}

pub(crate) fn pack_f32(level: Level, out: &mut [u8], rows: &[&[f32]], width: usize) {
    dispatch!(level, simd => pack(simd, out, rows, width));
}

/// The 5/3's steps in 16 bits: the update `x -= (a + b + 2) >> 2` of even
/// samples, or the prediction `x += (a + b) >> 1` of odd ones, wrapping.
#[inline(always)]
fn rev_step<S: Simd>(simd: S, update: bool, x: &mut [i16], a: &[i16], b: &[i16]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let two = i16x16::splat(simd, 2);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = i16x16::from_slice(simd, a) + i16x16::from_slice(simd, b);
        let v = i16x16::from_slice(simd, x);
        let v = if update {
            v - ((s + two) >> 2)
        } else {
            v + (s >> 1)
        };
        v.store_slice(x);
    }
    if update {
        kernels::rev_update_i16(xr, ar, br);
    } else {
        kernels::rev_predict_i16(xr, ar, br);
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
    let whole = pairs / N * N;
    let (os, _) = out[..2 * whole].as_chunks_mut::<{ 2 * N }>();
    let (fs, _) = first[..whole].as_chunks::<N>();
    let (ss, _) = second[..whole].as_chunks::<N>();
    for ((o, f), s) in os.iter_mut().zip(fs).zip(ss) {
        let (low, high) = i16x16::from_slice(simd, f).interleave(i16x16::from_slice(simd, s));
        low.store_slice(&mut o[..N]);
        high.store_slice(&mut o[N..]);
    }
    let (lo, hi) = (&lo[whole.min(lo.len())..], &hi[whole.min(hi.len())..]);
    kernels::interleave(&mut out[2 * whole..], lo, hi, lo_first);
}

pub(crate) fn interleave_i16(
    level: Level,
    out: &mut [i16],
    lo: &[i16],
    hi: &[i16],
    lo_first: bool,
) {
    dispatch!(level, simd => interleave16(simd, out, lo, hi, lo_first));
}

/// The reversible colour transform in place.
#[inline(always)]
fn rct<S: Simd>(simd: S, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    let len = y.len().min(cb.len()).min(cr.len());
    let (y, cb, cr) = (&mut y[..len], &mut cb[..len], &mut cr[..len]);
    let (ys, yr) = y.as_chunks_mut::<N>();
    let (us, ur) = cb.as_chunks_mut::<N>();
    let (vs, vr) = cr.as_chunks_mut::<N>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let (l, cu, cv) = (
            i16x16::from_slice(simd, y),
            i16x16::from_slice(simd, u),
            i16x16::from_slice(simd, v),
        );
        let g = l - ((cu + cv) >> 2);
        (cv + g).store_slice(y);
        g.store_slice(u);
        (cu + g).store_slice(v);
    }
    kernels::rct_i16(yr, ur, vr);
}

pub(crate) fn rct_i16(level: Level, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    dispatch!(level, simd => rct(simd, y, cb, cr));
}

/// Rows of 16-bit integer samples of 8-bit components to interleaved
/// bytes, as [`kernels::pack_int`] does.
#[inline(always)]
fn pack16<S: Simd>(simd: S, out: &mut [u8], rows: &[&[i16]], width: usize) {
    let n = rows.len();
    let whole = width / N * N;
    let (low, high, level) = (
        i16x16::splat(simd, 0),
        i16x16::splat(simd, 255),
        i16x16::splat(simd, 128),
    );
    let mut bytes = [[0i16; N]; 4];
    for x0 in (0..whole).step_by(N) {
        for (c, row) in rows.iter().enumerate() {
            let v = i16x16::from_slice(simd, &row[x0..x0 + N]);
            v.saturating_add(level)
                .max(low)
                .min(high)
                .store_slice(&mut bytes[c]);
        }
        let px = &mut out[x0 * n..(x0 + N) * n];
        for (x, p) in px.chunks_exact_mut(n).enumerate() {
            for (c, v) in p.iter_mut().enumerate() {
                *v = bytes[c][x] as u8;
            }
        }
    }
    let tail: [&[i16]; 4] = std::array::from_fn(|c| rows.get(c).map_or(&[][..], |r| &r[whole..]));
    kernels::pack_int(&mut out[whole * n..], &tail[..n], width - whole);
}

pub(crate) fn pack_i16(level: Level, out: &mut [u8], rows: &[&[i16]], width: usize) {
    dispatch!(level, simd => pack16(simd, out, rows, width));
}

// The irreversible wavelet and colour transform in 16-bit fixed point.

/// A rounding high multiply of each lane by `q`, as [`kernels::mulhrs`]:
/// the products widened to 32 bits, rounded, shifted and narrowed back.
#[inline(always)]
fn mulhrs<S: Simd>(simd: S, v: i16x16<S>, q: i16) -> i16x16<S> {
    let (low, high) = v.widening_mul(i16x16::splat(simd, q));
    let round = i32x8::splat(simd, 1 << 14);
    ((low + round) >> 15).narrow((high + round) >> 15)
}

/// The 9/7's lifting steps in 16 bits, as [`kernels::irr_delta_i16`] and
/// its siblings do them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lift {
    Delta,
    Gamma,
    Beta,
    Alpha,
}

#[inline(always)]
fn fix_step<S: Simd>(simd: S, lift: Lift, x: &mut [i16], a: &[i16], b: &[i16]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let four = i16x16::splat(simd, 4);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = i16x16::from_slice(simd, a) + i16x16::from_slice(simd, b);
        let v = i16x16::from_slice(simd, x);
        let v = match lift {
            Lift::Delta => v - mulhrs(simd, s, kernels::Q_DELTA),
            Lift::Gamma => v - mulhrs(simd, s, kernels::Q_GAMMA),
            // Q_BETA stores eight times the factor. Undo that scale with the
            // same rounding as the scalar kernel.
            Lift::Beta => v + ((mulhrs(simd, s, kernels::Q_BETA) + four) >> 3),
            Lift::Alpha => v + mulhrs(simd, s, kernels::Q_ALPHA),
        };
        v.store_slice(x);
    }
    match lift {
        Lift::Delta => kernels::irr_delta_i16(xr, ar, br),
        Lift::Gamma => kernels::irr_gamma_i16(xr, ar, br),
        Lift::Beta => kernels::irr_beta_i16(xr, ar, br),
        Lift::Alpha => kernels::irr_alpha_i16(xr, ar, br),
    }
}

pub(crate) fn delta_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Delta, x, a, b));
}

pub(crate) fn gamma_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Gamma, x, a, b));
}

pub(crate) fn beta_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Beta, x, a, b));
}

pub(crate) fn alpha_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => fix_step(simd, Lift::Alpha, x, a, b));
}

/// Multiplies by a factor between 1 and 2, as [`kernels::scale_i16`].
#[inline(always)]
fn scale16<S: Simd>(simd: S, x: &mut [i16], f: f32) {
    let q = kernels::q15(f64::from(f) - 1.0);
    let (xs, xr) = x.as_chunks_mut::<N>();
    for x in xs {
        let v = i16x16::from_slice(simd, x);
        (v + mulhrs(simd, v, q)).store_slice(x);
    }
    kernels::scale_i16(xr, f);
}

pub(crate) fn scale_i16(level: Level, x: &mut [i16], f: f32) {
    dispatch!(level, simd => scale16(simd, x, f));
}

/// Doubles odd samples held at half their value, as
/// [`kernels::double_i16`].
#[inline(always)]
fn double16<S: Simd>(simd: S, x: &mut [i16]) {
    let (xs, xr) = x.as_chunks_mut::<N>();
    for x in xs {
        let v = i16x16::from_slice(simd, x);
        (v + v).store_slice(x);
    }
    kernels::double_i16(xr);
}

pub(crate) fn double_i16(level: Level, x: &mut [i16]) {
    dispatch!(level, simd => double16(simd, x));
}

/// Tier-1's magnitudes, the sign in the top bit, times `f`, rounded and
/// saturated, as [`kernels::transfer_irr_i16`].
#[inline(always)]
fn transfer16<S: Simd>(simd: S, out: &mut [i16], mags: &[u32], f: f32) {
    let len = out.len().min(mags.len());
    let (out, mags) = (&mut out[..len], &mags[..len]);
    let fv = f32x16::splat(simd, f);
    let top = f32x16::splat(simd, 32767.0);
    let magnitude = u32x16::splat(simd, !NEG);
    let sign = u32x16::splat(simd, NEG);
    let zero = i32x16::splat(simd, 0);
    let (os, or) = out.as_chunks_mut::<N>();
    let (ms, mr) = mags.as_chunks::<N>();
    for (o, m) in os.iter_mut().zip(ms) {
        let m = u32x16::from_slice(simd, m);
        let whole: i32x16<S> = (m & magnitude).bitcast();
        let v = (f32x16::float_from(whole) * fv).round_ties_even().min(top);
        let v = i32x16::truncate_from(v);
        let negative = (m & sign).simd_ne(u32x16::splat(simd, 0));
        let v = negative.select(zero - v, v);
        let (low, high) = v.split();
        low.narrow(high).store_slice(o);
    }
    kernels::transfer_irr_i16(or, mr, f);
}

pub(crate) fn transfer_i16(level: Level, out: &mut [i16], mags: &[u32], f: f32) {
    dispatch!(level, simd => transfer16(simd, out, mags, f));
}

/// The irreversible colour transform in 16-bit fixed point in place, as
/// [`kernels::ict_i16`].
#[inline(always)]
fn ict16<S: Simd>(simd: S, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    let len = y.len().min(cb.len()).min(cr.len());
    let (y, cb, cr) = (&mut y[..len], &mut cb[..len], &mut cr[..len]);
    let (ys, yr) = y.as_chunks_mut::<N>();
    let (us, ur) = cb.as_chunks_mut::<N>();
    let (vs, vr) = cr.as_chunks_mut::<N>();
    for ((y, u), v) in ys.iter_mut().zip(us.iter_mut()).zip(vs.iter_mut()) {
        let (l, cu, cv) = (
            i16x16::from_slice(simd, y),
            i16x16::from_slice(simd, u),
            i16x16::from_slice(simd, v),
        );
        let r = l + cv + mulhrs(simd, cv, kernels::Q_CR_R);
        let g = l - mulhrs(simd, cu, kernels::Q_CB_G) - mulhrs(simd, cv, kernels::Q_CR_G);
        let b = l + cu + mulhrs(simd, cu, kernels::Q_CB_B);
        r.store_slice(y);
        g.store_slice(u);
        b.store_slice(v);
    }
    kernels::ict_i16(yr, ur, vr);
}

pub(crate) fn ict_i16(level: Level, y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    dispatch!(level, simd => ict16(simd, y, cb, cr));
}

/// Rows of 16-bit fixed-point samples of 8-bit components to interleaved
/// bytes, as [`kernels::pack_fix`] does: level shifted, rounded half to
/// even and clamped. The additions saturate, which changes only samples
/// far above the clamp.
#[inline(always)]
fn pack_fix16<S: Simd>(simd: S, out: &mut [u8], rows: &[&[i16]], width: usize) {
    const SHIFT: u32 = kernels::FIX - 8;
    let n = rows.len();
    let whole = width / N * N;
    let k = |v: i16| i16x16::splat(simd, v);
    let (low, high, level, half, one) = (
        k(0),
        k(255),
        k(128 << SHIFT),
        k((1 << (SHIFT - 1)) - 1),
        k(1),
    );
    let mut bytes = [[0i16; N]; 4];
    for x0 in (0..whole).step_by(N) {
        for (c, row) in rows.iter().enumerate() {
            let v = i16x16::from_slice(simd, &row[x0..x0 + N]).saturating_add(level);
            let odd = (v >> SHIFT) & one;
            let v = v.saturating_add(half).saturating_add(odd) >> SHIFT;
            v.max(low).min(high).store_slice(&mut bytes[c]);
        }
        let px = &mut out[x0 * n..(x0 + N) * n];
        for (x, p) in px.chunks_exact_mut(n).enumerate() {
            for (c, v) in p.iter_mut().enumerate() {
                *v = bytes[c][x] as u8;
            }
        }
    }
    let tail: [&[i16]; 4] = std::array::from_fn(|c| rows.get(c).map_or(&[][..], |r| &r[whole..]));
    kernels::pack_fix(&mut out[whole * n..], &tail[..n], width - whole);
}

pub(crate) fn pack_fix(level: Level, out: &mut [u8], rows: &[&[i16]], width: usize) {
    dispatch!(level, simd => pack_fix16(simd, out, rows, width));
}

#[cfg(test)]
mod tests;
