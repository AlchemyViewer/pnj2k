//! The forward transform's kernels in scalar form: each is the reference
//! its vector form is tested against, and finishes a line's last samples.
//!
//! The 9/7 runs in `f32`, as the decoder's floating point does, each step
//! the sum of two neighbours times the step's factor added to the sample,
//! with no fused multiply-add, so that the vector forms give the same bits.
//! An encoder needs the precision: the coarsest bands' quantisation steps
//! are a few hundredths of a code value, finer than 16-bit fixed point can
//! hold them, and what a texture shows at a distance is made of them. The
//! 5/3 runs in 16-bit integers where a component's coefficients, the
//! reversible colour transform's included, stay inside 16 bits whatever its
//! samples are, as an 8-bit image's do, and in 32 bits where they stay
//! inside 32 (`samples::Kind::of`). Its steps wrap, which on an image's
//! samples they never need to; the decoder's 16-bit 5/3 saturates instead,
//! for the coefficients a codestream can give that no image does.
//! Components past 16 bits take the 9/7 in `f64`, and a 5/3 whose
//! coefficients may pass 32 bits runs in 64-bit integers.

// The 9/7 lifting parameters (T.800 Table F.4) and K.
pub(crate) const ALPHA: f32 = -1.586_134_3;
pub(crate) const BETA: f32 = -0.052_980_12;
pub(crate) const GAMMA: f32 = 0.882_911_1;
pub(crate) const DELTA: f32 = 0.443_506_87;
pub(crate) const K: f64 = 1.230_174_104_914_001;

/// The forward irreversible colour transform's factors (T.800 G.3), the
/// BT.601 matrix the five-decimal values of T.800 G.3.1 round, to six
/// decimals, so that grey has no chroma and the decoder's inverse undoes
/// it to within a millionth of the range: well within a code value of the
/// components of up to 16 bits that take them. The exact matrix in `f32`
/// changed a quarter to a third of texture encodes by a few bytes, their
/// PSNR by under 0.06 dB either way and 0.0002 dB on average. Deeper
/// components take it in `f64` ([`crate::transform::ICT_FORWARD`]).
pub(crate) const ICT: [[f32; 3]; 3] = [
    [0.299, 0.587, 0.114],
    [-0.168_736, -0.331_264, 0.5],
    [0.5, -0.418_688, -0.081_312],
];

/// Fraction bits a quantised irreversible coefficient keeps below its
/// last coded plane, for the distortion each pass removes.
pub(crate) const FRAC: u32 = 6;

// 9/7 in f32.

/// `x += c * (a + b)`, sample by sample.
pub(crate) fn lift_f32(x: &mut [f32], a: &[f32], b: &[f32], c: f32) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x += c * (a + b);
    }
}

// 5/3 in integers (T.800 F.4.8.1).

/// `x -= floor((a + b) / 2)` on odd samples.
pub(crate) fn predict_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_sub(a.wrapping_add(b) >> 1);
    }
}

/// `x += floor((a + b + 2) / 4)` on even samples.
pub(crate) fn update_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_add(a.wrapping_add(b).wrapping_add(2) >> 2);
    }
}

/// `x -= floor((a + b) / 2)` on odd samples, in 32 bits.
pub(crate) fn predict_i32(x: &mut [i32], a: &[i32], b: &[i32]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_sub(a.wrapping_add(b) >> 1);
    }
}

/// `x += floor((a + b + 2) / 4)` on even samples, in 32 bits.
pub(crate) fn update_i32(x: &mut [i32], a: &[i32], b: &[i32]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_add(a.wrapping_add(b).wrapping_add(2) >> 2);
    }
}

/// Splits `line` into its even samples, `lo`, and its odd ones, `hi`.
pub(crate) fn split<T: Copy>(line: &[T], lo: &mut [T], hi: &mut [T]) {
    let (pairs, rest) = line.as_chunks::<2>();
    for ((pair, l), h) in pairs.iter().zip(lo.iter_mut()).zip(hi.iter_mut()) {
        *l = pair[0];
        *h = pair[1];
    }
    if let [last] = rest {
        lo[pairs.len()] = *last;
    }
}

// The input stage: interleaved 8-bit pixels to one row of each component,
// level shifted (T.800 G.1.1).

/// 8-bit samples of `channels` interleaved channels, channel `c`, to `f32`.
pub(crate) fn f32_from_u8(out: &mut [f32], px: &[u8], channels: usize, c: usize) {
    for (o, p) in out.iter_mut().zip(px.chunks_exact(channels)) {
        *o = f32::from(p[c]) - 128.0;
    }
}

/// 8-bit samples to integers, level shifted.
pub(crate) fn int_from_u8(out: &mut [i16], px: &[u8], channels: usize, c: usize) {
    for (o, p) in out.iter_mut().zip(px.chunks_exact(channels)) {
        *o = i16::from(p[c]) - 128;
    }
}

/// The forward irreversible colour transform from the first three of
/// `channels` interleaved 8-bit channels.
pub(crate) fn ict_from_u8(
    y: &mut [f32],
    cb: &mut [f32],
    cr: &mut [f32],
    px: &[u8],
    channels: usize,
) {
    let rows = y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut());
    for (((y, cb), cr), p) in rows.zip(px.chunks_exact(channels)) {
        let (r, g, b) = (
            f32::from(p[0]) - 128.0,
            f32::from(p[1]) - 128.0,
            f32::from(p[2]) - 128.0,
        );
        let t = |k: &[f32; 3]| k[0] * r + k[1] * g + k[2] * b;
        *y = t(&ICT[0]);
        *cb = t(&ICT[1]);
        *cr = t(&ICT[2]);
    }
}

/// The forward reversible colour transform (T.800 G.2) from the first
/// three of `channels` interleaved 8-bit channels.
pub(crate) fn rct_from_u8(
    y: &mut [i16],
    cb: &mut [i16],
    cr: &mut [i16],
    px: &[u8],
    channels: usize,
) {
    let rows = y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut());
    for (((y, cb), cr), p) in rows.zip(px.chunks_exact(channels)) {
        let (r, g, b) = (
            i16::from(p[0]) - 128,
            i16::from(p[1]) - 128,
            i16::from(p[2]) - 128,
        );
        *y = (r + 2 * g + b) >> 2;
        *cb = b - g;
        *cr = r - g;
    }
}

/// Whether every pixel of a row of `channels` interleaved 8-bit channels
/// has its last, its alpha, at 255.
pub(crate) fn opaque(row: &[u8], channels: usize) -> bool {
    row.iter()
        .skip(channels - 1)
        .step_by(channels)
        .all(|&a| a == u8::MAX)
}

/// Quantises a band's row into a code-block's row: magnitudes times `m`,
/// rounded down, the sign in the top bit; giving the OR of the magnitudes.
/// `m` carries the [`FRAC`] fraction bits.
pub(crate) fn quantise_f32(out: &mut [u32], row: &[f32], m: f32) -> u32 {
    let mut or = 0;
    for (o, &v) in out.iter_mut().zip(row) {
        let q = (v.abs() * m) as u32;
        or |= q;
        *o = if v < 0.0 && q != 0 { q | 1 << 31 } else { q };
    }
    or
}

/// The reversible path's quantisation: none; the magnitudes with the sign
/// in the top bit.
pub(crate) fn quantise_i16(out: &mut [u32], row: &[i16]) -> u32 {
    let mut or = 0;
    for (o, &v) in out.iter_mut().zip(row) {
        let q = u32::from(v.unsigned_abs());
        or |= q;
        *o = if v < 0 { q | 1 << 31 } else { q };
    }
    or
}

// 9/7 in f64 and 5/3 in 64-bit integers, for components past 16 bits and
// 5/3 coefficients past 32 bits (T.800 F.4.8).

/// The 9/7's lifting steps in `f64`.
pub(crate) const ALPHA_64: f64 = -1.586_134_342_059_924;
pub(crate) const BETA_64: f64 = -0.052_980_118_572_961;
pub(crate) const GAMMA_64: f64 = 0.882_911_075_530_934;
pub(crate) const DELTA_64: f64 = 0.443_506_852_043_971;

/// `x += c * (a + b)`, sample by sample, in `f64`.
pub(crate) fn lift_f64(x: &mut [f64], a: &[f64], b: &[f64], c: f64) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x += c * (a + b);
    }
}

/// `x -= floor((a + b) / 2)` on odd samples, in 64 bits.
pub(crate) fn predict_i64(x: &mut [i64], a: &[i64], b: &[i64]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_sub(a.wrapping_add(b) >> 1);
    }
}

/// `x += floor((a + b + 2) / 4)` on even samples, in 64 bits.
pub(crate) fn update_i64(x: &mut [i64], a: &[i64], b: &[i64]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_add(a.wrapping_add(b).wrapping_add(2) >> 2);
    }
}

/// The sign bit of a quantised coefficient of 64 bits.
pub(crate) const NEG_64: u64 = 1 << 63;

/// Samples, multiplied by `m`, to 64-bit magnitudes with the sign in bit
/// 63, giving their OR: bit 63 set where one reached it.
pub(crate) fn quantise_wide(out: &mut [u64], row: impl Iterator<Item = f64>, m: f64) -> u64 {
    let mut or = 0;
    for (o, v) in out.iter_mut().zip(row) {
        let q = (v.abs() * m) as u64;
        or |= q;
        *o = if v < 0.0 && q != 0 { q | NEG_64 } else { q };
    }
    or
}

/// Integer samples to 64-bit magnitudes with the sign in bit 63, giving
/// their OR.
pub(crate) fn quantise_int_wide(out: &mut [u64], row: impl Iterator<Item = i64>) -> u64 {
    let mut or = 0;
    for (o, v) in out.iter_mut().zip(row) {
        let q = v.unsigned_abs();
        or |= q;
        *o = if v < 0 { q | NEG_64 } else { q };
    }
    or
}

/// 32-bit integer samples to magnitudes with the sign in bit 31, giving
/// their OR. The transform keeps them below 2^31.
pub(crate) fn quantise_i32(out: &mut [u32], row: &[i32]) -> u32 {
    let mut or = 0;
    for (o, &v) in out.iter_mut().zip(row) {
        let q = v.unsigned_abs();
        or |= q;
        *o = if v < 0 { q | 1 << 31 } else { q };
    }
    or
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grey_stays_grey() {
        let px = [77u8, 77, 77];
        let (mut y, mut cb, mut cr) = ([0f32], [0f32], [0f32]);
        ict_from_u8(&mut y, &mut cb, &mut cr, &px, 3);
        assert!((y[0] + 51.0).abs() < 1e-4);
        assert!(cb[0].abs() < 1e-4 && cr[0].abs() < 1e-4);
    }

    /// The lifting parameters and K, digit for digit (Table F.4), and the
    /// single-precision ones the `f32` nearest them, but beta, which is
    /// the next one up, as the decoder's is.
    #[test]
    fn the_lifting_parameters_are_table_f4s() {
        assert_eq!(ALPHA_64.to_string(), "-1.586134342059924");
        assert_eq!(BETA_64.to_string(), "-0.052980118572961");
        assert_eq!(GAMMA_64.to_string(), "0.882911075530934");
        assert_eq!(DELTA_64.to_string(), "0.443506852043971");
        assert_eq!(K.to_string(), "1.230174104914001");
        let steps = |single: f32, table: f64| single.to_bits() - (table as f32).to_bits();
        assert_eq!(steps(ALPHA, -1.586_134_342_059_924), 0);
        assert_eq!(steps(BETA, -0.052_980_118_572_961), 1);
        assert_eq!(steps(GAMMA, 0.882_911_075_530_934), 0);
        assert_eq!(steps(DELTA, 0.443_506_852_043_971), 0);
    }

    /// The two steps of 1D_FILTD5-3R (Formulae F-9 and F-10) on the line
    /// 11, 4, 3, 3, -10 at an even place, its ends reflected: 10, -3, 4,
    /// 7, -6.
    #[test]
    fn the_53_steps_are_formulae_f9_and_f10() {
        macro_rules! check {
            ($predict:ident, $update:ident) => {
                let mut odd = [4, 3];
                $predict(&mut odd, &[11, 3], &[3, -10]);
                assert_eq!(odd, [-3, 7]);
                let mut even = [11, 3, -10];
                $update(&mut even, &[-3, -3, 7], &[-3, 7, 7]);
                assert_eq!(even, [10, 4, -6]);
            };
        }
        check!(predict_i16, update_i16);
        check!(predict_i32, update_i32);
        check!(predict_i64, update_i64);
    }

    /// The level shift (G.1.1) and the forward reversible transform
    /// (Formulae G-3 to G-5), where the quotient's floor is not its
    /// truncation: (-100, 30, 73) and (73, -28, -100) after the shift.
    #[test]
    fn the_reversible_colour_transform_is_formulae_g3_to_g5() {
        let px = [28u8, 158, 201, 201, 100, 28];
        let (mut y0, mut y1, mut y2) = ([0i16; 2], [0i16; 2], [0i16; 2]);
        rct_from_u8(&mut y0, &mut y1, &mut y2, &px, 3);
        assert_eq!((y0, y1, y2), ([8, -21], [43, -72], [-130, 101]));
    }

    /// The level shift and the forward irreversible transform (Formulae
    /// G-9 to G-11) of (72, -28, -100) after the shift: -6.308, -52.87472
    /// and 55.85432.
    #[test]
    fn the_colour_transform_is_formulae_g9_to_g11() {
        let px = [200u8, 100, 28];
        let (mut y, mut cb, mut cr) = ([0f32], [0f32], [0f32]);
        ict_from_u8(&mut y, &mut cb, &mut cr, &px, 3);
        assert!((y[0] + 6.308).abs() < 2e-3, "{}", y[0]);
        assert!((cb[0] + 52.874_72).abs() < 2e-3, "{}", cb[0]);
        assert!((cr[0] - 55.854_32).abs() < 2e-3, "{}", cr[0]);
    }

    /// The level shift of unsigned 8-bit samples (Formula G-1) takes 128.
    #[test]
    fn the_level_shift_takes_half_the_range() {
        let px = [0u8, 9, 128, 9, 255, 9];
        let mut ints = [0i16; 3];
        int_from_u8(&mut ints, &px, 2, 0);
        assert_eq!(ints, [-128, 0, 127]);
        let mut floats = [0f32; 3];
        f32_from_u8(&mut floats, &px, 2, 0);
        assert_eq!(floats, [-128.0, 0.0, 127.0]);
    }

    #[test]
    fn the_53_steps_undo_the_decoders() {
        use crate::transform::kernels as inv;
        let x0: Vec<i16> = (0..64).map(|i| (i * 977 % 511 - 255) as i16).collect();
        let a: Vec<i16> = (0..64).map(|i| (i * 1231 % 511 - 255) as i16).collect();
        let b: Vec<i16> = (0..64).map(|i| (i * 433 % 511 - 255) as i16).collect();
        let mut x = x0.clone();
        predict_i16(&mut x, &a, &b);
        inv::rev_predict_i16(&mut x, &a, &b);
        update_i16(&mut x, &a, &b);
        inv::rev_update_i16(&mut x, &a, &b);
        assert_eq!(x, x0);
    }
}
