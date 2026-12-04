//! Vector kernels of the deep paths: a line of 32-bit samples into 16-bit
//! pixels' samples ([`scale16_line`]).

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, i32x16, u32x16};

use crate::output::Scale16;

const N: usize = 16;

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
struct Bounds<S: Simd> {
    least: i32x16<S>,
    most: i32x16<S>,
    up: i32x16<S>,
}

/// A rescaling's terms ([`Scale16::terms`]).
struct Terms<S: Simd> {
    most_out: u32x16<S>,
    half: u32x16<S>,
    m: u32x16<S>,
    shift: u32,
}

/// Sixteen samples clamped and made unsigned.
#[inline(always)]
fn unsigned<S: Simd>(simd: S, b: &Bounds<S>, line: &[i32]) -> u32x16<S> {
    let v = i32x16::from_slice(simd, line);
    (v.max(b.least).min(b.most) + b.up).bitcast()
}

/// Sixteen unsigned samples rescaled: `(u * most_out + half) * m >> shift`.
#[inline(always)]
fn rescaled<S: Simd>(simd: S, t: &Terms<S>, u: u32x16<S>) -> u32x16<S> {
    let n = u * t.most_out + t.half;
    let (low, high) = simd.widening_mul_u32x16(n, t.m);
    simd.narrow_u64x8(low >> t.shift, high >> t.shift)
}
