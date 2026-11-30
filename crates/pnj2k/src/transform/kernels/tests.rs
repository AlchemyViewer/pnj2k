use super::*;
use proptest::prelude::*;

#[test]
fn rounding_high_multiplies_round_to_nearest() {
    assert_eq!(mulhrs(16384, 16384), 8192);
    assert_eq!(mulhrs(3, 16384), 2);
    assert_eq!(mulhrs(-3, 16384), -1);
    assert_eq!(mulhrs(-32768, -32768), -32768);
    assert_eq!(q15(0.5), 16384);
    assert_eq!(q15(1.5), 32767);
}

#[test]
fn the_q15_factors_are_the_lifting_parameters() {
    let close = |q: i16, scale: f64, f: f64| (f64::from(q) / 32768.0 / scale - f).abs() < 2e-5;
    assert!(close(Q_DELTA, 1.0, 2.0 * f64::from(DELTA)));
    assert!(close(Q_GAMMA, 1.0, f64::from(GAMMA) / 2.0));
    assert!(close(Q_BETA, 8.0, -2.0 * f64::from(BETA)));
    assert!(close(Q_ALPHA, 1.0, -f64::from(ALPHA) / 2.0));
    assert!(close(Q_CR_R, 1.0, 0.402));
    assert!(close(Q_CB_B, 1.0, 0.772));
    assert!(close(Q_CB_G, 1.0, 0.344_136));
    assert!(close(Q_CR_G, 1.0, 0.714_136));
}

#[test]
fn the_f32_lifting_parameters_are_table_f4s() {
    use crate::transform::{ALPHA as A, BETA as B, DELTA as D, GAMMA as G};
    for (single, double) in [(ALPHA, A), (GAMMA, G), (DELTA, D)] {
        assert_eq!(single.to_bits(), (double as f32).to_bits());
    }
    assert_eq!(BETA.to_bits(), (B as f32).to_bits() + 1);
}

/// The single-precision lifting parameters are the `f32` nearest Table
/// F.4's values, typed out, but beta, which is the next one up.
#[test]
fn the_f32_lifting_parameters_round_table_f4s_digits() {
    let steps = |single: f32, table: f64| single.to_bits() - (table as f32).to_bits();
    assert_eq!(steps(ALPHA, -1.586_134_342_059_924), 0);
    assert_eq!(steps(BETA, -0.052_980_118_572_961), 1);
    assert_eq!(steps(GAMMA, 0.882_911_075_530_934), 0);
    assert_eq!(steps(DELTA, 0.443_506_852_043_971), 0);
}

/// The two steps of 1D_FILTR5-3R (Formulae F-5 and F-6) on the interleaved
/// line 10, -3, 4, 7, -6 at an even place, its ends reflected (Formula
/// F-4): 11, 4, 3, 3, -10.
#[test]
fn the_reversible_steps_are_formulae_f5_and_f6() {
    macro_rules! check {
        ($update:ident, $predict:ident) => {
            let mut even = [10, 4, -6];
            $update(&mut even, &[-3, -3, 7], &[-3, 7, 7]);
            assert_eq!(even, [11, 3, -10]);
            let mut odd = [-3, 7];
            $predict(&mut odd, &even[..2], &even[1..]);
            assert_eq!(odd, [4, 3]);
        };
    }
    check!(rev_update_i16, rev_predict_i16);
    check!(rev_update_i32, rev_predict_i32);
}

/// The inverse reversible transform (Formulae G-6 to G-8), where the
/// quotient's floor is not its truncation.
#[test]
fn the_reversible_colour_transform_is_formulae_g6_to_g8() {
    macro_rules! check {
        ($rct:ident) => {
            let (mut y0, mut y1, mut y2) = ([8, -21], [43, -72], [-130, 101]);
            $rct(&mut y0, &mut y1, &mut y2);
            assert_eq!((y0, y1, y2), ([-100, 73], [30, -28], [73, -100]));
        };
    }
    check!(rct_i16);
    check!(rct_i32);
    check!(rct_i64);
}

/// The inverse irreversible transform (Formulae G-12 to G-14) of
/// (100, -20, 30): 142.06, 85.4584 and 64.56; the fixed-point form on the
/// same samples with five fraction bits.
#[test]
fn the_colour_transform_is_formulae_g12_to_g14() {
    let (mut r, mut g, mut b) = ([100.0f32], [-20.0f32], [30.0f32]);
    ict_f32(&mut r, &mut g, &mut b);
    assert!((r[0] - 142.06).abs() < 1e-3, "{}", r[0]);
    assert!((g[0] - 85.4584).abs() < 1e-3, "{}", g[0]);
    assert!((b[0] - 64.56).abs() < 1e-3, "{}", b[0]);
    let (mut r, mut g, mut b) = ([100i16 << 5], [-20i16 << 5], [30i16 << 5]);
    ict_i16(&mut r, &mut g, &mut b);
    let close = |fixed: i16, want: f64| (f64::from(fixed) / 32.0 - want).abs() < 0.05;
    assert!(close(r[0], 142.06), "{}", r[0]);
    assert!(close(g[0], 85.4584), "{}", g[0]);
    assert!(close(b[0], 64.56), "{}", b[0]);
}

fn sums(n: usize) -> impl Strategy<Value = (Vec<i16>, Vec<i16>, Vec<i16>)> {
    // Lines within a component's range of 8-bit samples and the transform's
    // gain, so that nothing saturates.
    let v = || proptest::collection::vec(-5000i16..5000, n);
    (v(), v(), v())
}

/// Lines of any samples 16 bits hold.
fn any_sums(n: usize) -> impl Strategy<Value = (Vec<i16>, Vec<i16>, Vec<i16>)> {
    let v = || proptest::collection::vec(any::<i16>(), n);
    (v(), v(), v())
}

/// A value held to what 16 bits hold.
fn held(v: f32) -> f32 {
    v.clamp(-32768.0, 32767.0)
}

proptest! {
    /// Each 16-bit step is its floating-point step within its rounding,
    /// the odd samples at half their value.
    #[test]
    fn fixed_point_steps_follow_the_floating_point_ones((x, a, b) in sums(64)) {
        type Step = fn(&mut [i16], &[i16], &[i16]);
        let steps: [(Step, f32); 4] = [
            (irr_delta_i16, 2.0 * DELTA),
            (irr_gamma_i16, GAMMA / 2.0),
            (irr_beta_i16, 2.0 * BETA),
            (irr_alpha_i16, ALPHA / 2.0),
        ];
        for (step, c) in steps {
            let mut got = x.clone();
            step(&mut got, &a, &b);
            for i in 0..x.len() {
                let want = f32::from(x[i]) - c * (f32::from(a[i]) + f32::from(b[i]));
                prop_assert!((f32::from(got[i]) - want).abs() <= 1.5, "{} vs {}", got[i], want);
            }
        }
    }

    /// The last step that doubles its samples back leaves what the step
    /// and then the doubling leave, whatever the samples.
    #[test]
    fn the_last_step_doubled_is_the_step_and_the_doubling(
        x in proptest::collection::vec(any::<i16>(), 40),
        a in proptest::collection::vec(any::<i16>(), 40),
        b in proptest::collection::vec(any::<i16>(), 40),
    ) {
        let mut want = x.clone();
        irr_alpha_i16(&mut want, &a, &b);
        double_i16(&mut want);
        let mut got = x.clone();
        irr_alpha_double_i16(&mut got, &a, &b);
        prop_assert_eq!(got, want);
    }

    #[test]
    fn scaling_by_k_squared_follows_the_product(x in proptest::collection::vec(-15000i16..15000, 64)) {
        let f = (K * K) as f32;
        let mut got = x.clone();
        scale_i16(&mut got, f);
        for (g, v) in got.iter().zip(&x) {
            prop_assert!((f32::from(*g) - f32::from(*v) * f).abs() <= 1.0);
        }
    }

    #[test]
    fn the_fixed_point_colour_transform_follows_the_floating_point_one(
        (y, cb, cr) in sums(32).prop_map(|(a, b, c)| {
            let clip = |v: Vec<i16>| v.into_iter().map(|s| s / 3).collect::<Vec<_>>();
            (clip(a), clip(b), clip(c))
        })
    ) {
        let (mut r, mut g, mut b) = (y.clone(), cb.clone(), cr.clone());
        ict_i16(&mut r, &mut g, &mut b);
        let (mut fr, mut fg, mut fb): (Vec<f32>, Vec<f32>, Vec<f32>) = (
            y.iter().map(|&v| f32::from(v)).collect(),
            cb.iter().map(|&v| f32::from(v)).collect(),
            cr.iter().map(|&v| f32::from(v)).collect(),
        );
        ict_f32(&mut fr, &mut fg, &mut fb);
        for i in 0..y.len() {
            prop_assert!((f32::from(r[i]) - fr[i]).abs() <= 1.0);
            prop_assert!((f32::from(g[i]) - fg[i]).abs() <= 1.5);
            prop_assert!((f32::from(b[i]) - fb[i]).abs() <= 1.0);
        }
    }

    /// Past 16 bits a step saturates: it is the floating-point step with
    /// the sum of the two neighbours, and then what the sample becomes,
    /// each held to what 16 bits hold. Wrapping, the sum of two samples
    /// past half the range came back with the other sign.
    #[test]
    fn fixed_point_steps_saturate_where_sixteen_bits_end((x, a, b) in any_sums(64)) {
        type Step = fn(&mut [i16], &[i16], &[i16]);
        let steps: [(Step, f32); 4] = [
            (irr_delta_i16, 2.0 * DELTA),
            (irr_gamma_i16, GAMMA / 2.0),
            (irr_beta_i16, 2.0 * BETA),
            (irr_alpha_i16, ALPHA / 2.0),
        ];
        for (step, c) in steps {
            let mut got = x.clone();
            step(&mut got, &a, &b);
            for i in 0..x.len() {
                let sum = held(f32::from(a[i]) + f32::from(b[i]));
                let want = held(f32::from(x[i]) - c * sum);
                prop_assert!((f32::from(got[i]) - want).abs() <= 1.5, "{} vs {}", got[i], want);
            }
        }
    }

    /// Scaling and doubling saturate too.
    #[test]
    fn scaling_and_doubling_saturate_where_sixteen_bits_end(
        x in proptest::collection::vec(any::<i16>(), 64),
        f in 1.0f32..2.0,
    ) {
        let (mut scaled, mut doubled) = (x.clone(), x.clone());
        scale_i16(&mut scaled, f);
        double_i16(&mut doubled);
        for i in 0..x.len() {
            let want = held(f32::from(x[i]) * f);
            prop_assert!((f32::from(scaled[i]) - want).abs() <= 1.5, "{} vs {}", scaled[i], want);
            let twice = (2 * i32::from(x[i])).clamp(-32768, 32767);
            prop_assert_eq!(i32::from(doubled[i]), twice);
        }
    }

    /// The colour transform saturates: each colour is the floating
    /// point's held to 16 bits, green's two chroma parts first summed and
    /// held to them.
    #[test]
    fn the_fixed_point_colour_transform_saturates_where_sixteen_bits_end(
        (y, cb, cr) in any_sums(32)
    ) {
        let (mut r, mut g, mut b) = (y.clone(), cb.clone(), cr.clone());
        ict_i16(&mut r, &mut g, &mut b);
        for i in 0..y.len() {
            let (l, u, v) = (f32::from(y[i]), f32::from(cb[i]), f32::from(cr[i]));
            let red = held(l + 1.402 * v);
            let green = held(l - held(0.344_136 * u + 0.714_136 * v));
            let blue = held(l + 1.772 * u);
            prop_assert!((f32::from(r[i]) - red).abs() <= 1.0, "{} vs {}", r[i], red);
            prop_assert!((f32::from(g[i]) - green).abs() <= 2.0, "{} vs {}", g[i], green);
            prop_assert!((f32::from(b[i]) - blue).abs() <= 1.0, "{} vs {}", b[i], blue);
        }
    }

    #[test]
    fn interleaving_alternates_the_halves(
        n in 1usize..40,
        lo_first in any::<bool>(),
        seed in any::<i16>(),
    ) {
        let first = n - n / 2;
        let (lo_len, hi_len) = if lo_first { (first, n / 2) } else { (n / 2, first) };
        let lo: Vec<i16> = (0..lo_len as i16).map(|i| seed.wrapping_add(2 * i)).collect();
        let hi: Vec<i16> = (0..hi_len as i16).map(|i| seed.wrapping_add(2 * i + 1)).collect();
        let mut out = vec![0; n];
        interleave(&mut out, &lo, &hi, lo_first);
        for (i, &v) in out.iter().enumerate() {
            let from_lo = (i % 2 == 0) == lo_first;
            let want = if from_lo { lo[i / 2] } else { hi[i / 2] };
            prop_assert_eq!(v, want);
        }
    }
}

#[test]
fn transfers_drop_the_half_bit_or_scale_with_rounding() {
    let mags = [0, 7, NEG | 9, 3 << 20];
    let mut rev = [0i16; 4];
    transfer_rev_i16(&mut rev, &mags, 0.0);
    assert_eq!(rev, [0, 3, -4, i16::MAX]);
    let mut irr = [0i16; 4];
    transfer_irr_i16(&mut irr, &mags, 0.5);
    assert_eq!(irr, [0, 4, -4, i16::MAX]);
    let mut f = [0f32; 4];
    transfer_irr_f32(&mut f, &mags, 0.25);
    assert_eq!(f[2], -2.25);
}

#[test]
fn packing_rounds_level_shifts_and_clamps() {
    // Half a code value rounds to even.
    let a = [0i16, -4096, 4095 * 2, 16, 48, 47];
    let mut out = [0u8; 6];
    pack_fix(&mut out, &[&a], 6);
    assert_eq!(out, [128, 0, 255, 128, 130, 129]);
    let mut out = [0u8; 4];
    let b = [0i16, -200, 200, 5];
    pack_int(&mut out, &[&b], 4);
    assert_eq!(out, [128, 0, 255, 133]);
}

/// Four rows of `width` samples: luma, the two chroma and one channel
/// more.
fn rows<T: std::fmt::Debug>(
    sample: impl Strategy<Value = T>,
    width: usize,
) -> impl Strategy<Value = Vec<Vec<T>>> {
    proptest::collection::vec(proptest::collection::vec(sample, width), 4)
}

/// The pixels `pack` makes of `rows`.
fn packed<T>(rows: &[Vec<T>], pack: fn(&mut [u8], &[&[T]], usize)) -> Vec<u8> {
    let width = rows[0].len();
    let refs: Vec<&[T]> = rows.iter().map(|r| &**r).collect();
    let mut out = vec![0u8; width * rows.len()];
    pack(&mut out, &refs, width);
    out
}

/// `rows` with the first three through `colour` in place.
fn coloured<T: Clone>(rows: &[Vec<T>], colour: fn(&mut [T], &mut [T], &mut [T])) -> Vec<Vec<T>> {
    let mut rows = rows.to_vec();
    let [y, cb, cr, ..] = &mut *rows else {
        panic!("a colour transform joins three rows");
    };
    colour(y, cb, cr);
    rows
}

proptest! {
    /// A line packed through its colour transform is the line the transform
    /// in place and then the packer give, for three channels and for four,
    /// on samples of any value and on samples near the range of a byte,
    /// which the packers do not clamp.
    #[test]
    fn packing_through_a_colour_transform_is_the_transform_then_the_packing(
        channels in 3usize..=4,
        (ints, fixed, floats) in (0usize..40).prop_flat_map(|w| (
            rows(prop_oneof![any::<i16>(), -200i16..200], w),
            rows(prop_oneof![any::<i16>(), -6000i16..6000], w),
            rows(-200.0f32..200.0, w),
        )),
    ) {
        let (ints, fixed, floats) = (&ints[..channels], &fixed[..channels], &floats[..channels]);
        prop_assert_eq!(packed(ints, rct_pack_int), packed(&coloured(ints, rct_i16), pack_int));
        prop_assert_eq!(packed(fixed, ict_pack_fix), packed(&coloured(fixed, ict_i16), pack_fix));
        prop_assert_eq!(packed(floats, ict_pack_f32), packed(&coloured(floats, ict_f32), pack_f32));
    }
}
