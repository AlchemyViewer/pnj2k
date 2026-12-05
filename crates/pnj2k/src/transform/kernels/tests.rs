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
    // Each within a step of Q15, and all but two the nearest.
    let near = |q: i16, f: f64| (f64::from(q) - f * 32768.0).abs();
    assert!(close(Q_DELTA, 1.0, 2.0 * f64::from(DELTA)));
    assert!(close(Q_GAMMA, 1.0, f64::from(GAMMA) / 2.0));
    assert!(close(Q_BETA, 8.0, -2.0 * f64::from(BETA)));
    assert!(near(Q_ALPHA, -f64::from(ALPHA) / 2.0) < 1.0);
    assert!(near(Q_BETA, -16.0 * f64::from(BETA)) < 1.5);
    assert!(close(Q_DELTA_WHOLE, 1.0, f64::from(DELTA)));
    assert!(close(Q_GAMMA_WHOLE, 1.0, f64::from(GAMMA)));
    assert!(close(Q_BETA_WHOLE, 8.0, -f64::from(BETA)));
    assert!(close(Q_ALPHA_WHOLE, 1.0, -f64::from(ALPHA) - 1.0));
}

/// The colour transform's factors in Q15 are the nearest to the `f64`
/// ones (Formulae G-12 to G-14), and in `f32` the nearest to red's and
/// blue's digits and to green's to six decimals, which lie within 3e-7 of
/// the `f64` ones.
#[test]
fn the_colour_transforms_factors_are_formulae_g12_to_g14s() {
    assert_eq!(Q_CR_R, q15(ICT_CR_R - 1.0));
    assert_eq!(Q_CB_B, q15(ICT_CB_B - 1.0));
    assert_eq!(Q_CB_G, q15(ICT_CB_G));
    assert_eq!(Q_CR_G, q15(ICT_CR_G));
    assert!((f64::from(CB_G) - ICT_CB_G).abs() < 3e-7);
    assert!((f64::from(CR_G) - ICT_CR_G).abs() < 3e-7);
    for (single, digits) in [
        (CR_R, 1.402f32),
        (CB_G, 0.344_136),
        (CR_G, 0.714_136),
        (CB_B, 1.772),
    ] {
        assert_eq!(single.to_bits(), digits.to_bits(), "{digits}");
    }
}

/// A flat area comes through a direction's steps at 1 / K times its value
/// (it enters at K times it): at 1 - 4 beta gamma times it in the even
/// samples, and at 2 alpha times that less 2 gamma in the odd ones. The
/// factors as 16 bits hold them keep both within 2 parts in 100,000, and
/// with the scaling between levels every sample of a level within one.
#[test]
fn the_q15_factors_keep_a_flat_areas_value() {
    let q = |v: i16| f64::from(v) / 32768.0;
    let gains = |gamma: f64, beta: f64, alpha: f64| {
        let even = 1.0 - 4.0 * beta * gamma;
        [even * K, (2.0 * alpha * even - 2.0 * gamma) * K]
    };
    let across = gains(2.0 * q(Q_GAMMA), q(Q_BETA) / 16.0, 2.0 * q(Q_ALPHA));
    let down = gains(
        q(Q_GAMMA_WHOLE),
        q(Q_BETA_WHOLE) / 8.0,
        1.0 + q(Q_ALPHA_WHOLE),
    );
    let between = (1.0 + q(q15(K * K - 1.0))) / (K * K);
    for h in across {
        assert!((h - 1.0).abs() < 2e-5, "across {h}");
        for v in down {
            assert!((v - 1.0).abs() < 2e-5, "down {v}");
            assert!((h * v * between - 1.0).abs() < 1e-5, "{}", h * v * between);
        }
    }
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

fn clamp16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

proptest! {
    /// A 16-bit 5/3 step gives what Formulae F-5 and F-6 give in wider
    /// integers, saturated at the ends of 16 bits: any samples, those that
    /// no image gives included, whose sums pass 16 bits.
    #[test]
    fn the_16_bit_reversible_steps_saturate(x in any::<i16>(), a in any::<i16>(), b in any::<i16>()) {
        let (wx, wa, wb) = (i32::from(x), i32::from(a), i32::from(b));
        let mut even = [x];
        rev_update_i16(&mut even, &[a], &[b]);
        prop_assert_eq!(even[0], clamp16(wx - (wa + wb + 2).div_euclid(4)));
        let mut odd = [x];
        rev_predict_i16(&mut odd, &[a], &[b]);
        prop_assert_eq!(odd[0], clamp16(wx + (wa + wb).div_euclid(2)));
        prop_assert_eq!(i32::from(half_sum(a, b)), (wa + wb).div_euclid(2));
    }

    /// The 16-bit reversible colour transform gives Formulae G-6 to G-8 in
    /// wider integers wherever their results fit 16 bits, and otherwise
    /// green saturated, and red and blue from it saturated.
    #[test]
    fn the_16_bit_reversible_colour_transform_saturates(
        l in any::<i16>(),
        u in any::<i16>(),
        v in any::<i16>(),
    ) {
        let (wl, wu, wv) = (i32::from(l), i32::from(u), i32::from(v));
        let g = wl - (wu + wv).div_euclid(4);
        let exact = [wv + g, g, wu + g];
        let got = rct_pixel_i16(l, u, v);
        if exact.iter().all(|&s| s == i32::from(clamp16(s))) {
            prop_assert_eq!(got.map(i32::from), exact);
        }
        let g = clamp16(g);
        let want = [clamp16(wv + i32::from(g)), g, clamp16(wu + i32::from(g))];
        prop_assert_eq!(got, want);
        let (mut y0, mut y1, mut y2) = ([l], [u], [v]);
        rct_i16(&mut y0, &mut y1, &mut y2);
        prop_assert_eq!([y0[0], y1[0], y2[0]], want);
    }
}

/// The inverse irreversible transform (Formulae G-12 to G-14) of
/// (100, -20, 30): red 142.06 and blue 64.56, and green the luma their
/// weights leave (Formula G-9), 85.4586371, in `f64` as tiles decoded
/// whole take it and in `f32`; the fixed-point form on the same samples
/// with five fraction bits.
#[test]
fn the_colour_transform_is_formulae_g12_to_g14() {
    let green: f64 = (100.0 - 0.299 * 142.06 - 0.114 * 64.56) / 0.587;
    assert!((green - 85.458_637_1).abs() < 1e-7, "{green}");
    let [r, g, b] = ict_pixel_f64(100.0, -20.0, 30.0);
    assert!((r - 142.06).abs() < 1e-12, "{r}");
    assert!((g - green).abs() < 1e-12, "{g}");
    assert!((b - 64.56).abs() < 1e-12, "{b}");
    let (mut r, mut g, mut b) = ([100.0f32], [-20.0f32], [30.0f32]);
    ict_f32(&mut r, &mut g, &mut b);
    assert!((r[0] - 142.06).abs() < 1e-3, "{}", r[0]);
    assert!((f64::from(g[0]) - green).abs() < 1e-3, "{}", g[0]);
    assert!((b[0] - 64.56).abs() < 1e-3, "{}", b[0]);
    let (mut r, mut g, mut b) = ([100i16 << 5], [-20i16 << 5], [30i16 << 5]);
    ict_i16(&mut r, &mut g, &mut b);
    let close = |fixed: i16, want: f64| (f64::from(fixed) / 32.0 - want).abs() < 0.05;
    assert!(close(r[0], 142.06), "{}", r[0]);
    assert!(close(g[0], green), "{}", g[0]);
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

type Step = fn(&mut [i16], &[i16], &[i16]);

/// The 9/7's steps in 16 bits, each with the factor it takes its
/// neighbours' sum by, and whether it is the third: those across a line,
/// its odd samples at half their value, and those down the columns.
const FIXED_STEPS: [(Step, f32, bool); 8] = [
    (irr_delta_i16, 2.0 * DELTA, false),
    (irr_gamma_i16, GAMMA / 2.0, false),
    (irr_beta_i16, 2.0 * BETA, true),
    (irr_alpha_i16, ALPHA / 2.0, false),
    (irr_delta_whole_i16, DELTA, false),
    (irr_gamma_whole_i16, GAMMA, false),
    (irr_beta_whole_i16, BETA, true),
    (irr_alpha_whole_i16, ALPHA, false),
];

proptest! {
    /// Each 16-bit step is its floating-point step within its rounding:
    /// across a line with the odd samples at half their value, and down
    /// the columns with every sample at its own.
    #[test]
    fn fixed_point_steps_follow_the_floating_point_ones((x, a, b) in sums(64)) {
        for (step, c, _) in FIXED_STEPS {
            let mut got = x.clone();
            step(&mut got, &a, &b);
            for i in 0..x.len() {
                let want = f32::from(x[i]) - c * (f32::from(a[i]) + f32::from(b[i]));
                prop_assert!((f32::from(got[i]) - want).abs() <= 1.5, "{} vs {}", got[i], want);
            }
        }
    }

    /// The third step rounds its term to the nearest sample, and a term
    /// halfway between two up for an odd sample and down for an even one:
    /// over samples of both kinds the step adds nothing but its term.
    #[test]
    fn the_third_step_rounds_halves_either_way(k in -400i16..400, x in -2000i16..2000) {
        // Two neighbours whose products sum to a term of 8k + 4, halfway:
        // 16 times the neighbour is a product of 16 * Q / 32768, exactly.
        for (step, q) in [
            (irr_beta_i16 as Step, Q_BETA),
            (irr_beta_whole_i16 as Step, Q_BETA_WHOLE),
        ] {
            let halfway = (-3000i16..3000).find(|&a| {
                let term = i32::from(mulhrs(a, q)) + i32::from(mulhrs(a + 1, q));
                term == 8 * i32::from(k) + 4
            });
            let Some(a) = halfway else { continue };
            let (mut even, mut odd) = ([2 * x], [2 * x + 1]);
            step(&mut even, &[a], &[a + 1]);
            step(&mut odd, &[a], &[a + 1]);
            prop_assert_eq!(even[0], 2 * x + k);
            prop_assert_eq!(odd[0], 2 * x + 1 + k + 1);
        }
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
    /// past half the range came back with the other sign. The third step
    /// sums no neighbours: its term, at 8 times its value, is what is held.
    #[test]
    fn fixed_point_steps_saturate_where_sixteen_bits_end((x, a, b) in any_sums(64)) {
        for (step, c, third) in FIXED_STEPS {
            let mut got = x.clone();
            step(&mut got, &a, &b);
            for i in 0..x.len() {
                let sum = f32::from(a[i]) + f32::from(b[i]);
                let term = if third { held(8.0 * c * sum) / 8.0 } else { c * held(sum) };
                let want = held(f32::from(x[i]) - term);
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
