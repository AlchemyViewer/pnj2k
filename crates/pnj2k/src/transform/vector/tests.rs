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
    /// A line of 32-bit samples goes into 16-bit pixels' samples as each
    /// sample, clamped and shifted into a plane's range, goes through
    /// [`Scale16::apply`]: components of 1 to 16 bits, signed and not,
    /// samples within and far past the range, lines of any length.
    #[test]
    fn lines_scaled_to_16_bits_match_their_scalar_form(
        line in (0usize..100).prop_flat_map(|n| proptest::collection::vec(any::<i32>(), n)),
        precision in 1u8..=16,
        signed: bool,
        shifted: bool,
        narrow in 0u32..31,
    ) {
        use crate::output::Scale16;
        let line: Vec<i32> = line.iter().map(|&v| v >> narrow).collect();
        let p = u32::from(precision);
        let (lo, hi) = if signed {
            (-(1i32 << (p - 1)), (1i32 << (p - 1)) - 1)
        } else {
            (0, (1i32 << p) - 1)
        };
        // The 5/3's lines, before the level shift; or a plane's.
        let dc = if signed || !shifted { 0 } else { 1i32 << (p - 1) };
        let clamp = (lo - dc, hi - dc, dc);
        let scale = Scale16::of(precision, signed).unwrap();
        let want: Vec<u16> = line
            .iter()
            .map(|&v| scale.apply(v.clamp(clamp.0, clamp.1) + clamp.2))
            .collect();
        for level in levels() {
            let mut got = vec![0u16; line.len()];
            rev32::scale16_line(level, &mut got, &line, clamp, scale);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    /// Three lines of 32-bit samples go into 16-bit pixels of three
    /// channels as each line goes into its channel alone: each sample,
    /// clamped and shifted into a plane's range, through
    /// [`Scale16::apply`] ([`rev32::scale16_line`]'s scalar form):
    /// components of 1 to 16 bits, signed and not, samples within and far
    /// past the range, lines of any length.
    #[test]
    fn three_lines_scaled_to_16_bit_pixels_match_each_alone(
        lines in (0usize..140).prop_flat_map(|n| {
            proptest::array::uniform3(proptest::collection::vec(any::<i32>(), n))
        }),
        precision in 1u8..=16,
        signed: bool,
        shifted: bool,
        narrow in 0u32..31,
    ) {
        use crate::output::Scale16;
        let lines = lines.map(|l| l.iter().map(|&v| v >> narrow).collect::<Vec<i32>>());
        let n = lines[0].len();
        let p = u32::from(precision);
        let (lo, hi) = if signed {
            (-(1i32 << (p - 1)), (1i32 << (p - 1)) - 1)
        } else {
            (0, (1i32 << p) - 1)
        };
        let dc = if signed || !shifted { 0 } else { 1i32 << (p - 1) };
        let clamp = (lo - dc, hi - dc, dc);
        let scale = Scale16::of(precision, signed).unwrap();
        let mut want = vec![0u16; 3 * n];
        for (c, line) in lines.iter().enumerate() {
            for (x, &v) in line.iter().enumerate() {
                want[3 * x + c] = scale.apply(v.clamp(clamp.0, clamp.1) + clamp.2);
            }
        }
        for level in levels() {
            let mut got = vec![0u16; 3 * n];
            let three = [&*lines[0], &*lines[1], &*lines[2]];
            packs::scale16_rgb(level, &mut got, three, clamp, scale);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    /// The 5/3's steps in 32 bits wrap as the scalar kernels do, on lines
    /// of any length and samples of any size.
    #[test]
    fn steps_in_32_bits_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (ints(n), ints(n + 2), ints(n + 1)))
    ) {
        type Step = fn(Level, &mut [i32], &[i32], &[i32]);
        type Scalar = fn(&mut [i32], &[i32], &[i32]);
        let steps: [(Step, Scalar); 2] = [
            (rev32::rev_update_i32, kernels::rev_update_i32),
            (rev32::rev_predict_i32, kernels::rev_predict_i32),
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

    /// A line of the 5/3 in 32 bits synthesised under one dispatch is the
    /// steps and the interleaving of the scalar kernels: any steps, either
    /// half first, reflections at both ends as the plan lays them.
    #[test]
    fn lines_in_32_bits_match_their_scalar_form(
        (plan, n) in plans(),
        lo in ints(HALF),
        hi in ints(HALF),
    ) {
        let (mut wl, mut wh, mut want) = (lo.clone(), hi.clone(), vec![0i32; n]);
        kernels::across(
            &mut wl,
            &mut wh,
            &mut want,
            &plan,
            2,
            |s, x, a, b| match s {
                0 => kernels::rev_update_i32(x, a, b),
                _ => kernels::rev_predict_i32(x, a, b),
            },
            |_| {},
            kernels::interleave,
        );
        for level in levels() {
            let (mut gl, mut gh, mut got) = (lo.clone(), hi.clone(), vec![0i32; n]);
            rev32::across_rev_i32(level, &mut gl, &mut gh, &mut got, &plan);
            prop_assert_eq!((&got, &gl, &gh), (&want, &wl, &wh), "{:?}", level);
        }
    }

    /// A level's lines of the 5/3 in 32 bits held whole, synthesised at
    /// once, are those of the scalar kernels run the same way: across, of
    /// several lines a stride apart, and down, of the even and odd lines.
    #[test]
    fn levels_in_32_bits_match_their_scalar_form(
        (plan, n) in plans(),
        lines in 1usize..5,
        slack in 0usize..20,
        evens in 1usize..6,
        odds in 1usize..6,
        even_first: bool,
        seed in ints(900),
    ) {
        let stride = HALF + slack;
        let (mut wl, mut wh) = (seed[..lines * stride].to_vec(), seed[400..400 + lines * stride].to_vec());
        let (gl0, gh0) = (wl.clone(), wh.clone());
        let mut want = vec![0i32; lines * n.max(1)];
        kernels::across_tight(
            &mut wl,
            &mut wh,
            stride,
            &mut want,
            n.max(1),
            &plan,
            2,
            |s, x, a, b| match s {
                0 => kernels::rev_update_i32(x, a, b),
                _ => kernels::rev_predict_i32(x, a, b),
            },
            |_| {},
            |out, lo, hi, (l, h), first| {
                kernels::interleave(&mut out[..l + h], &lo[..l], &hi[..h], first);
            },
        );
        let w = n.max(1);
        let (even0, odd0) = (seed[..evens * w].to_vec(), seed[50..50 + odds * w].to_vec());
        let (mut we, mut wo) = (even0.clone(), odd0.clone());
        kernels::lift_lines(&mut we, &mut wo, w, even_first, 2, |s, x, a, b| match s {
            0 => kernels::rev_update_i32(x, a, b),
            _ => kernels::rev_predict_i32(x, a, b),
        });
        for level in levels() {
            let (mut gl, mut gh) = (gl0.clone(), gh0.clone());
            let mut got = vec![0i32; lines * w];
            rev32::across_rev_i32_tight(level, &mut gl, &mut gh, stride, &mut got, w, &plan);
            prop_assert_eq!(&got, &want, "{:?}", level);
            let (mut ge, mut go) = (even0.clone(), odd0.clone());
            rev32::lift_rev_i32(level, &mut ge, &mut go, w, even_first);
            prop_assert_eq!((&ge, &go), (&we, &wo), "{:?}", level);
        }
    }

    /// The 5/3's transfer in 32 bits of a block's rows is the scalar
    /// transfer of each, and the samples between the rows are left as they
    /// were; the colour transform on 32-bit rows is the scalar one.
    #[test]
    fn transfer_and_colour_in_32_bits_match_their_scalar_form(
        width in 1usize..70,
        rows in 1usize..6,
        gap in 0usize..7,
        seed in proptest::collection::vec(any::<u32>(), 350),
        (y, u, v) in (0usize..70).prop_flat_map(|n| (ints(n), ints(n), ints(n))),
    ) {
        let stride = width + gap;
        let mags: Vec<u32> = (0..width * rows).map(|i| seed[i % seed.len()]).collect();
        let len = (rows - 1) * stride + width;
        let mut want = vec![7i32; len];
        for (r, m) in mags.chunks_exact(width).enumerate() {
            kernels::transfer_rev_i32(&mut want[r * stride..r * stride + width], m, 0.0);
        }
        let (mut wy, mut wu, mut wv) = (y.clone(), u.clone(), v.clone());
        kernels::rct_i32(&mut wy, &mut wu, &mut wv);
        for level in levels() {
            let mut got = vec![7i32; len];
            rev32::transfer_rev_i32(level, &mut got, stride, &mags, width, 0.0);
            prop_assert_eq!(&got, &want, "{:?}", level);
            let (mut gy, mut gu, mut gv) = (y.clone(), u.clone(), v.clone());
            rev32::rct_i32(level, &mut gy, &mut gu, &mut gv);
            prop_assert_eq!((&gy, &gu, &gv), (&wy, &wu, &wv), "{:?}", level);
        }
    }
}

/// Samples of the 5/3 in 32 bits: mostly of a deep image's size, some of
/// any, so that sums wrap.
fn ints(n: usize) -> impl Strategy<Value = Vec<i32>> {
    proptest::collection::vec(
        prop_oneof![6 => -70_000i32..70_000, 2 => any::<i32>(), 1 => Just(i32::MIN), 1 => Just(i32::MAX)],
        n,
    )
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
            transfer_f32(level, &mut got, mags.len(), &mags, mags.len(), f);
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

proptest! {
    /// A line to a plane's integer samples, of components of 1 to 24 bits,
    /// signed or not: samples about the range, ties, samples far past it,
    /// and samples no component gives, infinities and NaNs, which take 0.
    #[test]
    fn a_line_to_integer_samples_matches_its_scalar_form(
        precision in 1u32..=24,
        signed in any::<bool>(),
        width in 0usize..70,
        seed in proptest::collection::vec(-1.0f32..1.0, 70),
    ) {
        let (dc, lo, hi) = if signed {
            (0, -(1i64 << (precision - 1)), (1i64 << (precision - 1)) - 1)
        } else {
            (1i64 << (precision - 1), 0, (1i64 << precision) - 1)
        };
        let odd = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.0e38, -3.0e38, -0.0];
        let reach = (1i64 << precision) as f32;
        let line: Vec<f32> = (0..width)
            .map(|x| match x % 7 {
                0 => odd[(x / 7) % odd.len()],
                1 => (seed[x] * 8.0).round() + 0.5,
                _ => seed[x] * reach * 1.5,
            })
            .collect();
        let mut want = vec![0i32; width];
        kernels::plane_f32(&mut want, &line, dc, lo, hi);
        for level in levels() {
            let mut got = vec![0i32; width];
            plane_f32(level, &mut got, &line, dc, lo, hi);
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

/// Every form of the vectors' rounding high multiply against the scalar
/// one, every lane of them: the two made of other operations, and the one
/// the kernels take at each width, which is an instruction set's own where
/// it has one.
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
    lanes.mulhrs(simd, q).store_slice(&mut got);
    prop_assert_eq!(got, want, "16 lanes, by {}", q);
    // 32 lanes: the 16 and then the 16 backwards.
    let mut both = [0i16; W];
    both[..N].copy_from_slice(v);
    both[N..].copy_from_slice(v);
    both[N..].reverse();
    let mut wide = [0i16; W];
    i16x32::from_slice(simd, &both)
        .mulhrs(simd, q)
        .store_slice(&mut wide);
    prop_assert_eq!(
        wide,
        both.map(|a| kernels::mulhrs(a, q)),
        "32 lanes, by {}",
        q
    );
    Ok(())
}

/// A plan for a line's horizontal synthesis that keeps within halves of
/// `HALF` samples: any steps, and the halves of a line of `n` samples.
const HALF: usize = 96;

fn plans() -> impl Strategy<Value = (Across, usize)> {
    let step = (0usize..8, 0usize..8, 0usize..80);
    (
        proptest::array::uniform4(step),
        0usize..8,
        0usize..8,
        0usize..150,
        any::<bool>(),
    )
        .prop_map(|(steps, lo_at, hi_at, n, lo_first)| {
            let first = n - n / 2;
            let (lo_len, hi_len) = if lo_first {
                (first, n / 2)
            } else {
                (n / 2, first)
            };
            let plan = Across {
                steps,
                lo: (lo_at, lo_len),
                hi: (hi_at, hi_len),
                lo_first,
            };
            (plan, n)
        })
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

    /// A line synthesised in one sweep is the line the scalar kernels
    /// make step by step: of any columns of a line that starts at an even
    /// or an odd position, in halves as long as a decoder keeps them, with
    /// whatever lies in them beyond what the columns are made from, at
    /// every instruction set and not only the one that sweeps. Where the
    /// halves are too short for a sweep, the steps make the line.
    #[test]
    fn swept_lines_match_their_scalar_form(
        (x0, width, c0, c1) in (0u32..9, 2u32..300).prop_flat_map(|(x0, width)| {
            (Just(x0), Just(width), 0..width, 1..=width)
        }).prop_map(|(x0, width, a, b)| {
            let (a, b) = if a < b { (a, b) } else { (b - 1, a + 1) };
            (x0, width, x0 + a, x0 + b)
        }),
        whole in any::<bool>(),
        seed in any::<u64>(),
    ) {
        const PAD: usize = kernels::SWEEP;
        let (c0, c1) = if whole { (x0, x0 + width) } else { (c0, c1) };
        let plan = Across::new((x0, x0 + width), (c0, c1), PAD);
        let n = (c1 - c0) as usize;
        let mut state = seed;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 48) as i16
        };
        for trail in [kernels::SWEEP + 4, 4] {
            let half = PAD + (width as usize).div_ceil(2) + trail;
            let lo: Vec<i16> = (0..half).map(|_| next()).collect();
            let hi: Vec<i16> = (0..half).map(|_| next()).collect();
            let sweep = plan.sweep(W, half, half, n);
            prop_assert!(
                trail == 4 || sweep.is_some(),
                "no sweep of {} columns in halves of {}: {:?}", n, half, plan
            );
            let (mut wl, mut wh, mut want) = (lo.clone(), hi.clone(), vec![0i16; n]);
            kernels::across(
                &mut wl,
                &mut wh,
                &mut want,
                &plan,
                4,
                |s, x, a, b| match s {
                    0 => kernels::irr_delta_i16(x, a, b),
                    1 => kernels::irr_gamma_i16(x, a, b),
                    2 => kernels::irr_beta_i16(x, a, b),
                    _ => kernels::irr_alpha_i16(x, a, b),
                },
                kernels::double_i16,
                kernels::interleave,
            );
            for level in levels() {
                let (mut gl, mut gh, mut got) = (lo.clone(), hi.clone(), vec![0i16; n]);
                across_fix(level, &mut gl, &mut gh, &mut got, &plan);
                prop_assert_eq!(&got, &want, "{:?}, {} after the halves, {:?}", level, trail, plan);
                if let Some((l, h)) = sweep {
                    let mut swept = vec![0i16; n];
                    dispatch!(level, simd => sweep_fix(simd, &lo, &hi, &mut swept, l, h, plan.lo_first));
                    prop_assert_eq!(&swept, &want, "swept at {:?}, {:?}", level, plan);
                }
            }
        }
    }

    /// A line synthesised in one sweep in floating point is the line the
    /// scalar kernels make step by step, bit for bit, as
    /// `swept_lines_match_their_scalar_form` has it of the 16-bit fixed
    /// point.
    #[test]
    fn swept_floating_point_lines_match_their_scalar_form(
        (x0, width, c0, c1) in (0u32..9, 2u32..300).prop_flat_map(|(x0, width)| {
            (Just(x0), Just(width), 0..width, 1..=width)
        }).prop_map(|(x0, width, a, b)| {
            let (a, b) = if a < b { (a, b) } else { (b - 1, a + 1) };
            (x0, width, x0 + a, x0 + b)
        }),
        whole in any::<bool>(),
        seed in any::<u64>(),
    ) {
        const PAD: usize = kernels::SWEEP;
        let (c0, c1) = if whole { (x0, x0 + width) } else { (c0, c1) };
        let plan = Across::new((x0, x0 + width), (c0, c1), PAD);
        let n = (c1 - c0) as usize;
        let mut state = seed;
        let mut next = || {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            f32::from((state >> 48) as i16) / 8.0
        };
        for trail in [kernels::SWEEP + 4, 4] {
            let half = PAD + (width as usize).div_ceil(2) + trail;
            let lo: Vec<f32> = (0..half).map(|_| next()).collect();
            let hi: Vec<f32> = (0..half).map(|_| next()).collect();
            let sweep = plan.sweep(N, half, half, n);
            prop_assert!(
                trail == 4 || sweep.is_some(),
                "no sweep of {} columns in halves of {}: {:?}", n, half, plan
            );
            let (mut wl, mut wh, mut want) = (lo.clone(), hi.clone(), vec![0f32; n]);
            kernels::across(
                &mut wl,
                &mut wh,
                &mut want,
                &plan,
                4,
                |s, x, a, b| {
                    let c = [kernels::DELTA, kernels::GAMMA, kernels::BETA, kernels::ALPHA][s];
                    kernels::irr_step_f32(x, a, b, c);
                },
                |_| {},
                kernels::interleave,
            );
            for level in levels() {
                let (mut gl, mut gh, mut got) = (lo.clone(), hi.clone(), vec![0f32; n]);
                across_f32(level, &mut gl, &mut gh, &mut got, &plan);
                prop_assert_eq!(bits(&got), bits(&want), "{:?}, {} after the halves, {:?}", level, trail, plan);
                if let Some((l, h)) = sweep {
                    let mut swept = vec![0f32; n];
                    dispatch!(level, simd => sweep_f32(simd, &lo, &hi, &mut swept, l, h, plan.lo_first));
                    prop_assert_eq!(bits(&swept), bits(&want), "swept at {:?}, {:?}", level, plan);
                }
            }
        }
    }

    /// A line synthesised step by step under one dispatch is the steps, the
    /// restoring and the interleaving of the scalar kernels, one after
    /// another.
    #[test]
    fn fixed_point_lines_match_their_scalar_form(
        (plan, n) in plans(),
        lo in shorts(HALF),
        hi in shorts(HALF),
    ) {
        let (mut wl, mut wh, mut want) = (lo.clone(), hi.clone(), vec![0i16; n]);
        kernels::across(
            &mut wl,
            &mut wh,
            &mut want,
            &plan,
            4,
            |s, x, a, b| match s {
                0 => kernels::irr_delta_i16(x, a, b),
                1 => kernels::irr_gamma_i16(x, a, b),
                2 => kernels::irr_beta_i16(x, a, b),
                _ => kernels::irr_alpha_i16(x, a, b),
            },
            kernels::double_i16,
            kernels::interleave,
        );
        for level in levels() {
            let (mut gl, mut gh, mut got) = (lo.clone(), hi.clone(), vec![0i16; n]);
            across_fix_steps(level, &mut gl, &mut gh, &mut got, &plan);
            prop_assert_eq!((&got, &gl, &gh), (&want, &wl, &wh), "{:?}", level);
        }
    }

    #[test]
    fn reversible_lines_match_their_scalar_form(
        (plan, n) in plans(),
        lo in shorts(HALF),
        hi in shorts(HALF),
    ) {
        let (mut wl, mut wh, mut want) = (lo.clone(), hi.clone(), vec![0i16; n]);
        kernels::across(
            &mut wl,
            &mut wh,
            &mut want,
            &plan,
            2,
            |s, x, a, b| match s {
                0 => kernels::rev_update_i16(x, a, b),
                _ => kernels::rev_predict_i16(x, a, b),
            },
            |_| {},
            kernels::interleave,
        );
        for level in levels() {
            let (mut gl, mut gh, mut got) = (lo.clone(), hi.clone(), vec![0i16; n]);
            across_rev_i16(level, &mut gl, &mut gh, &mut got, &plan);
            prop_assert_eq!((&got, &gl, &gh), (&want, &wl, &wh), "{:?}", level);
        }
    }

    #[test]
    fn floating_point_lines_match_their_scalar_form(
        (plan, n) in plans(),
        lo in floats(HALF),
        hi in floats(HALF),
    ) {
        let (mut wl, mut wh, mut want) = (lo.clone(), hi.clone(), vec![0f32; n]);
        kernels::across(
            &mut wl,
            &mut wh,
            &mut want,
            &plan,
            4,
            |s, x, a, b| {
                let c = [kernels::DELTA, kernels::GAMMA, kernels::BETA, kernels::ALPHA][s];
                kernels::irr_step_f32(x, a, b, c);
            },
            |_| {},
            kernels::interleave,
        );
        for level in levels() {
            let (mut gl, mut gh, mut got) = (lo.clone(), hi.clone(), vec![0f32; n]);
            across_f32_steps(level, &mut gl, &mut gh, &mut got, &plan);
            prop_assert_eq!(
                (bits(&got), bits(&gl), bits(&gh)),
                (bits(&want), bits(&wl), bits(&wh)),
                "{:?}",
                level
            );
        }
    }

    /// A block's rows are transferred each as its own row is, into rows a
    /// stride apart, and the samples between them are left as they were.
    #[test]
    fn a_blocks_transfer_is_its_rows(
        width in 1usize..40,
        rows in 1usize..5,
        gap in 0usize..7,
        seed in proptest::collection::vec(any::<u32>(), 200),
        f in 0.0001f32..10.0,
    ) {
        let stride = width + gap;
        let mags: Vec<u32> = (0..width * rows)
            .map(|i| seed[i % seed.len()])
            .map(|m| if m & !NEG == 0 { 0 } else { m })
            .collect();
        // The last row ends where its samples do.
        let len = (rows - 1) * stride + width;
        let mut want = vec![7i16; len];
        let mut want_f = vec![7f32; len];
        for (y, m) in mags.chunks_exact(width).enumerate() {
            kernels::transfer_irr_i16(&mut want[y * stride..y * stride + width], m, f);
            kernels::transfer_irr_f32(&mut want_f[y * stride..y * stride + width], m, f);
        }
        for level in levels() {
            let mut got = vec![7i16; len];
            transfer_i16(level, &mut got, stride, &mags, width, f);
            prop_assert_eq!(&got, &want, "{:?}", level);
            let mut got = vec![7f32; len];
            transfer_f32(level, &mut got, stride, &mags, width, f);
            prop_assert_eq!(bits(&got), bits(&want_f), "{:?}", level);
        }
    }

    /// The 5/3's transfer of a block's rows is the scalar transfer of each,
    /// for magnitudes that fit 16 bits and for those that saturate, and the
    /// samples between the rows are left as they were.
    #[test]
    fn the_reversible_transfer_matches_its_scalar_form(
        width in 1usize..70,
        rows in 1usize..6,
        gap in 0usize..7,
        seed in proptest::collection::vec((any::<u32>(), 0u32..3), 350),
    ) {
        let stride = width + gap;
        let mags: Vec<u32> = (0..width * rows)
            .map(|i| seed[i % seed.len()])
            .map(|(m, kind)| match kind {
                0 => m,
                1 => m & (NEG | 0x1_FFFF),
                _ => m & (NEG | 0x3FF),
            })
            .collect();
        let len = (rows - 1) * stride + width;
        let mut want = vec![7i16; len];
        for (y, m) in mags.chunks_exact(width).enumerate() {
            kernels::transfer_rev_i16(&mut want[y * stride..y * stride + width], m, 0.0);
        }
        for level in levels() {
            let mut got = vec![7i16; len];
            transfer_rev_i16(level, &mut got, stride, &mags, width, 0.0);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    #[test]
    fn fixed_point_steps_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (shorts(n), shorts(n + 2), shorts(n + 1)))
    ) {
        type Step = fn(Level, &mut [i16], &[i16], &[i16]);
        type Scalar = fn(&mut [i16], &[i16], &[i16]);
        let steps: [(Step, Scalar); 8] = [
            (delta_i16, kernels::irr_delta_i16),
            (gamma_i16, kernels::irr_gamma_i16),
            (beta_i16, kernels::irr_beta_i16),
            (alpha_i16, kernels::irr_alpha_i16),
            (delta_whole_i16, kernels::irr_delta_whole_i16),
            (gamma_whole_i16, kernels::irr_gamma_whole_i16),
            (beta_whole_i16, kernels::irr_beta_whole_i16),
            (alpha_whole_i16, kernels::irr_alpha_whole_i16),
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
            transfer_i16(level, &mut got, mags.len(), &mags, mags.len(), f);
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

proptest! {
    #[test]
    fn floating_point_as_fixed_point_matches_its_scalar_form(
        width in 0usize..70,
        seed in proptest::collection::vec(-300.0f32..300.0, 70),
    ) {
        let v: Vec<f32> = (0..width).map(|x| seed[x] + 0.5 * (x % 3) as f32).collect();
        let mut want = vec![0i16; width];
        kernels::f32_as_fix(&mut want, &v);
        for level in levels() {
            let mut got = vec![0i16; width];
            f32_as_fix(level, &mut got, &v);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }
}

/// A floating-point channel in fixed point packs to the bytes it packs to
/// itself, alone and beside fixed-point channels through the colour
/// transform, ties, samples past the range and samples no component gives
/// included.
#[test]
fn floating_point_as_fixed_point_packs_as_it_did() {
    let odd = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.0e38, -3.0e38];
    let alpha: Vec<f32> = (0..80)
        .map(|x| match x % 4 {
            0 => odd[x / 4 % odd.len()],
            1 => x as f32 * 4.0 - 200.0,
            _ => x as f32 * 0.25 - 130.5,
        })
        .collect();
    let colour: Vec<Vec<i16>> = (0..3)
        .map(|c| {
            (0..80)
                .map(|x| ((c * 37 + x * 91) % 8000) as i16 - 4000)
                .collect()
        })
        .collect();
    for level in levels() {
        let mut fixed = vec![0i16; alpha.len()];
        f32_as_fix(level, &mut fixed, &alpha);
        let (mut want, mut got) = (vec![0u8; 80], vec![0u8; 80]);
        pack_f32(level, &mut want, &[&alpha], 80);
        pack_fix(level, &mut got, &[&fixed], 80);
        assert_eq!(got, want, "alone, {level:?}");
        let rows: Vec<&[i16]> = colour.iter().map(|r| &**r).chain([&*fixed]).collect();
        let (mut want, mut got) = (vec![0u8; 320], vec![0u8; 320]);
        ict_pack_fix(level, &mut got, &rows, 80);
        ict_pack_fix(level, &mut want, &rows[..3], 80);
        let mut bytes = vec![0u8; 80];
        pack_f32(level, &mut bytes, &[&alpha], 80);
        let expected: Vec<u8> = want[..240]
            .as_chunks::<3>()
            .0
            .iter()
            .zip(&bytes)
            .flat_map(|(rgb, &a)| [rgb[0], rgb[1], rgb[2], a])
            .collect();
        assert_eq!(got, expected, "beside colour, {level:?}");
    }
}

/// Four rows of `width` floating-point samples, each with ties between code
/// values every third sample.
fn float_rows(width: usize) -> impl Strategy<Value = Vec<Vec<f32>>> {
    rows(-300.0f32..300.0, width).prop_map(|rows| {
        rows.into_iter()
            .map(|r| {
                r.into_iter()
                    .enumerate()
                    .map(|(x, v)| if x % 3 == 0 { v.round() + 0.5 } else { v })
                    .collect()
            })
            .collect()
    })
}

proptest! {
    /// Channels in floating point among channels in fixed point, any of
    /// them, packed a part of the line at a time, through the colour
    /// transform and not, give the bytes of the fixed point's samples made
    /// of each whole line and packed with the others': on lines of several
    /// parts and a part's tail.
    #[test]
    fn channels_in_floating_point_packed_in_parts_pack_as_their_lines(
        channels in 1usize..=4,
        float in 0u32..16,
        mct in any::<bool>(),
        width in prop_oneof![0usize..70, 200usize..800],
        fixed in rows(-6000i16..6000, 800),
        floats in float_rows(800),
    ) {
        let mct = mct && channels >= 3;
        let made: Vec<Vec<i16>> = floats
            .iter()
            .map(|v| {
                let mut out = vec![0i16; width];
                kernels::f32_as_fix(&mut out, &v[..width]);
                out
            })
            .collect();
        let all: Vec<&[i16]> = (0..channels)
            .map(|k| if float >> k & 1 == 0 { &fixed[k][..width] } else { &*made[k] })
            .collect();
        let mut want = vec![0u8; width * channels];
        if mct {
            kernels::ict_pack_fix(&mut want, &all, width);
        } else {
            kernels::pack_fix(&mut want, &all, width);
        }
        let lines: Vec<Line<'_>> = (0..channels)
            .map(|k| {
                if float >> k & 1 == 0 {
                    Line::Fix(&fixed[k][..width])
                } else {
                    Line::Float(&floats[k][..width])
                }
            })
            .collect();
        for level in levels() {
            let mut got = vec![0u8; width * channels];
            pack_fix_floats(level, mct, &mut got, &lines, width);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }
}

/// The halves `lo` and `hi` of a line of `n` samples from position `x0`,
/// each extended at every margin place as the symmetric extension reflects
/// it, and the plan of the line's synthesis across.
fn extended<T: Copy + Default>(lo: &[T], hi: &[T], x0: u32, n: u32) -> ([Vec<T>; 2], Across) {
    const PAD: usize = 8;
    let x1 = x0 + n;
    let (lo_first, ends) = (x0.is_multiple_of(2), (i64::from(x0), i64::from(x1)));
    let firsts = if lo_first { [x0, x0 + 1] } else { [x0 + 1, x0] };
    let mut halves = [lo, hi].map(|h| {
        let mut v = vec![T::default(); PAD + h.len() + PAD];
        v[PAD..PAD + h.len()].copy_from_slice(h);
        v
    });
    for (half, first) in halves.iter_mut().zip(firsts) {
        let len = half.len() - 2 * PAD;
        for i in (-4..0).chain(len as i64..len as i64 + 4) {
            let p = crate::transform::reflect(i64::from(first) + 2 * i, ends.0, ends.1);
            let from = PAD + ((p - i64::from(first)) / 2) as usize;
            half[(PAD as i64 + i) as usize] = half[from];
        }
    }
    (halves, Across::new((x0, x1), (x0, x1), PAD))
}

/// A line of `n` samples from position `x0`, synthesised horizontally from
/// its halves `lo` and `hi` extended at every margin place as the symmetric
/// extension reflects it ([`extended`]), by the scalar kernels of the 9/7
/// in fixed point (`fix`) or the 5/3.
fn extended_line(lo: &[i16], hi: &[i16], x0: u32, n: u32, fix: bool) -> Vec<i16> {
    let ([mut l, mut h], plan) = extended(lo, hi, x0, n);
    let mut out = vec![0i16; n as usize];
    if fix {
        kernels::across(
            &mut l,
            &mut h,
            &mut out,
            &plan,
            4,
            |s, x, a, b| match s {
                0 => kernels::irr_delta_i16(x, a, b),
                1 => kernels::irr_gamma_i16(x, a, b),
                2 => kernels::irr_beta_i16(x, a, b),
                _ => kernels::irr_alpha_i16(x, a, b),
            },
            kernels::double_i16,
            kernels::interleave,
        );
    } else {
        kernels::across(
            &mut l,
            &mut h,
            &mut out,
            &plan,
            2,
            |s, x, a, b| match s {
                0 => kernels::rev_update_i16(x, a, b),
                _ => kernels::rev_predict_i16(x, a, b),
            },
            |_| {},
            kernels::interleave,
        );
    }
    out
}

proptest! {
    /// Lines whose halves lie in groups, synthesised a vector of them at a
    /// time with no margin, are each line extended at its margins and
    /// synthesised alone: of every length that lies so, starting on either
    /// parity, of any count of lines, and with samples in the lanes of no
    /// line.
    #[test]
    fn lines_in_groups_match_lines_extended_at_their_margins(
        n in 2u32..=32,
        x0 in 0u32..4,
        lines in 1usize..12,
        fix in any::<bool>(),
        samples in shorts(2 * (11 * 16 + 32)),
    ) {
        let group = if n <= 16 { 8 } else { 16 };
        let lo_len = ((x0 + n).div_ceil(2) - x0.div_ceil(2)) as usize;
        let hi_len = n as usize - lo_len;
        let room = lines * group + 32;
        let (lo, hi) = samples.split_at(room);
        let hi = &hi[..room];
        let lo_first = x0.is_multiple_of(2);
        let plan = Groups { group, lines, lo: lo_len, hi: hi_len, lo_first };
        let mut want = vec![0i16; lines * 2 * group];
        for (i, row) in want.chunks_exact_mut(2 * group).enumerate() {
            let at = i * group;
            let line = extended_line(&lo[at..at + lo_len], &hi[at..at + hi_len], x0, n, fix);
            row[..n as usize].copy_from_slice(&line);
        }
        for level in levels() {
            let mut got = vec![0i16; lines * 2 * group];
            if fix {
                across_fix_groups(level, lo, hi, &mut got, &plan);
            } else {
                across_rev_i16_groups(level, lo, hi, &mut got, &plan);
            }
            let rows = got.chunks_exact(2 * group).zip(want.chunks_exact(2 * group));
            for (i, (g, w)) in rows.enumerate() {
                prop_assert_eq!(&g[..n as usize], &w[..n as usize], "line {} at {:?}", i, level);
            }
        }
    }

    /// Lines of floating-point samples whose halves fill their groups,
    /// synthesised a vector of them at a time with no margin, are each line
    /// extended at its margins and synthesised alone, to the bit.
    #[test]
    fn floating_point_lines_in_groups_match_lines_extended_at_their_margins(
        log in 1u32..=5,
        x0 in 0u32..4,
        lines in 1usize..12,
        samples in floats(2 * (11 * 16 + 16)),
    ) {
        // Lines of 2 to 32 samples, a vector holding 8 of the shortest.
        let (n, group) = (1u32 << log, 1usize << (log - 1));
        // Room for a vector of lines past the last line's group.
        let room = lines * group + 16;
        let (lo, hi) = samples.split_at(room);
        let hi = &hi[..room];
        let plan = Groups { group, lines, lo: group, hi: group, lo_first: x0.is_multiple_of(2) };
        let mut want = vec![0f32; lines * n as usize];
        for (i, row) in want.chunks_exact_mut(n as usize).enumerate() {
            let at = i * group;
            let ([mut l, mut h], across) = extended(&lo[at..at + group], &hi[at..at + group], x0, n);
            kernels::across(
                &mut l,
                &mut h,
                row,
                &across,
                4,
                |s, x, a, b| kernels::irr_step_f32(x, a, b, [DELTA, GAMMA, BETA, ALPHA][s]),
                |_| {},
                kernels::interleave,
            );
        }
        for level in levels() {
            let mut got = vec![0f32; lines * n as usize];
            across_f32_groups(level, lo, hi, &mut got, &plan);
            prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
        }
    }

    /// A level's lines packed under one call give each line's bytes as
    /// its packer gives them alone: of integers, of fixed point, and of
    /// fixed point with any of its channels in floating point, which the
    /// colour transform takes as one of its three where it is among them;
    /// even lines then odd, from a line on, rows written last first.
    #[test]
    fn a_level_packed_at_once_packs_as_each_line(
        channels in 1usize..=4,
        kind in 0usize..3,
        float in 0u32..16,
        mct in any::<bool>(),
        sixteens in 1usize..=8,
        (y0, count) in (0u32..4, 1usize..9),
        skip in 0usize..3,
        flip in any::<bool>(),
        samples in rows(-6000i16..6000, 8 * 128),
        floats in float_rows(8 * 128),
    ) {
        let packer = [Packer::Int, Packer::Fix, Packer::FixFloat][kind];
        let mct = mct && channels >= 3;
        let width = 16 * sixteens;
        let float = if packer == Packer::FixFloat { float & ((1 << channels) - 1) } else { 0 };
        let lines = y0..y0 + count as u32;
        let evens = lines.clone().filter(|y| y.is_multiple_of(2)).count();
        // The slot of line `y`: the even lines first, then the odd.
        let slot = |y: u32| {
            if y.is_multiple_of(2) {
                (y / 2 - y0.div_ceil(2)) as usize
            } else {
                evens + (y / 2 - y0 / 2) as usize
            }
        };
        let from = (y0 + skip as u32).min(lines.end - 1);
        let row = width * channels;
        let written = (lines.end - from) as usize;
        let (first, step) = if flip {
            ((written - 1) * row, -(row as isize))
        } else {
            (0, row as isize)
        };
        let mut want = vec![0u8; written * row];
        let best = Level::new();
        for y in from..lines.end {
            let at = slot(y) * width;
            let rows: Vec<&[i16]> = samples[..channels].iter().map(|r| &r[at..at + width]).collect();
            let start = first.wrapping_add_signed(step * (y - from) as isize);
            let out = &mut want[start..start + row];
            match (packer, mct) {
                (Packer::Int, false) => pack_i16(best, out, &rows, width),
                (Packer::Int, true) => rct_pack_i16(best, out, &rows, width),
                (Packer::Fix, false) => pack_fix(best, out, &rows, width),
                (Packer::Fix, true) => ict_pack_fix(best, out, &rows, width),
                (Packer::FixFloat, _) => {
                    let mixed: Vec<Line<'_>> = (0..channels)
                        .map(|k| {
                            if float >> k & 1 == 0 {
                                Line::Fix(rows[k])
                            } else {
                                Line::Float(&floats[k][at..at + width])
                            }
                        })
                        .collect();
                    pack_fix_floats(best, mct, out, &mixed, width);
                }
            }
        }
        let mut level_rows: [&[i16]; 4] = [&[]; 4];
        let mut level_floats: [&[f32]; 4] = [&[]; 4];
        for k in 0..channels {
            if float >> k & 1 == 0 {
                level_rows[k] = &samples[k][..count * width];
            } else {
                level_floats[k] = &floats[k][..count * width];
            }
        }
        let held = Level16 {
            rows: level_rows,
            floats: level_floats,
            float,
            channels,
            width,
            y0,
            lines: count,
            evens,
        };
        for level in levels() {
            let mut got = vec![0u8; written * row];
            pack_level(level, (packer, mct), &mut got, (first, step), &held, from);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    /// A level's lines in floating point packed under one call give each
    /// line's bytes as `pack_f32`, or `ict_pack_f32` through the colour
    /// transform, gives them alone: even lines then odd, from a line on,
    /// rows written last first, with samples past the clamp's ends and
    /// halfway between code values.
    #[test]
    fn a_level_packed_at_once_in_floating_point_packs_as_each_line(
        channels in 1usize..=4,
        mct in any::<bool>(),
        sixteens in 1usize..=8,
        (y0, count) in (0u32..4, 1usize..9),
        skip in 0usize..3,
        flip in any::<bool>(),
        samples in proptest::collection::vec(
            proptest::collection::vec(
                prop_oneof![-300.0f32..300.0, (-200i32..200).prop_map(|v| v as f32 + 0.5)],
                8 * 128,
            ),
            4,
        ),
    ) {
        let mct = mct && channels >= 3;
        let width = 16 * sixteens;
        let lines = y0..y0 + count as u32;
        let evens = lines.clone().filter(|y| y.is_multiple_of(2)).count();
        // The slot of line `y`: the even lines first, then the odd.
        let slot = |y: u32| {
            if y.is_multiple_of(2) {
                (y / 2 - y0.div_ceil(2)) as usize
            } else {
                evens + (y / 2 - y0 / 2) as usize
            }
        };
        let from = (y0 + skip as u32).min(lines.end - 1);
        let row = width * channels;
        let written = (lines.end - from) as usize;
        let (first, step) = if flip {
            ((written - 1) * row, -(row as isize))
        } else {
            (0, row as isize)
        };
        let mut want = vec![0u8; written * row];
        let best = Level::new();
        for y in from..lines.end {
            let at = slot(y) * width;
            let rows: Vec<&[f32]> = samples[..channels].iter().map(|r| &r[at..at + width]).collect();
            let start = first.wrapping_add_signed(step * (y - from) as isize);
            let out = &mut want[start..start + row];
            if mct {
                ict_pack_f32(best, out, &rows, width);
            } else {
                pack_f32(best, out, &rows, width);
            }
        }
        let mut level_rows: [&[f32]; 4] = [&[]; 4];
        for (r, s) in level_rows.iter_mut().zip(&samples[..channels]) {
            *r = &s[..count * width];
        }
        let held = LevelF32 { rows: level_rows, channels, width, y0, lines: count, evens };
        for level in levels() {
            let mut got = vec![0u8; written * row];
            pack_level_f32(level, mct, &mut got, (first, step), &held, from);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }
}
