//! The forward transform's kernels in vector form, for the instruction set
//! the encoder found, through [`fearless_simd`]. Each gives exactly what its
//! scalar form in [`kernels`] gives, the same operations in the same order,
//! so that an encode is the same on every machine; each finishes a line's
//! last samples with the scalar form.

use fearless_simd::prelude::*;
use fearless_simd::{Level, Simd, SimdCvtTruncate, dispatch, f32x16, i16x16, u32x16};

use super::kernels;

const N: usize = 16;

#[inline(always)]
fn lift<S: Simd>(simd: S, x: &mut [f32], a: &[f32], b: &[f32], c: f32) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let cv = f32x16::splat(simd, c);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = f32x16::from_slice(simd, a) + f32x16::from_slice(simd, b);
        (f32x16::from_slice(simd, x) + cv * s).store_slice(x);
    }
    kernels::lift_f32(xr, ar, br, c);
}

/// `x += c * (a + b)`, as [`kernels::lift_f32`].
pub(crate) fn lift_f32(level: Level, x: &mut [f32], a: &[f32], b: &[f32], c: f32) {
    dispatch!(level, simd => lift(simd, x, a, b, c));
}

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
            v + ((s + two) >> 2)
        } else {
            v - (s >> 1)
        };
        v.store_slice(x);
    }
    if update {
        kernels::update_i16(xr, ar, br);
    } else {
        kernels::predict_i16(xr, ar, br);
    }
}

/// The 5/3's prediction of odd samples, as [`kernels::predict_i16`].
pub(crate) fn predict_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => rev_step(simd, false, x, a, b));
}

/// The 5/3's update of even samples, as [`kernels::update_i16`].
pub(crate) fn update_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => rev_step(simd, true, x, a, b));
}

#[inline(always)]
fn split32<S: Simd>(simd: S, line: &[f32], lo: &mut [f32], hi: &mut [f32]) {
    let pairs = (line.len() / 2).min(lo.len()).min(hi.len());
    let whole = pairs / N * N;
    let (ls, _) = line[..2 * whole].as_chunks::<{ 2 * N }>();
    let (los, _) = lo[..whole].as_chunks_mut::<N>();
    let (his, _) = hi[..whole].as_chunks_mut::<N>();
    for ((l, even), odd) in ls.iter().zip(los).zip(his) {
        let a = f32x16::from_slice(simd, &l[..N]);
        let b = f32x16::from_slice(simd, &l[N..]);
        let (e, o) = a.deinterleave(b);
        e.store_slice(even);
        o.store_slice(odd);
    }
    kernels::split(&line[2 * whole..], &mut lo[whole..], &mut hi[whole..]);
}

/// Splits a line into its even and odd samples, as [`kernels::split`].
pub(crate) fn split_f32(level: Level, line: &[f32], lo: &mut [f32], hi: &mut [f32]) {
    dispatch!(level, simd => split32(simd, line, lo, hi));
}

#[inline(always)]
fn split16<S: Simd>(simd: S, line: &[i16], lo: &mut [i16], hi: &mut [i16]) {
    let pairs = (line.len() / 2).min(lo.len()).min(hi.len());
    let whole = pairs / N * N;
    let (ls, _) = line[..2 * whole].as_chunks::<{ 2 * N }>();
    let (los, _) = lo[..whole].as_chunks_mut::<N>();
    let (his, _) = hi[..whole].as_chunks_mut::<N>();
    for ((l, even), odd) in ls.iter().zip(los).zip(his) {
        let a = i16x16::from_slice(simd, &l[..N]);
        let b = i16x16::from_slice(simd, &l[N..]);
        let (e, o) = a.deinterleave(b);
        e.store_slice(even);
        o.store_slice(odd);
    }
    kernels::split(&line[2 * whole..], &mut lo[whole..], &mut hi[whole..]);
}

/// Splits a line into its even and odd samples, as [`kernels::split`].
pub(crate) fn split_i16(level: Level, line: &[i16], lo: &mut [i16], hi: &mut [i16]) {
    dispatch!(level, simd => split16(simd, line, lo, hi));
}

#[inline(always)]
fn quantise<S: Simd>(simd: S, out: &mut [u32], row: &[f32], m: f32) -> u32 {
    let len = out.len().min(row.len());
    let (out, row) = (&mut out[..len], &row[..len]);
    let mv = f32x16::splat(simd, m);
    let zero = f32x16::splat(simd, 0.0);
    let (sign, none) = (u32x16::splat(simd, 1 << 31), u32x16::splat(simd, 0));
    let mut or = none;
    let (os, orest) = out.as_chunks_mut::<N>();
    let (rs, rrest) = row.as_chunks::<N>();
    for (o, r) in os.iter_mut().zip(rs) {
        let v = f32x16::from_slice(simd, r);
        // The precise form saturates as `as u32` does, so a magnitude of
        // 2^32 or more keeps its top bit and the block goes to 64 bits;
        // on x86 the plain form wraps it, to 0 at 2^32.
        let q = u32x16::truncate_from_precise(v.abs() * mv);
        or |= q;
        let negative = v.simd_lt(zero) & q.simd_ne(none);
        negative.select(q | sign, q).store_slice(o);
    }
    let mut lanes = [0u32; N];
    or.store_slice(&mut lanes);
    lanes.iter().fold(0, |a, &b| a | b) | kernels::quantise_f32(orest, rrest, m)
}

/// Quantises a row, as [`kernels::quantise_f32`].
pub(crate) fn quantise_f32(level: Level, out: &mut [u32], row: &[f32], m: f32) -> u32 {
    dispatch!(level, simd => quantise(simd, out, row, m))
}

/// The irreversible colour transform from interleaved pixels, as
/// [`kernels::ict_from_u8`]; vectorised by the compiler, the arithmetic
/// being the scalar form's lane by lane.
pub(crate) fn ict_from_u8(
    level: Level,
    y: &mut [f32],
    cb: &mut [f32],
    cr: &mut [f32],
    px: &[u8],
    channels: usize,
) {
    dispatch!(level, _simd => kernels::ict_from_u8(y, cb, cr, px, channels));
}

#[cfg(test)]
mod tests;
