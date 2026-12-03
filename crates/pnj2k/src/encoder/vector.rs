//! The forward transform's kernels in vector form, for the instruction set
//! the encoder found, through [`fearless_simd`]. Each gives exactly what its
//! scalar form in [`kernels`] gives, the same operations in the same order,
//! so that an encode is the same on every machine; each finishes a line's
//! last samples with the scalar form.

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, f32x16, i16x16, i32x16, u8x16, u8x64, u32x16};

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

/// The OR of a vector's lanes.
#[inline(always)]
fn or_lanes<S: Simd>(or: u32x16<S>) -> u32 {
    let mut lanes = [0u32; N];
    or.store_slice(&mut lanes);
    lanes.iter().fold(0, |a, &b| a | b)
}

#[inline(always)]
fn quantise<S: Simd>(
    simd: S,
    out: &mut [u32],
    width: usize,
    plane: &[f32],
    stride: usize,
    m: f32,
) -> u32 {
    let mv = f32x16::splat(simd, m);
    let zero = f32x16::splat(simd, 0.0);
    let (sign, none) = (u32x16::splat(simd, 1 << 31), u32x16::splat(simd, 0));
    let mut or = none;
    let mut rest = 0;
    for (y, out) in out.chunks_exact_mut(width.max(1)).enumerate() {
        let row = &plane[y * stride..y * stride + width];
        let (os, orest) = out.as_chunks_mut::<N>();
        let (rs, rrest) = row.as_chunks::<N>();
        for (o, r) in os.iter_mut().zip(rs) {
            let v = f32x16::from_slice(simd, r);
            // The precise form saturates as `as u32` does, so a magnitude
            // of 2^32 or more keeps its top bit and the block goes to 64
            // bits; on x86 the plain form wraps it, to 0 at 2^32.
            let q = u32x16::truncate_from_precise(v.abs() * mv);
            or |= q;
            let negative = v.simd_lt(zero) & q.simd_ne(none);
            negative.select(q | sign, q).store_slice(o);
        }
        rest |= kernels::quantise_f32(orest, rrest, m);
    }
    or_lanes(or) | rest
}

/// Quantises a code-block's rows, as [`kernels::quantise_f32`] does each,
/// giving the magnitudes' OR: `out` holds rows of `width` samples, read
/// from `plane`'s rows `stride` apart from its first sample on.
pub(crate) fn quantise_f32(
    level: Level,
    out: &mut [u32],
    width: usize,
    plane: &[f32],
    stride: usize,
    m: f32,
) -> u32 {
    dispatch!(level, simd => quantise(simd, out, width, plane, stride, m))
}

#[inline(always)]
fn quantise_ints<S: Simd>(
    simd: S,
    out: &mut [u32],
    width: usize,
    plane: &[i16],
    stride: usize,
) -> u32 {
    let sign = i32x16::splat(simd, i32::MIN);
    let mut or = u32x16::splat(simd, 0);
    let mut rest = 0;
    for (y, out) in out.chunks_exact_mut(width.max(1)).enumerate() {
        let row = &plane[y * stride..y * stride + width];
        let (os, orest) = out.as_chunks_mut::<N>();
        let (rs, rrest) = row.as_chunks::<N>();
        for (o, r) in os.iter_mut().zip(rs) {
            let (low, high) = simd.widen_i16x16(i16x16::from_slice(simd, r));
            let v = low.combine(high);
            // An `i16`'s magnitude, -2^15's too, fits 31 bits; a negative
            // sample's is never 0, so its sign bit is the mark.
            let q: u32x16<S> = v.abs().bitcast();
            let negative: u32x16<S> = (v & sign).bitcast();
            or |= q;
            (q | negative).store_slice(o);
        }
        rest |= kernels::quantise_i16(orest, rrest);
    }
    or_lanes(or) | rest
}

/// The reversible path's quantisation of a code-block's rows, as
/// [`kernels::quantise_i16`] does each, laid out as [`quantise_f32`]'s.
pub(crate) fn quantise_i16(
    level: Level,
    out: &mut [u32],
    width: usize,
    plane: &[i16],
    stride: usize,
) -> u32 {
    dispatch!(level, simd => quantise_ints(simd, out, width, plane, stride))
}

// The input stage: sixteen pixels at a time, one to each 32-bit lane, of
// one to four interleaved channels; more channels take the scalar forms.

/// For sixteen pixels of `n` channels, 1 to 4: the byte each of a vector's
/// four 128-bit blocks loads its sixteen bytes from, and for each of the
/// block's bytes the index of the byte it takes of those, so that the
/// block holds four of the pixels, one to a 32-bit lane, their channels
/// in its low bytes (and the first again above them). A block loads from
/// its first pixel where sixteen bytes from there are the pixels', and
/// from sixteen bytes before their end where they are not.
const fn spread(n: usize) -> ([usize; 4], [u8; 64]) {
    let (mut at, mut index) = ([0; 4], [0; 64]);
    let mut k = 0;
    while k < 4 {
        let first = 4 * n * k;
        at[k] = if first + 16 <= 16 * n {
            first
        } else {
            16 * n - 16
        };
        let mut i = 0;
        while i < 16 {
            let byte = if i % 4 < n { i % 4 } else { 0 };
            index[16 * k + i] = (first - at[k] + n * (i / 4) + byte) as u8;
            i += 1;
        }
        k += 1;
    }
    (at, index)
}

/// Sixteen pixels of `C` channels, the `16 * C` bytes `px`, one to each
/// lane, channel `c` in bits `8c..8c + 8`.
#[inline(always)]
fn pixels<S: Simd, const C: usize>(simd: S, px: &[u8]) -> i32x16<S> {
    if C == 4 {
        return u8x64::from_slice(simd, px).bitcast();
    }
    let (at, index) = const { spread(C) };
    let bytes = u8x16::from_slice(simd, &px[at[0]..at[0] + 16])
        .combine(u8x16::from_slice(simd, &px[at[1]..at[1] + 16]))
        .combine(
            u8x16::from_slice(simd, &px[at[2]..at[2] + 16])
                .combine(u8x16::from_slice(simd, &px[at[3]..at[3] + 16])),
        );
    bytes
        .swizzle_dyn_within_blocks(u8x64::from_slice(simd, &index))
        .bitcast()
}

/// Channel `c` of [`pixels`], level shifted.
#[inline(always)]
fn channel<S: Simd>(v: i32x16<S>, c: u32) -> i32x16<S> {
    ((v >> (8 * c)) & 0xFF) - 128
}

/// Sixteen 32-bit integers that fit 16 bits as `i16`.
#[inline(always)]
fn narrow<S: Simd>(simd: S, v: i32x16<S>) -> i16x16<S> {
    let (low, high) = v.split();
    simd.narrow_i32x8(low, high)
}

/// The pixels of a row a vector form takes, of `len` given: the whole
/// steps of [`N`].
#[inline(always)]
fn steps(len: usize) -> usize {
    len / N * N
}

#[inline(always)]
fn ict<S: Simd, const C: usize>(simd: S, y: &mut [f32], cb: &mut [f32], cr: &mut [f32], px: &[u8]) {
    let len = y.len().min(cb.len()).min(cr.len()).min(px.len() / C);
    let whole = steps(len);
    let k = kernels::ICT;
    let (ys, _) = y[..whole].as_chunks_mut::<N>();
    let (cbs, _) = cb[..whole].as_chunks_mut::<N>();
    let (crs, _) = cr[..whole].as_chunks_mut::<N>();
    let pxs = px[..whole * C].chunks_exact(N * C);
    for (((y, cb), cr), px) in ys.iter_mut().zip(cbs).zip(crs).zip(pxs) {
        let v = pixels::<S, C>(simd, px);
        // Each level shifted sample is exact in `f32`, and each sum is
        // the scalar form's, products of the same factors added in the
        // same order.
        let r = f32x16::float_from(channel(v, 0));
        let g = f32x16::float_from(channel(v, 1));
        let b = f32x16::float_from(channel(v, 2));
        (r * k[0][0] + g * k[0][1] + b * k[0][2]).store_slice(y);
        (r * k[1][0] + g * k[1][1] + b * k[1][2]).store_slice(cb);
        (r * k[2][0] + g * k[2][1] + b * k[2][2]).store_slice(cr);
    }
    kernels::ict_from_u8(
        &mut y[whole..len],
        &mut cb[whole..len],
        &mut cr[whole..len],
        &px[whole * C..len * C],
        C,
    );
}

/// The irreversible colour transform from interleaved pixels, as
/// [`kernels::ict_from_u8`].
pub(crate) fn ict_from_u8(
    level: Level,
    y: &mut [f32],
    cb: &mut [f32],
    cr: &mut [f32],
    px: &[u8],
    channels: usize,
) {
    match channels {
        3 => dispatch!(level, simd => ict::<_, 3>(simd, y, cb, cr, px)),
        4 => dispatch!(level, simd => ict::<_, 4>(simd, y, cb, cr, px)),
        _ => kernels::ict_from_u8(y, cb, cr, px, channels),
    }
}

#[inline(always)]
fn rct<S: Simd, const C: usize>(simd: S, y: &mut [i16], cb: &mut [i16], cr: &mut [i16], px: &[u8]) {
    let len = y.len().min(cb.len()).min(cr.len()).min(px.len() / C);
    let whole = steps(len);
    let (ys, _) = y[..whole].as_chunks_mut::<N>();
    let (cbs, _) = cb[..whole].as_chunks_mut::<N>();
    let (crs, _) = cr[..whole].as_chunks_mut::<N>();
    let pxs = px[..whole * C].chunks_exact(N * C);
    for (((y, cb), cr), px) in ys.iter_mut().zip(cbs).zip(crs).zip(pxs) {
        let v = pixels::<S, C>(simd, px);
        let (r, g, b) = (channel(v, 0), channel(v, 1), channel(v, 2));
        narrow(simd, (r + g + g + b) >> 2).store_slice(y);
        narrow(simd, b - g).store_slice(cb);
        narrow(simd, r - g).store_slice(cr);
    }
    kernels::rct_from_u8(
        &mut y[whole..len],
        &mut cb[whole..len],
        &mut cr[whole..len],
        &px[whole * C..len * C],
        C,
    );
}

/// The reversible colour transform from interleaved pixels, as
/// [`kernels::rct_from_u8`].
pub(crate) fn rct_from_u8(
    level: Level,
    y: &mut [i16],
    cb: &mut [i16],
    cr: &mut [i16],
    px: &[u8],
    channels: usize,
) {
    match channels {
        3 => dispatch!(level, simd => rct::<_, 3>(simd, y, cb, cr, px)),
        4 => dispatch!(level, simd => rct::<_, 4>(simd, y, cb, cr, px)),
        _ => kernels::rct_from_u8(y, cb, cr, px, channels),
    }
}

#[inline(always)]
fn floats<S: Simd, const C: usize>(simd: S, out: &mut [f32], px: &[u8], c: usize) {
    let len = out.len().min(px.len() / C);
    let whole = steps(len);
    let (os, _) = out[..whole].as_chunks_mut::<N>();
    for (o, px) in os.iter_mut().zip(px[..whole * C].chunks_exact(N * C)) {
        let v = channel(pixels::<S, C>(simd, px), c as u32);
        f32x16::float_from(v).store_slice(o);
    }
    kernels::f32_from_u8(&mut out[whole..len], &px[whole * C..len * C], C, c);
}

/// Channel `c` of interleaved pixels to `f32`, as [`kernels::f32_from_u8`].
pub(crate) fn f32_from_u8(level: Level, out: &mut [f32], px: &[u8], channels: usize, c: usize) {
    match channels {
        1 => dispatch!(level, simd => floats::<_, 1>(simd, out, px, c)),
        2 => dispatch!(level, simd => floats::<_, 2>(simd, out, px, c)),
        3 => dispatch!(level, simd => floats::<_, 3>(simd, out, px, c)),
        4 => dispatch!(level, simd => floats::<_, 4>(simd, out, px, c)),
        _ => kernels::f32_from_u8(out, px, channels, c),
    }
}

#[inline(always)]
fn ints<S: Simd, const C: usize>(simd: S, out: &mut [i16], px: &[u8], c: usize) {
    let len = out.len().min(px.len() / C);
    let whole = steps(len);
    let (os, _) = out[..whole].as_chunks_mut::<N>();
    for (o, px) in os.iter_mut().zip(px[..whole * C].chunks_exact(N * C)) {
        let v = channel(pixels::<S, C>(simd, px), c as u32);
        narrow(simd, v).store_slice(o);
    }
    kernels::int_from_u8(&mut out[whole..len], &px[whole * C..len * C], C, c);
}

/// Channel `c` of interleaved pixels to integers, as
/// [`kernels::int_from_u8`].
pub(crate) fn int_from_u8(level: Level, out: &mut [i16], px: &[u8], channels: usize, c: usize) {
    match channels {
        1 => dispatch!(level, simd => ints::<_, 1>(simd, out, px, c)),
        2 => dispatch!(level, simd => ints::<_, 2>(simd, out, px, c)),
        3 => dispatch!(level, simd => ints::<_, 3>(simd, out, px, c)),
        4 => dispatch!(level, simd => ints::<_, 4>(simd, out, px, c)),
        _ => kernels::int_from_u8(out, px, channels, c),
    }
}

/// All ones but on the last of each `n` bytes.
const fn colour(n: usize) -> [u8; 64] {
    let mut bytes = [u8::MAX; 64];
    let mut i = n - 1;
    while i < 64 {
        bytes[i] = 0;
        i += n;
    }
    bytes
}

#[inline(always)]
fn opaque_row<S: Simd, const C: usize>(simd: S, row: &[u8]) -> bool {
    // Sixty-four bytes hold whole pixels of two or four channels.
    let (chunks, rest) = row.as_chunks::<64>();
    let mut all = u8x64::splat(simd, u8::MAX);
    for chunk in chunks {
        all &= u8x64::from_slice(simd, chunk);
    }
    let colour = u8x64::from_slice(simd, &const { colour(C) });
    (all | colour).reduce_min() == u8::MAX && kernels::opaque(rest, C)
}

/// Whether a row of pixels has its alpha at 255 throughout, as
/// [`kernels::opaque`].
pub(crate) fn opaque(level: Level, row: &[u8], channels: usize) -> bool {
    match channels {
        2 => dispatch!(level, simd => opaque_row::<_, 2>(simd, row)),
        4 => dispatch!(level, simd => opaque_row::<_, 4>(simd, row)),
        _ => kernels::opaque(row, channels),
    }
}

#[cfg(test)]
mod tests;
