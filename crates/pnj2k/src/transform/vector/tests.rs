use super::*;
use proptest::prelude::*;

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

fn floats(n: usize) -> impl Strategy<Value = Vec<f32>> {
    proptest::collection::vec(-5000.0f32..5000.0, n)
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|f| f.to_bits()).collect()
}

proptest! {
    #[test]
    fn steps_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (floats(n), floats(n + 3), floats(n + 1)))
    ) {
        type Step = fn(Level, &mut [f32], &[f32], &[f32]);
        let steps: [(Step, f32); 4] = [
            (delta_f32, DELTA),
            (gamma_f32, GAMMA),
            (beta_f32, BETA),
            (alpha_f32, ALPHA),
        ];
        for (kernel, c) in steps {
            let mut want = x.clone();
            kernels::irr_step_f32(&mut want, &a, &b, c);
            for level in levels() {
                let mut got = x.clone();
                kernel(level, &mut got, &a, &b);
                prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
            }
        }
    }

    #[test]
    fn scaling_matches_its_scalar_form(x in (0usize..70).prop_flat_map(floats), f in 1.0f32..2.0) {
        let mut want = x.clone();
        kernels::scale_f32(&mut want, f);
        for level in levels() {
            let mut got = x.clone();
            scale_f32(level, &mut got, f);
            prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
        }
    }

    #[test]
    fn transfers_match_their_scalar_form(
        mags in proptest::collection::vec(any::<u32>(), 0..70),
        f in 0.0001f32..10.0,
    ) {
        // Tier-1 never gives a zero magnitude a sign.
        let mags: Vec<u32> = mags.into_iter().map(|m| if m & !NEG == 0 { 0 } else { m }).collect();
        let mut want = vec![0.0; mags.len()];
        kernels::transfer_irr_f32(&mut want, &mags, f);
        for level in levels() {
            let mut got = vec![0.0; mags.len()];
            transfer_f32(level, &mut got, &mags, f);
            prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
        }
    }

    #[test]
    fn interleaving_matches_its_scalar_form(n in 1usize..80, lo_first in any::<bool>()) {
        let first = n - n / 2;
        let (lo_len, hi_len) = if lo_first { (first, n / 2) } else { (n / 2, first) };
        let lo: Vec<f32> = (0..lo_len).map(|i| i as f32).collect();
        let hi: Vec<f32> = (0..hi_len).map(|i| -(i as f32) - 0.5).collect();
        let mut want = vec![0.0; n];
        kernels::interleave(&mut want, &lo, &hi, lo_first);
        for level in levels() {
            let mut got = vec![0.0; n];
            interleave_f32(level, &mut got, &lo, &hi, lo_first);
            prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
        }
    }

    #[test]
    fn the_colour_transform_matches_its_scalar_form(
        (y, cb, cr) in (0usize..70).prop_flat_map(|n| (floats(n), floats(n), floats(n)))
    ) {
        let (mut wy, mut wu, mut wv) = (y.clone(), cb.clone(), cr.clone());
        kernels::ict_f32(&mut wy, &mut wu, &mut wv);
        for level in levels() {
            let (mut gy, mut gu, mut gv) = (y.clone(), cb.clone(), cr.clone());
            ict_f32(level, &mut gy, &mut gu, &mut gv);
            prop_assert_eq!(bits(&gy), bits(&wy), "{:?}", level);
            prop_assert_eq!(bits(&gu), bits(&wu), "{:?}", level);
            prop_assert_eq!(bits(&gv), bits(&wv), "{:?}", level);
        }
    }

    #[test]
    fn packing_matches_its_scalar_form(
        channels in 1usize..=4,
        width in 0usize..70,
        seed in proptest::collection::vec(-300.0f32..300.0, 280),
    ) {
        let rows: Vec<Vec<f32>> = (0..channels)
            .map(|c| {
                (0..width)
                    .map(|x| seed[(c * 70 + x) % seed.len()] + 0.5 * (x % 3) as f32)
                    .collect()
            })
            .collect();
        let refs: Vec<&[f32]> = rows.iter().map(|r| &**r).collect();
        let mut want = vec![0u8; width * channels];
        kernels::pack_f32(&mut want, &refs, width);
        for level in levels() {
            let mut got = vec![0u8; width * channels];
            pack_f32(level, &mut got, &refs, width);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }
}

/// Samples no component gives but a kernel must still pack as its scalar
/// form does: infinities clamp to the range's ends, a NaN becomes 0, and
/// neither reaches the pixel's other channels.
#[test]
fn packing_what_is_not_a_sample_matches_its_scalar_form() {
    let odd = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.0e38, -3.0e38];
    for channels in 1..=4 {
        for at in 0..channels {
            let rows: Vec<Vec<f32>> = (0..channels)
                .map(|c| {
                    (0..40)
                        .map(|x| {
                            if c == at {
                                odd[x % odd.len()]
                            } else {
                                (c * 50 + x) as f32 - 128.0
                            }
                        })
                        .collect()
                })
                .collect();
            let refs: Vec<&[f32]> = rows.iter().map(|r| &**r).collect();
            let mut want = vec![0u8; 40 * channels];
            kernels::pack_f32(&mut want, &refs, 40);
            for level in levels() {
                let mut got = vec![0u8; 40 * channels];
                pack_f32(level, &mut got, &refs, 40);
                assert_eq!(got, want, "{channels} channels, odd in {at}, {level:?}");
            }
            if channels < 3 {
                continue;
            }
            kernels::ict_pack_f32(&mut want, &refs, 40);
            for level in levels() {
                let mut got = vec![0u8; 40 * channels];
                ict_pack_f32(level, &mut got, &refs, 40);
                assert_eq!(got, want, "{channels} coloured, odd in {at}, {level:?}");
            }
        }
    }
}

/// The inverse reversible transform (Formulae G-6 to G-8) at every level,
/// on rows long enough for its vectors and their remainder; the quotient's
/// floor is not its truncation.
#[test]
fn the_reversible_colour_transform_is_formulae_g6_to_g8() {
    let triples = [
        ([8i16, 43, -130], [-100i16, 30, 73]),
        ([-21, -72, 101], [73, -28, -100]),
    ];
    let row = |c: usize, out: bool| -> Vec<i16> {
        (0..37)
            .map(|i| {
                let (from, to) = triples[i % 2];
                if out { to[c] } else { from[c] }
            })
            .collect()
    };
    for level in levels() {
        let (mut y0, mut y1, mut y2) = (row(0, false), row(1, false), row(2, false));
        rct_i16(level, &mut y0, &mut y1, &mut y2);
        assert_eq!(
            (y0, y1, y2),
            (row(0, true), row(1, true), row(2, true)),
            "{level:?}"
        );
    }
}

/// The inverse irreversible transform (Formulae G-12 to G-14) of
/// (100, -20, 30) at every level: 142.06, 85.4584 and 64.56; the
/// fixed-point form on the same samples with five fraction bits.
#[test]
fn the_colour_transform_is_formulae_g12_to_g14() {
    let want = [142.06, 85.4584, 64.56];
    for level in levels() {
        let (mut r, mut g, mut b) = (vec![100.0f32; 37], vec![-20.0f32; 37], vec![30.0f32; 37]);
        ict_f32(level, &mut r, &mut g, &mut b);
        for (row, want) in [r, g, b].iter().zip(want) {
            assert!(
                row.iter().all(|v| (f64::from(*v) - want).abs() < 1e-3),
                "{level:?}: {row:?}"
            );
        }
        let (mut r, mut g, mut b) = (
            vec![100i16 << 5; 37],
            vec![-20i16 << 5; 37],
            vec![30i16 << 5; 37],
        );
        ict_i16(level, &mut r, &mut g, &mut b);
        for (row, want) in [r, g, b].iter().zip(want) {
            assert!(
                row.iter()
                    .all(|v| (f64::from(*v) / 32.0 - want).abs() < 0.05),
                "{level:?}: {row:?}"
            );
        }
    }
}

/// The two steps of 1D_FILTR5-3R (Formulae F-5 and F-6) at every level, on
/// the interleaved line 10, -3, 4, 7, -6 at an even place, repeated.
#[test]
fn the_reversible_steps_are_formulae_f5_and_f6() {
    let rep = |v: [i16; 3]| -> Vec<i16> { v.iter().cycle().take(36).copied().collect() };
    for level in levels() {
        let mut even = rep([10, 4, -6]);
        rev_update_i16(level, &mut even, &rep([-3, -3, 7]), &rep([-3, 7, 7]));
        assert_eq!(even, rep([11, 3, -10]), "{level:?}");
        let mut odd = rep([-3, 7, -3]);
        rev_predict_i16(level, &mut odd, &rep([11, 3, 11]), &rep([3, -10, 3]));
        assert_eq!(odd, rep([4, 3, 4]), "{level:?}");
    }
}

fn shorts(n: usize) -> impl Strategy<Value = Vec<i16>> {
    proptest::collection::vec(any::<i16>(), n)
}

proptest! {
    #[test]
    fn reversible_steps_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (shorts(n), shorts(n + 2), shorts(n + 1)))
    ) {
        type Step = fn(Level, &mut [i16], &[i16], &[i16]);
        type Scalar = fn(&mut [i16], &[i16], &[i16]);
        let steps: [(Step, Scalar); 2] = [
            (rev_update_i16, kernels::rev_update_i16),
            (rev_predict_i16, kernels::rev_predict_i16),
        ];
        for (kernel, scalar) in steps {
            let mut want = x.clone();
            scalar(&mut want, &a, &b);
            for level in levels() {
                let mut got = x.clone();
                kernel(level, &mut got, &a, &b);
                prop_assert_eq!(&got, &want, "{:?}", level);
            }
        }
    }

    #[test]
    fn short_interleaving_matches_its_scalar_form(n in 1usize..80, lo_first in any::<bool>()) {
        let first = n - n / 2;
        let (lo_len, hi_len) = if lo_first { (first, n / 2) } else { (n / 2, first) };
        let lo: Vec<i16> = (0..lo_len as i16).collect();
        let hi: Vec<i16> = (0..hi_len as i16).map(|i| -i - 1000).collect();
        let mut want = vec![0; n];
        kernels::interleave(&mut want, &lo, &hi, lo_first);
        for level in levels() {
            let mut got = vec![0; n];
            interleave_i16(level, &mut got, &lo, &hi, lo_first);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    #[test]
    fn the_reversible_colour_transform_matches_its_scalar_form(
        (y, cb, cr) in (0usize..70).prop_flat_map(|n| (shorts(n), shorts(n), shorts(n)))
    ) {
        let (mut wy, mut wu, mut wv) = (y.clone(), cb.clone(), cr.clone());
        kernels::rct_i16(&mut wy, &mut wu, &mut wv);
        for level in levels() {
            let (mut gy, mut gu, mut gv) = (y.clone(), cb.clone(), cr.clone());
            rct_i16(level, &mut gy, &mut gu, &mut gv);
            prop_assert_eq!((&gy, &gu, &gv), (&wy, &wu, &wv), "{:?}", level);
        }
    }

    #[test]
    fn short_packing_matches_its_scalar_form(
        channels in 1usize..=4,
        width in 0usize..70,
        seed in proptest::collection::vec(any::<i16>(), 280),
    ) {
        let rows: Vec<Vec<i16>> = (0..channels)
            .map(|c| (0..width).map(|x| seed[(c * 70 + x) % seed.len()]).collect())
            .collect();
        let refs: Vec<&[i16]> = rows.iter().map(|r| &**r).collect();
        let mut want = vec![0u8; width * channels];
        kernels::pack_int(&mut want, &refs, width);
        for level in levels() {
            let mut got = vec![0u8; width * channels];
            pack_i16(level, &mut got, &refs, width);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }
}

/// Samples around the range of a byte, each channel's its own, so that a
/// channel in another's byte of the pixel shows: 16-bit integers level
/// shifted and clamped, and fixed point rounded half to even as well.
#[test]
fn short_packing_keeps_each_channel_in_its_byte() {
    const WIDTH: usize = 40;
    let whole = |c: usize, x: usize| ((x * 7 + c * 61) % 300) as i16 - 150;
    for channels in 1..=4usize {
        let ints: Vec<Vec<i16>> = (0..channels)
            .map(|c| (0..WIDTH).map(|x| whole(c, x)).collect())
            .collect();
        let fixed: Vec<Vec<i16>> = (0..channels)
            .map(|c| {
                (0..WIDTH)
                    .map(|x| (whole(c, x) << (kernels::FIX - 8)) + ((x * 11 + c) % 32) as i16)
                    .collect()
            })
            .collect();

        let refs: Vec<&[i16]> = ints.iter().map(|r| &**r).collect();
        let mut want = vec![0u8; WIDTH * channels];
        kernels::pack_int(&mut want, &refs, WIDTH);
        for (x, px) in want.chunks_exact(channels).enumerate() {
            for (c, &byte) in px.iter().enumerate() {
                assert_eq!(i32::from(byte), (i32::from(ints[c][x]) + 128).clamp(0, 255));
            }
        }
        for level in levels() {
            let mut got = vec![0u8; WIDTH * channels];
            pack_i16(level, &mut got, &refs, WIDTH);
            assert_eq!(got, want, "{channels} channels, {level:?}");
        }

        let refs: Vec<&[i16]> = fixed.iter().map(|r| &**r).collect();
        let mut want = vec![0u8; WIDTH * channels];
        kernels::pack_fix(&mut want, &refs, WIDTH);
        for (x, px) in want.chunks_exact(channels).enumerate() {
            for (c, &byte) in px.iter().enumerate() {
                assert_eq!(byte, kernels::fix_to_u8(fixed[c][x]));
            }
        }
        for level in levels() {
            let mut got = vec![0u8; WIDTH * channels];
            pack_fix(level, &mut got, &refs, WIDTH);
            assert_eq!(got, want, "{channels} channels, fixed point, {level:?}");
        }
    }
}

/// Both forms of the vectors' rounding high multiply against the scalar
/// one, every lane of them.
fn check_mulhrs<S: Simd>(simd: S, v: &[i16; N], q: i16) -> Result<(), TestCaseError> {
    let want = v.map(|a| kernels::mulhrs(a, q));
    let lanes = i16x16::from_slice(simd, v);
    let mut got = [0i16; N];
    mulhrs_wide(simd, lanes, q).store_slice(&mut got);
    prop_assert_eq!(got, want, "widened, by {}", q);
    if cfg!(target_endian = "little") {
        mulhrs_pairs(simd, lanes, q).store_slice(&mut got);
        prop_assert_eq!(got, want, "by pairs, by {}", q);
    }
    Ok(())
}

proptest! {
    #[test]
    fn rounding_high_multiplies_match_their_scalar_form(
        v in proptest::array::uniform16(prop_oneof![8 => any::<i16>(), 1 => Just(i16::MIN), 1 => Just(i16::MAX)]),
        q in prop_oneof![8 => any::<i16>(), 1 => Just(i16::MIN), 1 => Just(i16::MAX)],
    ) {
        for level in levels() {
            dispatch!(level, simd => check_mulhrs(simd, &v, q))?;
        }
    }

    #[test]
    fn fixed_point_steps_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (shorts(n), shorts(n + 2), shorts(n + 1)))
    ) {
        type Step = fn(Level, &mut [i16], &[i16], &[i16]);
        type Scalar = fn(&mut [i16], &[i16], &[i16]);
        let steps: [(Step, Scalar); 4] = [
            (delta_i16, kernels::irr_delta_i16),
            (gamma_i16, kernels::irr_gamma_i16),
            (beta_i16, kernels::irr_beta_i16),
            (alpha_i16, kernels::irr_alpha_i16),
        ];
        for (kernel, scalar) in steps {
            let mut want = x.clone();
            scalar(&mut want, &a, &b);
            for level in levels() {
                let mut got = x.clone();
                kernel(level, &mut got, &a, &b);
                prop_assert_eq!(&got, &want, "{:?}", level);
            }
        }
    }

    #[test]
    fn fixed_point_scaling_and_doubling_match_their_scalar_form(
        x in (0usize..70).prop_flat_map(shorts),
        f in 1.0f32..2.0,
    ) {
        let (mut scaled, mut doubled) = (x.clone(), x.clone());
        kernels::scale_i16(&mut scaled, f);
        kernels::double_i16(&mut doubled);
        for level in levels() {
            let mut got = x.clone();
            scale_i16(level, &mut got, f);
            prop_assert_eq!(&got, &scaled, "{:?}", level);
            let mut got = x.clone();
            double_i16(level, &mut got);
            prop_assert_eq!(&got, &doubled, "{:?}", level);
        }
    }

    #[test]
    fn fixed_point_transfers_match_their_scalar_form(
        mags in proptest::collection::vec(any::<u32>(), 0..70),
        f in prop_oneof![0.0f32..0.01, 0.01f32..4.0],
    ) {
        let mut want = vec![0i16; mags.len()];
        kernels::transfer_irr_i16(&mut want, &mags, f);
        for level in levels() {
            let mut got = vec![0i16; mags.len()];
            transfer_i16(level, &mut got, &mags, f);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    #[test]
    fn the_fixed_point_colour_transform_matches_its_scalar_form(
        (y, cb, cr) in (0usize..70).prop_flat_map(|n| (shorts(n), shorts(n), shorts(n)))
    ) {
        let (mut wy, mut wu, mut wv) = (y.clone(), cb.clone(), cr.clone());
        kernels::ict_i16(&mut wy, &mut wu, &mut wv);
        for level in levels() {
            let (mut gy, mut gu, mut gv) = (y.clone(), cb.clone(), cr.clone());
            ict_i16(level, &mut gy, &mut gu, &mut gv);
            prop_assert_eq!((&gy, &gu, &gv), (&wy, &wu, &wv), "{:?}", level);
        }
    }

    #[test]
    fn fixed_point_packing_matches_its_scalar_form(
        channels in 1usize..=4,
        width in 0usize..70,
        seed in proptest::collection::vec(any::<i16>(), 280),
    ) {
        let rows: Vec<Vec<i16>> = (0..channels)
            .map(|c| (0..width).map(|x| seed[(c * 70 + x) % seed.len()]).collect())
            .collect();
        let refs: Vec<&[i16]> = rows.iter().map(|r| &**r).collect();
        let mut want = vec![0u8; width * channels];
        kernels::pack_fix(&mut want, &refs, width);
        for level in levels() {
            let mut got = vec![0u8; width * channels];
            pack_fix(level, &mut got, &refs, width);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }
}

/// Four rows of `width` samples: luma, the two chroma and one channel
/// more.
fn rows<T: std::fmt::Debug>(
    sample: impl Strategy<Value = T>,
    width: usize,
) -> impl Strategy<Value = Vec<Vec<T>>> {
    proptest::collection::vec(proptest::collection::vec(sample, width), 4)
}

/// Holds a packer through a colour transform, at every level, to its
/// scalar form's pixels of `rows`.
fn check_coloured<T>(
    rows: &[Vec<T>],
    kernel: fn(Level, &mut [u8], &[&[T]], usize),
    scalar: fn(&mut [u8], &[&[T]], usize),
) -> Result<(), TestCaseError> {
    let width = rows[0].len();
    let refs: Vec<&[T]> = rows.iter().map(|r| &**r).collect();
    let mut want = vec![0u8; width * rows.len()];
    scalar(&mut want, &refs, width);
    for level in levels() {
        let mut got = vec![0u8; width * rows.len()];
        kernel(level, &mut got, &refs, width);
        prop_assert_eq!(&got, &want, "{:?}", level);
    }
    Ok(())
}

proptest! {
    /// Three channels and four, on samples of any value and on samples
    /// near the range of a byte, which the packers do not clamp.
    #[test]
    fn packing_through_a_colour_transform_matches_its_scalar_form(
        channels in 3usize..=4,
        (ints, fixed, floats) in (0usize..70).prop_flat_map(|w| (
            rows(prop_oneof![any::<i16>(), -200i16..200], w),
            rows(prop_oneof![any::<i16>(), -6000i16..6000], w),
            rows(-200.0f32..200.0, w),
        )),
    ) {
        check_coloured(&ints[..channels], rct_pack_i16, kernels::rct_pack_int)?;
        check_coloured(&fixed[..channels], ict_pack_fix, kernels::ict_pack_fix)?;
        check_coloured(&floats[..channels], ict_pack_f32, kernels::ict_pack_f32)?;
    }
}
