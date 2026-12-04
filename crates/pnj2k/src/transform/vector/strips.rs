//! Strips of the floating-point 9/7 that hold Tier-1's samples as they
//! come, in 16 bits ([`kernels::held_i16`]), and dequantise them as a line
//! of them is copied out ([`kernels::unheld_f32`]): half the bytes of
//! samples dequantised as they are stored, written once and read once.

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, f32x16, i16x16, i32x16, u32x16};

use super::{N, block16};
use crate::tier1::fast::NEG;
use crate::transform::kernels;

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
