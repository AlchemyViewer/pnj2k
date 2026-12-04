//! Strips of the floating-point 9/7 that hold Tier-1's samples as they
//! come, in 16 bits ([`kernels::held_i16`]), and dequantise them as a line
//! of them is copied out ([`kernels::unheld_f32`]): half the bytes of
//! samples dequantised as they are stored, written once and read once.

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, f32x16, i16x16, i16x32, i32x16, u32x16};

use super::{Lift, N, block16, fix_lanes, lift_lines};
use crate::tier1::fast::NEG;
use crate::transform::kernels::{self, GAMMA};

/// 16 of Tier-1's magnitudes, the sign in the top bit, held as
/// [`kernels::held_i16`] holds each.
#[inline(always)]
fn held16<S: Simd>(simd: S, m: u32x16<S>) -> i16x16<S> {
    let m: i32x16<S> = m.bitcast();
    let v = ((m >> 31) & i32x16::splat(simd, -0x8000)) | (m & i32x16::splat(simd, 0x7FFF));
    let (low, high) = v.split();
    low.narrow(high)
}

/// Tier-1's magnitudes held as [`kernels::transfer_held`] holds them.
#[inline(always)]
fn held_row<S: Simd>(simd: S, out: &mut [i16], mags: &[u32]) {
    let len = out.len().min(mags.len());
    let (out, mags) = (&mut out[..len], &mags[..len]);
    let (os, or) = out.as_chunks_mut::<N>();
    let (ms, mr) = mags.as_chunks::<N>();
    for (o, m) in os.iter_mut().zip(ms) {
        held16(simd, u32x16::from_slice(simd, m)).store_slice(o);
    }
    kernels::transfer_held(or, mr);
}

/// A code-block's rows from Tier-1 ([`kernels::block`]), each held as
/// [`kernels::transfer_held`] holds it, under one dispatch for them all.
/// The factor is taken as the strip's samples are copied out
/// ([`unhold_f32`]).
pub(crate) fn transfer_held(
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
        |m| held16(simd, m),
        #[inline(always)]
        |o, m| held_row(simd, o, m),
    ));
}

/// Samples held as [`kernels::held_i16`] holds them, dequantised by `f`
/// into `out`, as [`kernels::unhold_f32`].
#[inline(always)]
fn unhold<S: Simd>(simd: S, out: &mut [f32], held: &[i16], f: f32) {
    let len = out.len().min(held.len());
    let (out, held) = (&mut out[..len], &held[..len]);
    let fv = f32x16::splat(simd, f);
    let magnitude = i32x16::splat(simd, 0x7FFF);
    let sign = u32x16::splat(simd, NEG);
    let (os, or) = out.as_chunks_mut::<N>();
    let (hs, hr) = held.as_chunks::<N>();
    for (o, h) in os.iter_mut().zip(hs) {
        // Widened with its sign, a sample's top bit is the word's.
        let (low, high) = i16x16::from_slice(simd, h).widen();
        let w = low.combine(high);
        let v = f32x16::float_from(w & magnitude) * fv;
        let bits: u32x16<S> = v.bitcast();
        let w: u32x16<S> = w.bitcast();
        let signed: f32x16<S> = (bits | (w & sign)).bitcast();
        signed.store_slice(o);
    }
    kernels::unhold_f32(or, hr, f);
}

/// Samples held as [`kernels::held_i16`] holds them, dequantised by `f`
/// into `out` ([`kernels::unhold_f32`]): the bits the transfer of the same
/// magnitudes to `f32` gives ([`kernels::transfer_irr_f32`]).
pub(crate) fn unhold_f32(level: Level, held: &[i16], out: &mut [f32], f: f32) {
    dispatch!(level, simd => unhold(simd, out, held, f));
}

/// The second lifting step of the 9/7 on a line of +0.0, which it writes
/// rather than reads: `x = 0.0 - GAMMA * (a + b)`, the subtraction from
/// +0.0 that [`super::gamma_f32`] makes of a sample of +0.0, never a
/// negation of the product, which where it is +0.0 would give -0.0. Of a
/// line longer than its neighbours, the samples past them are zeros, as
/// the step leaves them.
#[inline(always)]
fn gamma_zeros<S: Simd>(simd: S, x: &mut [f32], a: &[f32], b: &[f32]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, past) = x.split_at_mut(len);
    past.fill(0.0);
    let (a, b) = (&a[..len], &b[..len]);
    let cv = f32x16::splat(simd, GAMMA);
    let zero = f32x16::splat(simd, 0.0);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = f32x16::from_slice(simd, a) + f32x16::from_slice(simd, b);
        (zero - cv * s).store_slice(x);
    }
    xr.fill(0.0);
    kernels::irr_step_f32(xr, ar, br, GAMMA);
}

/// [`super::gamma_f32`] of a line of +0.0, written without reading it
/// ([`gamma_zeros`]).
pub(crate) fn gamma_zeros_f32(level: Level, x: &mut [f32], a: &[f32], b: &[f32]) {
    dispatch!(level, simd => gamma_zeros(simd, x, a, b));
}

/// The second lifting step of the 9/7 in 16 bits over a level's lines
/// held whole, as [`super::gamma_whole_i16`] takes it, on a line of zeros,
/// which it writes rather than reads: `0.saturating_sub(m)` of each term
/// `m`, the step's own, never `-m`, which wraps where `m` is -32768. Of a
/// line longer than its neighbours, the samples past them are zeros.
#[inline(always)]
fn gamma_whole_zeros16<S: Simd>(simd: S, x: &mut [i16], a: &[i16], b: &[i16]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, past) = x.split_at_mut(len);
    past.fill(0);
    lift_lines(
        simd,
        x,
        a,
        b,
        #[inline(always)]
        |_: i16x32<S>, a, b| fix_lanes(simd, Lift::GammaWhole, i16x32::splat(simd, 0), a, b),
        #[inline(always)]
        |_: i16x16<S>, a, b| fix_lanes(simd, Lift::GammaWhole, i16x16::splat(simd, 0), a, b),
        #[inline(always)]
        |x: &mut [i16], a: &[i16], b: &[i16]| {
            x.fill(0);
            kernels::irr_gamma_whole_i16(x, a, b);
        },
    );
}

/// [`super::gamma_whole_i16`] of a line of zeros, written without reading
/// it ([`gamma_whole_zeros16`]).
pub(crate) fn gamma_whole_zeros_i16(level: Level, x: &mut [i16], a: &[i16], b: &[i16]) {
    dispatch!(level, simd => gamma_whole_zeros16(simd, x, a, b));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every instruction set level the host can run, best first.
    fn levels() -> Vec<Level> {
        let best = Level::new();
        let mut all = vec![best];
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            all.extend(best.as_avx512().map(Level::Avx512));
            all.extend(best.as_avx2().map(Level::Avx2));
            all.extend(best.as_sse4_2().map(Level::Sse4_2));
            all.extend(best.as_sse2().map(Level::Sse2));
        };
        all.push(Level::baseline());
        all
    }

    /// Factors a strip takes: a band's step at twice its value, through the
    /// 9/7's level factors, from far below 1 to far above, and none at all.
    const FACTORS: [f32; 9] = [
        0.0,
        1.0e-30,
        0.000_123_4,
        0.012_345_67,
        0.5,
        0.718_428_2,
        1.0,
        3.217_391_3,
        1234.567,
    ];

    /// Every magnitude of up to 15 bits with each sign, a zero magnitude
    /// with a sign among them, held and dequantised again, gives the bits
    /// the transfer to `f32` gives (vector and scalar, at every level), and
    /// a sample of the generic decoder held gives those
    /// [`kernels::dequantise_f32`] gives it.
    #[test]
    fn samples_held_dequantise_as_the_transfer_to_f32() {
        let mags: Vec<u32> = (0..1u32 << 15).flat_map(|m| [m, m | NEG]).collect();
        let n = mags.len();
        for f in FACTORS {
            let mut want = vec![0.0f32; n];
            kernels::transfer_irr_f32(&mut want, &mags, f);
            let want: Vec<u32> = want.iter().map(|v| v.to_bits()).collect();
            for level in levels() {
                let mut old = vec![0.0f32; n];
                super::super::transfer_f32(level, &mut old, n, &mags, n, f);
                let mut held = vec![0i16; n];
                transfer_held(level, &mut held, n, &mags, n, f);
                let mut got = vec![0.0f32; n];
                unhold_f32(level, &held, &mut got, f);
                for i in 0..n {
                    assert_eq!(
                        got[i].to_bits(),
                        want[i],
                        "{:#x} by {f} at {level:?}",
                        mags[i]
                    );
                    assert_eq!(
                        old[i].to_bits(),
                        want[i],
                        "{:#x} by {f} at {level:?}",
                        mags[i]
                    );
                }
            }
            for &m in &mags {
                let (mag, neg) = (u64::from(m & !NEG), m & NEG != 0);
                let held = kernels::held_sample(mag, neg, f);
                assert_eq!(held, kernels::held_i16(m));
                let want = kernels::dequantise_f32(mag, neg, f);
                assert_eq!(
                    kernels::unheld_f32(held, f).to_bits(),
                    want.to_bits(),
                    "{m:#x}"
                );
            }
        }
    }

    /// The second step written on lines of zeros gives the bits the step
    /// gives lines of zeros, at every length and level, in `f32` and in 16
    /// bits: +0.0 where the product is +0.0 or -0.0, and saturated where the
    /// neighbours' term is the most negative.
    #[test]
    fn the_second_step_from_zeros_gives_the_step_on_zeros() {
        let floats = [0.0f32, -0.0, 1.5, -2.25, 1.0e-40, -1.0e-40, 3.0e38, -3.0e38];
        let shorts = [0i16, 1, -1, 7, -7, i16::MAX, i16::MIN, 12_345, -12_345];
        for n in 0..80usize {
            let a: Vec<f32> = (0..n).map(|i| floats[i % floats.len()]).collect();
            let b: Vec<f32> = (0..n).map(|i| floats[(i * 3 + 1) % floats.len()]).collect();
            let a16: Vec<i16> = (0..n).map(|i| shorts[i % shorts.len()]).collect();
            let b16: Vec<i16> = (0..n).map(|i| shorts[(i * 5 + 2) % shorts.len()]).collect();
            for level in levels() {
                let mut want = vec![0.0f32; n + 2];
                super::super::gamma_f32(level, &mut want, &a, &b);
                let mut got = vec![f32::NAN; n + 2];
                gamma_zeros_f32(level, &mut got, &a, &b);
                let bits = |v: &[f32]| v.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
                assert_eq!(bits(&got), bits(&want), "{n} at {level:?}");
                let mut want = vec![0i16; n + 2];
                super::super::gamma_whole_i16(level, &mut want, &a16, &b16);
                let mut got = vec![-9i16; n + 2];
                gamma_whole_zeros_i16(level, &mut got, &a16, &b16);
                assert_eq!(got, want, "{n} at {level:?}");
            }
        }
    }

    /// A block's rows held at every width, narrow ones by the vector of
    /// several rows, a stride apart, as the scalar form holds each row,
    /// leaving the samples between the rows as they were.
    #[test]
    fn blocks_held_match_their_scalar_form() {
        for width in 1..=40usize {
            let rows = 9;
            let stride = width + 3;
            let mags: Vec<u32> = (0..width * rows)
                .map(|i| (i as u32).wrapping_mul(2_654_435_761) & (NEG | 0x7FFF))
                .collect();
            let mut want = vec![-7i16; stride * rows];
            kernels::block(&mut want, stride, &mags, width, kernels::transfer_held);
            for level in levels() {
                let mut got = vec![-7i16; stride * rows];
                transfer_held(level, &mut got, stride, &mags, width, 1.0);
                assert_eq!(got, want, "{width} wide at {level:?}");
            }
        }
    }
}
