//! Packers of lines into pixels beside those of `vector.rs`: three
//! channels of 16-bit pixels from 32-bit lines in one pass
//! ([`scale16_rgb`]).

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, i32x16, mask8x64, u8x16, u8x64, u16x8, u16x32, u32x16};

use super::{N, rev32};
use crate::output::Scale16;

/// Where the bytes of three blocks of interleaved 16-bit pixels of three
/// channels come from, eight pixels' 24 samples: byte `b` of block `k` is
/// byte `RGB.0[k][b]` of the block of channel `RGB.1[k][b]` that holds
/// the same eight pixels' samples of that channel.
const RGB: ([[u8; 16]; 3], [[u8; 16]; 3]) = {
    let (mut index, mut source) = ([[0u8; 16]; 3], [[0u8; 16]; 3]);
    let mut i = 0;
    while i < 8 {
        let mut c = 0;
        while c < 3 {
            let (k, p) = ((3 * i + c) / 8, (3 * i + c) % 8);
            index[k][2 * p] = 2 * i as u8;
            index[k][2 * p + 1] = 2 * i as u8 + 1;
            source[k][2 * p] = c as u8;
            source[k][2 * p + 1] = c as u8;
            c += 1;
        }
        i += 1;
    }
    (index, source)
};

/// Three lines of 32-bit samples, a channel's each, as interleaved 16-bit
/// pixels of three channels: each sample clamped to `least..=most` and
/// `add` added, which makes it a sample of its component's plane within
/// its range, then made the pixels' as `scale` makes it, as
/// [`rev32::scale16_line`] makes a channel's samples. The three go into
/// the pixels together, 32 pixels at a time, where each went into a line
/// of its own and from there into the pixels a sample at a time.
pub(crate) fn scale16_rgb(
    level: Level,
    out: &mut [u16],
    lines: [&[i32]; 3],
    clamp: (i32, i32, i32),
    scale: Scale16,
) {
    dispatch!(level, simd => rgb16(simd, out, lines, clamp, scale));
}

#[inline(always)]
fn rgb16<S: Simd>(
    simd: S,
    out: &mut [u16],
    lines: [&[i32]; 3],
    (least, most, add): (i32, i32, i32),
    scale: Scale16,
) {
    let width = lines.iter().fold(out.len() / 3, |w, l| w.min(l.len()));
    let groups = width / (2 * N);
    let whole = groups * 2 * N;
    let (offset, rescale) = scale.terms();
    let bounds = rev32::Bounds {
        least: i32x16::splat(simd, least),
        most: i32x16::splat(simd, most),
        up: i32x16::splat(simd, add.wrapping_add(offset)),
    };
    let (zero, one) = (u8x64::splat(simd, 0), u8x64::splat(simd, 1));
    let shuffle = Shuffle {
        index: [
            blocks(simd, RGB.0[0]),
            blocks(simd, RGB.0[1]),
            blocks(simd, RGB.0[2]),
        ],
        first: [
            simd.simd_eq_u8x64(blocks(simd, RGB.1[0]), zero),
            simd.simd_eq_u8x64(blocks(simd, RGB.1[1]), zero),
            simd.simd_eq_u8x64(blocks(simd, RGB.1[2]), zero),
        ],
        second: [
            simd.simd_eq_u8x64(blocks(simd, RGB.1[0]), one),
            simd.simd_eq_u8x64(blocks(simd, RGB.1[1]), one),
            simd.simd_eq_u8x64(blocks(simd, RGB.1[2]), one),
        ],
    };
    // Each line's whole groups, `groups` of them in each.
    let [r, g, b] = lines;
    let each = [
        &r.as_chunks::<{ 2 * N }>().0[..groups],
        &g.as_chunks::<{ 2 * N }>().0[..groups],
        &b.as_chunks::<{ 2 * N }>().0[..groups],
    ];
    let (pixels, _) = out[..whole * 3].as_chunks_mut::<{ 6 * N }>();
    match rescale {
        None => {
            for (k, at) in (0..groups).zip(pixels) {
                let v = [
                    samples16(simd, &bounds, None, &each[0][k]),
                    samples16(simd, &bounds, None, &each[1][k]),
                    samples16(simd, &bounds, None, &each[2][k]),
                ];
                interleave3(simd, at, v, &shuffle);
            }
        }
        Some([most_out, half, m, shift]) => {
            let terms = rev32::Terms {
                most_out: u32x16::splat(simd, most_out),
                half: u32x16::splat(simd, half),
                m: u32x16::splat(simd, m),
                shift,
            };
            let terms = Some(&terms);
            for (k, at) in (0..groups).zip(pixels) {
                let v = [
                    samples16(simd, &bounds, terms, &each[0][k]),
                    samples16(simd, &bounds, terms, &each[1][k]),
                    samples16(simd, &bounds, terms, &each[2][k]),
                ];
                interleave3(simd, at, v, &shuffle);
            }
        }
    }
    for x in whole..width {
        for (c, line) in lines.iter().enumerate() {
            out[3 * x + c] = scale.apply(line[x].clamp(least, most).wrapping_add(add));
        }
    }
}

/// A block of sixteen bytes in each block of a vector.
#[inline(always)]
fn blocks<S: Simd>(simd: S, b: [u8; 16]) -> u8x64<S> {
    u8x64::block_splat(u8x16::simd_from(simd, b))
}

/// The shuffles of [`RGB`]: for each block of pixels, where each byte
/// comes from within its channel's block, and whether that channel is the
/// first or the second.
struct Shuffle<S: Simd> {
    index: [u8x64<S>; 3],
    first: [mask8x64<S>; 3],
    second: [mask8x64<S>; 3],
}

/// 32 samples clamped, made unsigned and rescaled where `terms` says, as
/// [`rev32::scale16_line`] makes them.
///
/// Inlined only without debug assertions, as is [`interleave3`]: an
/// unoptimised build inlines them too, a frame of its own for each call,
/// and they took a decode past a main thread's stack.
#[cfg_attr(not(debug_assertions), inline(always))]
fn samples16<S: Simd>(
    simd: S,
    bounds: &rev32::Bounds<S>,
    terms: Option<&rev32::Terms<S>>,
    line: &[i32; 2 * N],
) -> u16x32<S> {
    let a = rev32::unsigned(simd, bounds, &line[..N]);
    let b = rev32::unsigned(simd, bounds, &line[N..]);
    match terms {
        None => simd.narrow_u32x16(a, b),
        Some(t) => simd.narrow_u32x16(rev32::rescaled(simd, t, a), rev32::rescaled(simd, t, b)),
    }
}

/// 32 pixels of three channels, a channel's samples in each of `v`, into
/// `out`: each block of eight pixels' 24 samples is three blocks of the
/// three channels' bytes shuffled within their blocks and chosen between.
#[cfg_attr(not(debug_assertions), inline(always))]
fn interleave3<S: Simd>(simd: S, out: &mut [u16; 6 * N], v: [u16x32<S>; 3], s: &Shuffle<S>) {
    let [r, g, b] = v;
    let (r, g, b) = (r.to_bytes(), g.to_bytes(), b.to_bytes());
    for k in 0..3 {
        let from_r = simd.swizzle_dyn_within_blocks_u8x64(r, s.index[k]);
        let from_g = simd.swizzle_dyn_within_blocks_u8x64(g, s.index[k]);
        let from_b = simd.swizzle_dyn_within_blocks_u8x64(b, s.index[k]);
        let gb = simd.select_u8x64(s.second[k], from_g, from_b);
        let third = simd.select_u8x64(s.first[k], from_r, gb);
        let (low, high) = third.split();
        let (p0, p1) = low.split();
        let (p2, p3) = high.split();
        for (j, p) in [p0, p1, p2, p3].into_iter().enumerate() {
            let at = 24 * j + 8 * k;
            p.bitcast::<u16x8<S>>().store_slice(&mut out[at..at + 8]);
        }
    }
}
