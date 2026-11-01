use super::*;
use proptest::prelude::*;

/// Every instruction set level the host can run, best first.
fn levels() -> Vec<Level> {
    let best = Level::new();
    #[allow(unused_mut)]
    let mut all = vec![best];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        all.extend(best.as_avx512().map(Level::Avx512));
        all.extend(best.as_avx2().map(Level::Avx2));
        all.extend(best.as_sse4_2().map(Level::Sse4_2));
        all.extend(best.as_sse2().map(Level::Sse2));
    }
    all.push(Level::baseline());
    all
}

fn samples(n: usize) -> impl Strategy<Value = Vec<i16>> {
    proptest::collection::vec(any::<i16>(), n)
}

fn floats(n: usize) -> impl Strategy<Value = Vec<f32>> {
    proptest::collection::vec(-5000.0f32..5000.0, n)
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|f| f.to_bits()).collect()
}

proptest! {
    #[test]
    fn lifting_matches_its_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (floats(n), floats(n + 3), floats(n + 1))),
        c in -2.0f32..2.0,
    ) {
        let mut want = x.clone();
        kernels::lift_f32(&mut want, &a, &b, c);
        for level in levels() {
            let mut got = x.clone();
            lift_f32(level, &mut got, &a, &b, c);
            prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
        }
    }

    #[test]
    fn the_53_steps_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (samples(n), samples(n + 3), samples(n + 1)))
    ) {
        type Step = fn(Level, &mut [i16], &[i16], &[i16]);
        type Scalar = fn(&mut [i16], &[i16], &[i16]);
        let steps: [(Step, Scalar); 2] = [
            (predict_i16, kernels::predict_i16),
            (update_i16, kernels::update_i16),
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
    fn splitting_matches_its_scalar_form(
        line in (0usize..100).prop_flat_map(samples),
        fline in (0usize..100).prop_flat_map(floats),
    ) {
        let (nl, nh) = (line.len().div_ceil(2), line.len() / 2);
        let (mut lo, mut hi) = (vec![0; nl], vec![0; nh]);
        kernels::split(&line, &mut lo, &mut hi);
        let (fnl, fnh) = (fline.len().div_ceil(2), fline.len() / 2);
        let (mut flo, mut fhi) = (vec![0.0; fnl], vec![0.0; fnh]);
        kernels::split(&fline, &mut flo, &mut fhi);
        for level in levels() {
            let (mut l, mut h) = (vec![0; nl], vec![0; nh]);
            split_i16(level, &line, &mut l, &mut h);
            prop_assert_eq!(&l, &lo, "{:?}", level);
            prop_assert_eq!(&h, &hi, "{:?}", level);
            let (mut l, mut h) = (vec![0.0; fnl], vec![0.0; fnh]);
            split_f32(level, &fline, &mut l, &mut h);
            prop_assert_eq!(bits(&l), bits(&flo), "{:?}", level);
            prop_assert_eq!(bits(&h), bits(&fhi), "{:?}", level);
        }
    }

    #[test]
    fn quantising_matches_its_scalar_form(row in (0usize..70).prop_flat_map(floats), m in 0.01f32..300.0) {
        let mut want = vec![0; row.len()];
        let or = kernels::quantise_f32(&mut want, &row, m);
        for level in levels() {
            let mut got = vec![0; row.len()];
            prop_assert_eq!(quantise_f32(level, &mut got, &row, m), or, "{:?}", level);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    #[test]
    fn the_colour_transform_matches_its_scalar_form(px in proptest::collection::vec(any::<u8>(), 0..200)) {
        let n = px.len() / 4;
        let (mut y, mut cb, mut cr) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
        kernels::ict_from_u8(&mut y, &mut cb, &mut cr, &px, 4);
        for level in levels() {
            let (mut y2, mut cb2, mut cr2) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
            ict_from_u8(level, &mut y2, &mut cb2, &mut cr2, &px, 4);
            prop_assert_eq!(bits(&y2), bits(&y));
            prop_assert_eq!(bits(&cb2), bits(&cb));
            prop_assert_eq!(bits(&cr2), bits(&cr));
        }
    }
}
