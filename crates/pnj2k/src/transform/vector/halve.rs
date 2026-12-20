//! A row of a mip level made from two rows of the level above, each pixel
//! the rounded mean of the two by two above it ([`kernels::halve_row`]),
//! as vector code.
//!
//! Each step splits 128 bytes of each row above into its even and its odd
//! pixels, sums the four of each pixel made in 16 bits and rounds it, and
//! writes 64 bytes: pixels of one, two and four channels split as lanes of
//! 8, 16 and 32 bits. Pixels of three channels are first spread to four
//! bytes each within blocks of sixteen, and gathered back to three after:
//! sixteen pixels a step. The sums are exact, so every instruction set
//! makes the scalar kernel's bytes; it makes the pixels the steps leave.

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, u8x16, u8x64, u16x32};

use crate::transform::kernels;

/// Where each byte of a block of sixteen comes from to hold four pixels of
/// three channels as four bytes each: the fourth byte the next pixel's
/// first, which goes nowhere.
const SPREAD: [u8; 16] = [0, 1, 2, 3, 3, 4, 5, 6, 6, 7, 8, 9, 9, 10, 11, 12];

/// Where each byte of a block of sixteen comes from to hold the three
/// channels of each of its four pixels of four bytes, in its first twelve.
const GATHER: [u8; 16] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 15, 15, 15, 15];

/// Row `out` of a mip level of `ch` channels from rows `a` and `b` of the
/// level above, `above` pixels wide, as [`kernels::halve_row`] makes it.
pub(crate) fn row(level: Level, out: &mut [u8], a: &[u8], b: &[u8], above: usize, ch: usize) {
    // A row shorter than a step's writes is the scalar kernel's alone.
    let done = if out.len() < 52 {
        0
    } else {
        match ch {
            1 => dispatch!(level, simd => steps::<1, _>(simd, out, a, b, above)),
            2 => dispatch!(level, simd => steps::<2, _>(simd, out, a, b, above)),
            3 => dispatch!(level, simd => steps3(simd, out, a, b, above)),
            _ => dispatch!(level, simd => steps::<4, _>(simd, out, a, b, above)),
        }
    };
    kernels::halve_row(out, a, b, above, ch, done);
}

/// The steps for pixels of `CH` channels, 1, 2 or 4: the pixels made.
#[inline(always)]
fn steps<const CH: usize, S: Simd>(
    simd: S,
    out: &mut [u8],
    a: &[u8],
    b: &[u8],
    above: usize,
) -> usize {
    let width = out.len() / CH;
    // A level above one pixel wide makes a row of one, from it alone.
    if above < 2 * width {
        return 0;
    }
    let two = u16x32::splat(simd, 2);
    let per = 64 / CH;
    let n = width / per;
    for s in 0..n {
        let (o, i) = (64 * s, 128 * s);
        let (even_a, odd_a) = split::<CH, S>(simd, &a[i..i + 128]);
        let (even_b, odd_b) = split::<CH, S>(simd, &b[i..i + 128]);
        let pixels = mean(simd, [even_a, odd_a, even_b, odd_b], two);
        pixels.store_slice(&mut out[o..o + 64]);
    }
    n * per
}

/// The rounded mean of four vectors of bytes, lane by lane.
#[inline(always)]
fn mean<S: Simd>(simd: S, [p, q, r, s]: [u8x64<S>; 4], two: u16x32<S>) -> u8x64<S> {
    let (low_pq, high_pq) = simd.widening_add_u8x64(p, q);
    let (low_rs, high_rs) = simd.widening_add_u8x64(r, s);
    let low = simd.shr_u16x32(low_pq + low_rs + two, 2);
    let high = simd.shr_u16x32(high_pq + high_rs + two, 2);
    simd.narrow_u16x32(low, high)
}

/// The even and the odd pixels of `CH` channels of 128 bytes.
#[cfg_attr(not(debug_assertions), inline(always))]
fn split<const CH: usize, S: Simd>(simd: S, bytes: &[u8]) -> (u8x64<S>, u8x64<S>) {
    let p = u8x64::from_slice(simd, &bytes[..64]);
    let q = u8x64::from_slice(simd, &bytes[64..128]);
    match CH {
        1 => simd.deinterleave_u8x64(p, q),
        2 => {
            let (even, odd) = simd.deinterleave_u16x32(p.bitcast(), q.bitcast());
            (even.bitcast(), odd.bitcast())
        }
        _ => {
            let (even, odd) = simd.deinterleave_u32x16(p.bitcast(), q.bitcast());
            (even.bitcast(), odd.bitcast())
        }
    }
}

/// The steps for pixels of three channels: the pixels made. A step reads
/// 100 bytes of each row above, four past the 32 pixels it takes, and
/// writes 52, four past its sixteen, which the next step or the scalar
/// kernel writes again.
#[inline(always)]
fn steps3<S: Simd>(simd: S, out: &mut [u8], a: &[u8], b: &[u8], above: usize) -> usize {
    let width = out.len() / 3;
    if above < 2 * width {
        return 0;
    }
    let two = u16x32::splat(simd, 2);
    let spread = u8x64::block_splat(u8x16::simd_from(simd, SPREAD));
    let gather = u8x64::block_splat(u8x16::simd_from(simd, GATHER));
    let read = a.len().min(b.len());
    let mut x = 0;
    while 3 * x + 52 <= out.len() && 6 * x + 100 <= read && x + 16 <= width {
        let i = 6 * x;
        let (even_a, odd_a) = split3(simd, &a[i..i + 100], spread);
        let (even_b, odd_b) = split3(simd, &b[i..i + 100], spread);
        let pixels = mean(simd, [even_a, odd_a, even_b, odd_b], two);
        let packed = simd.swizzle_dyn_within_blocks_u8x64(pixels, gather);
        let (low, high) = simd.split_u8x64(packed);
        let (p0, p1) = simd.split_u8x32(low);
        let (p2, p3) = simd.split_u8x32(high);
        let o = 3 * x;
        for (k, p) in [p0, p1, p2, p3].into_iter().enumerate() {
            p.store_slice(&mut out[o + 12 * k..o + 12 * k + 16]);
        }
        x += 16;
    }
    x
}

/// The even and the odd pixels of three channels of the first 96 of 100
/// bytes, as four bytes each.
#[cfg_attr(not(debug_assertions), inline(always))]
fn split3<S: Simd>(simd: S, bytes: &[u8], spread: u8x64<S>) -> (u8x64<S>, u8x64<S>) {
    let p = spread16(simd, &bytes[..52], spread);
    let q = spread16(simd, &bytes[48..100], spread);
    let (even, odd) = simd.deinterleave_u32x16(p.bitcast(), q.bitcast());
    (even.bitcast(), odd.bitcast())
}

/// Sixteen pixels of three channels, the first 48 of 52 bytes, as four
/// bytes each.
#[cfg_attr(not(debug_assertions), inline(always))]
fn spread16<S: Simd>(simd: S, bytes: &[u8], spread: u8x64<S>) -> u8x64<S> {
    let block = |at: usize| u8x16::from_slice(simd, &bytes[at..at + 16]);
    let low = simd.combine_u8x16(block(0), block(12));
    let high = simd.combine_u8x16(block(24), block(36));
    simd.swizzle_dyn_within_blocks_u8x64(simd.combine_u8x32(low, high), spread)
}

#[cfg(test)]
mod tests;
