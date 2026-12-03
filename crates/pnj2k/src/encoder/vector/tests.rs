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

fn samples(n: usize) -> impl Strategy<Value = Vec<i16>> {
    proptest::collection::vec(any::<i16>(), n)
}

fn floats(n: usize) -> impl Strategy<Value = Vec<f32>> {
    proptest::collection::vec(-5000.0f32..5000.0, n)
}

/// Coefficients whose products reach and pass the 32 bits a magnitude
/// holds: at and around 2^31 and 2^32, beyond, infinite and not a number.
fn far_floats(n: usize) -> impl Strategy<Value = Vec<f32>> {
    let far = prop_oneof![
        -5000.0f32..5000.0,
        prop_oneof![1e9f32..1e12, -1e12f32..-1e9],
        prop::sample::select(vec![
            2_147_483_520.0f32,
            2_147_483_648.0,
            4_294_967_040.0,
            4_294_967_296.0,
            -4_294_967_296.0,
            f32::MAX,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ]),
    ];
    proptest::collection::vec(far, n)
}

fn bits(v: &[f32]) -> Vec<u32> {
    v.iter().map(|f| f.to_bits()).collect()
}

/// A code-block's place in a plane: its width, its rows, the plane's
/// stride, and the plane's samples from the block's first on.
fn block<T: std::fmt::Debug>(
    sample: impl Fn(usize) -> BoxedStrategy<Vec<T>>,
) -> impl Strategy<Value = (usize, usize, usize, Vec<T>)> {
    (0usize..70, 1usize..5, 0usize..5).prop_flat_map(move |(w, rows, pad)| {
        let stride = w + pad;
        (
            Just(w),
            Just(rows),
            Just(stride),
            sample((rows - 1) * stride + w),
        )
    })
}

/// A block quantised a row at a time by `row`, the scalar form.
fn by_rows<T>(
    plane: &[T],
    (w, rows, stride): (usize, usize, usize),
    row: impl Fn(&mut [u32], &[T]) -> u32,
) -> (Vec<u32>, u32) {
    let mut out = vec![0; w * rows];
    let mut or = 0;
    for (y, o) in out.chunks_exact_mut(w.max(1)).enumerate() {
        or |= row(o, &plane[y * stride..y * stride + w]);
    }
    (out, or)
}

/// The two steps of 1D_FILTD5-3R (Formulae F-9 and F-10) at every level,
/// on the line 11, 4, 3, 3, -10 at an even place, repeated.
#[test]
fn the_53_steps_are_formulae_f9_and_f10() {
    let rep = |v: [i16; 3]| -> Vec<i16> { v.iter().cycle().take(36).copied().collect() };
    for level in levels() {
        let mut odd = rep([4, 3, 4]);
        predict_i16(level, &mut odd, &rep([11, 3, 11]), &rep([3, -10, 3]));
        assert_eq!(odd, rep([-3, 7, -3]), "{level:?}");
        let mut even = rep([11, 3, -10]);
        update_i16(level, &mut even, &rep([-3, -3, 7]), &rep([-3, 7, 7]));
        assert_eq!(even, rep([10, 4, -6]), "{level:?}");
    }
}

/// The level shift and the forward irreversible transform (Formulae G-9
/// to G-11) at every level, of (72, -28, -100) after the shift: -6.308,
/// -52.87472 and 55.85432.
#[test]
fn the_colour_transform_is_formulae_g9_to_g11() {
    let px: Vec<u8> = [200u8, 100, 28]
        .iter()
        .cycle()
        .take(3 * 37)
        .copied()
        .collect();
    for level in levels() {
        let (mut y, mut cb, mut cr) = (vec![0.0f32; 37], vec![0.0f32; 37], vec![0.0f32; 37]);
        ict_from_u8(level, &mut y, &mut cb, &mut cr, &px, 3);
        for (row, want) in [y, cb, cr].iter().zip([-6.308, -52.874_72, 55.854_32]) {
            assert!(
                row.iter().all(|v| (f64::from(*v) - want).abs() < 2e-3),
                "{level:?}: {row:?}"
            );
        }
    }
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
    fn quantising_matches_its_scalar_form(
        (w, rows, stride, plane) in block(|n| floats(n).boxed()),
        m in 0.01f32..300.0,
    ) {
        let (want, or) = by_rows(&plane, (w, rows, stride), |o, r| kernels::quantise_f32(o, r, m));
        for level in levels() {
            let mut got = vec![0; w * rows];
            prop_assert_eq!(quantise_f32(level, &mut got, w, &plane, stride, m), or, "{:?}", level);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    #[test]
    fn reversible_quantising_matches_its_scalar_form(
        (w, rows, stride, plane) in block(|n| samples(n).boxed()),
    ) {
        let (want, or) = by_rows(&plane, (w, rows, stride), kernels::quantise_i16);
        for level in levels() {
            let mut got = vec![0; w * rows];
            prop_assert_eq!(quantise_i16(level, &mut got, w, &plane, stride), or, "{:?}", level);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    /// A magnitude of 2^31 or more must set the OR's top bit, which sends
    /// the code-block to 64 bits; one that wrapped would be coded wrong.
    #[test]
    fn quantising_saturates_as_its_scalar_form(
        (w, rows, stride, plane) in block(|n| far_floats(n).boxed()),
        m in prop_oneof![Just(1.0f32), 0.01f32..300.0],
    ) {
        let (want, or) = by_rows(&plane, (w, rows, stride), |o, r| kernels::quantise_f32(o, r, m));
        let inside = (0..rows).flat_map(|y| &plane[y * stride..y * stride + w]);
        if inside.clone().any(|v| v.abs() * m >= 2_147_483_648.0) {
            prop_assert_ne!(or & 1 << 31, 0);
        }
        for level in levels() {
            let mut got = vec![0; w * rows];
            prop_assert_eq!(quantise_f32(level, &mut got, w, &plane, stride, m), or, "{:?}", level);
            prop_assert_eq!(&got, &want, "{:?}", level);
        }
    }

    /// Rows of 1 to 6 channels, of any width, read in as the scalar
    /// forms read them: each channel to `f32` and to integers, and the
    /// first three through each colour transform.
    #[test]
    fn reading_pixels_in_matches_its_scalar_form(
        (n, px) in (1usize..7, 0usize..90).prop_flat_map(|(n, w)| {
            (Just(n), proptest::collection::vec(any::<u8>(), n * w))
        }),
    ) {
        let w = px.len() / n;
        for c in 0..n {
            let mut want = vec![0.0; w];
            kernels::f32_from_u8(&mut want, &px, n, c);
            let mut ints = vec![0; w];
            kernels::int_from_u8(&mut ints, &px, n, c);
            for level in levels() {
                let mut got = vec![0.0; w];
                f32_from_u8(level, &mut got, &px, n, c);
                prop_assert_eq!(bits(&got), bits(&want), "{} {} {:?}", n, c, level);
                let mut got = vec![0; w];
                int_from_u8(level, &mut got, &px, n, c);
                prop_assert_eq!(&got, &ints, "{} {} {:?}", n, c, level);
            }
        }
        if n >= 3 {
            let (mut y, mut cb, mut cr) = (vec![0.0; w], vec![0.0; w], vec![0.0; w]);
            kernels::ict_from_u8(&mut y, &mut cb, &mut cr, &px, n);
            let (mut l, mut u, mut v) = (vec![0; w], vec![0; w], vec![0; w]);
            kernels::rct_from_u8(&mut l, &mut u, &mut v, &px, n);
            for level in levels() {
                let (mut y2, mut cb2, mut cr2) = (vec![0.0; w], vec![0.0; w], vec![0.0; w]);
                ict_from_u8(level, &mut y2, &mut cb2, &mut cr2, &px, n);
                prop_assert_eq!(bits(&y2), bits(&y), "{} {:?}", n, level);
                prop_assert_eq!(bits(&cb2), bits(&cb), "{} {:?}", n, level);
                prop_assert_eq!(bits(&cr2), bits(&cr), "{} {:?}", n, level);
                let (mut l2, mut u2, mut v2) = (vec![0; w], vec![0; w], vec![0; w]);
                rct_from_u8(level, &mut l2, &mut u2, &mut v2, &px, n);
                prop_assert_eq!(&l2, &l, "{} {:?}", n, level);
                prop_assert_eq!(&u2, &u, "{} {:?}", n, level);
                prop_assert_eq!(&v2, &v, "{} {:?}", n, level);
            }
        }
    }

    /// Rows of 1 to 5 channels whose last is opaque but, it may be, at one
    /// pixel, where it is as often all but opaque: as the scalar form finds
    /// them.
    #[test]
    fn the_opaque_check_matches_its_scalar_form(
        (n, mut px, at, alpha) in (1usize..6, 0usize..150).prop_flat_map(|(n, w)| {
            (
                Just(n),
                proptest::collection::vec(any::<u8>(), n * w),
                0..w.max(1) + 1,
                prop_oneof![Just(u8::MAX - 1), any::<u8>()],
            )
        }),
    ) {
        for a in px.iter_mut().skip(n - 1).step_by(n) {
            *a = u8::MAX;
        }
        if let Some(a) = px.get_mut(at * n + n - 1) {
            *a = alpha;
        }
        let want = kernels::opaque(&px, n);
        for level in levels() {
            prop_assert_eq!(opaque(level, &px, n), want, "{} {:?}", n, level);
        }
    }
}
