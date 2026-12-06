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
        for (c, want) in [-6.308, -52.874_72, 55.854_32].into_iter().enumerate() {
            let mut row = vec![0.0f32; 37];
            dispatch!(level, simd => pixels_f32(simd, &mut row, &px, 3, c, true));
            assert!(
                row.iter().all(|v| (f64::from(*v) - want).abs() < 2e-3),
                "{level:?}: {row:?}"
            );
        }
    }
}

proptest! {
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
    /// forms read them: each channel to `f32` and to integers, and each
    /// component of each colour transform of the first three.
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
                dispatch!(level, simd => pixels_f32(simd, &mut got, &px, n, c, false));
                prop_assert_eq!(bits(&got), bits(&want), "{} {} {:?}", n, c, level);
                let mut got = vec![0; w];
                dispatch!(level, simd => pixels_i16(simd, &mut got, &px, n, c, false));
                prop_assert_eq!(&got, &ints, "{} {} {:?}", n, c, level);
            }
        }
        if n >= 3 {
            // The three components from one reading of the pixels.
            let mut ict = [vec![0.0; w], vec![0.0; w], vec![0.0; w]];
            let mut rct = [vec![0; w], vec![0; w], vec![0; w]];
            for (c, (ict, rct)) in ict.iter_mut().zip(&mut rct).enumerate() {
                kernels::ict_from_u8(ict, &px, n, c);
                kernels::rct_from_u8(rct, &px, n, c);
            }
            for level in levels() {
                let [mut y, mut cb, mut cr] = [vec![f32::NAN; w], vec![f32::NAN; w], vec![f32::NAN; w]];
                dispatch!(level, simd => pixels3_f32(simd, [&mut y, &mut cb, &mut cr], &px, n));
                for (got, want) in [y, cb, cr].iter().zip(&ict) {
                    prop_assert_eq!(bits(got), bits(want), "{} {:?}", n, level);
                }
                let [mut y, mut cb, mut cr] = [vec![i16::MIN; w], vec![i16::MIN; w], vec![i16::MIN; w]];
                dispatch!(level, simd => pixels3_i16(simd, [&mut y, &mut cb, &mut cr], &px, n));
                for (got, want) in [y, cb, cr].iter().zip(&rct) {
                    prop_assert_eq!(got, want, "{} {:?}", n, level);
                }
            }
        }
        let joined = if n >= 3 { 0..3 } else { 0..0 };
        for c in joined {
            let mut ict = vec![0.0; w];
            kernels::ict_from_u8(&mut ict, &px, n, c);
            let mut rct = vec![0; w];
            kernels::rct_from_u8(&mut rct, &px, n, c);
            for level in levels() {
                let mut got = vec![0.0; w];
                dispatch!(level, simd => pixels_f32(simd, &mut got, &px, n, c, true));
                prop_assert_eq!(bits(&got), bits(&ict), "{} {} {:?}", n, c, level);
                let mut got = vec![0; w];
                dispatch!(level, simd => pixels_i16(simd, &mut got, &px, n, c, true));
                prop_assert_eq!(&got, &rct, "{} {} {:?}", n, c, level);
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
