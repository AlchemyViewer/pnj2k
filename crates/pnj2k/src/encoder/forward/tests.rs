use super::*;
use crate::transform::tests::{J3, J4_53, J4_97, analyse_53, analyse_97};
use proptest::prelude::*;

/// The forward transform of a whole tile-component by the decoder's
/// reference 1D analyses: each level's columns, then its rows, in a region
/// at the top left that holds the last level's low-pass band, the
/// low-pass samples of each line first.
fn reference<T: Copy + Default>(
    plane: &mut [T],
    rect: Rect,
    levels: u8,
    analyse: impl Fn(&[T], u32) -> Vec<T>,
) {
    let width = rect.width() as usize;
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        let split = |line: &[T], i0: u32| -> Vec<T> {
            let y = analyse(line, i0);
            let first = (i0 % 2) as usize;
            let mut out: Vec<T> = y.iter().skip(first).step_by(2).copied().collect();
            out.extend(y.iter().skip(1 - first).step_by(2).copied());
            out
        };
        for x in 0..rw {
            let col: Vec<T> = (0..rh).map(|y| plane[y * width + x]).collect();
            for (y, v) in split(&col, r.y0).into_iter().enumerate() {
                plane[y * width + x] = v;
            }
        }
        for y in 0..rh {
            let row = split(&plane[y * width..y * width + rw], r.x0);
            plane[y * width..y * width + rw].copy_from_slice(&row);
        }
    }
}

/// The scale [`band_scale`] gives each sample of a transformed plane.
fn scales(rect: Rect, levels: u8) -> Vec<f64> {
    let regions: Vec<Rect> = (0..=levels)
        .map(|j| rect_at_level(rect, u32::from(j)))
        .collect();
    let width = rect.width() as usize;
    let mut f = vec![None; width * rect.height() as usize];
    for level in 1..=levels {
        let r = regions[usize::from(level) - 1];
        let l = regions[usize::from(level)];
        for y in 0..r.height() {
            for x in 0..r.width() {
                let (xh, yh) = (x >= l.width(), y >= l.height());
                let i = y as usize * width + x as usize;
                if (xh || yh) && f[i].is_none() {
                    f[i] = Some(band_scale(&regions, level, xh, yh));
                }
            }
        }
    }
    // What is left is the last low-pass band.
    let ll = band_scale(&regions, levels, false, false);
    f.into_iter().map(|v| v.unwrap_or(ll)).collect()
}

/// A tile-component somewhere on its grid, and its samples.
fn plane() -> impl Strategy<Value = (Rect, Vec<i16>)> {
    (0u32..9, 0u32..9, 1u32..48, 1u32..48).prop_flat_map(|(x0, y0, w, h)| {
        let sample = prop_oneof![0i16..256, Just(0i16), Just(255i16)];
        let rect = Rect {
            x0,
            y0,
            x1: x0 + w,
            y1: y0 + h,
        };
        (
            Just(rect),
            proptest::collection::vec(sample, (w * h) as usize),
        )
    })
}

/// A tile-component `w` by `h` with its first sample at (`x0`, `y0`).
fn rect(x0: u32, y0: u32, w: u32, h: u32) -> Rect {
    Rect {
        x0,
        y0,
        x1: x0 + w,
        y1: y0 + h,
    }
}

/// 1D_FILTD5-3R (F.4.8.1, Formulae F-9 and F-10) over the extension of
/// F.4.7, on a row starting at an even place and at an odd one, and on the
/// same samples as a column: the low-pass samples, then the high-pass.
#[test]
fn the_53_analyses_a_line_worked_from_its_formulae() {
    macro_rules! check {
        ($t:ty) => {
            for (i0, x, y) in [
                (0, [11, 4, 3, 3, -10], [10, 4, -6, -3, 7]),
                (1, [3, -7, 4, 7, 1], [-3, 7, 10, 4, -6]),
            ] {
                let mut row: [$t; 5] = x;
                Forward::default()
                    .run(Level::new(), &mut row, rect(i0, 0, 5, 1), 1)
                    .unwrap();
                assert_eq!(row, y, "row at {i0}");
                let mut column: [$t; 5] = x;
                Forward::default()
                    .run(Level::new(), &mut column, rect(0, i0, 1, 5), 1)
                    .unwrap();
                assert_eq!(column, y, "column at {i0}");
            }
        };
    }
    check!(i16);
    check!(i32);
    check!(i64);
}

/// 1D_SD on a line of one sample (F.4.6): the sample at an even place,
/// twice it at an odd one, along each axis.
#[test]
fn a_lone_sample_is_kept_at_an_even_place_and_doubled_at_an_odd_one() {
    macro_rules! check {
        ($t:ty, $x:expr, $twice:expr, $four:expr) => {
            for (x0, y0, want) in [(0, 0, $x), (1, 0, $twice), (0, 1, $twice), (1, 1, $four)] {
                let mut plane: [$t; 1] = [$x];
                Forward::default()
                    .run(Level::new(), &mut plane, rect(x0, y0, 1, 1), 1)
                    .unwrap();
                assert_eq!(plane, [want], "at ({x0}, {y0})");
            }
        };
    }
    check!(i16, 3, 6, 12);
    check!(i32, 3, 6, 12);
    check!(i64, 3, 6, 12);
    check!(f32, 2.5, 5.0, 10.0);
    check!(f64, 2.5, 5.0, 10.0);
}

/// The 9-7 analysis filters' impulse responses (Table J.1), from the
/// centre tap outwards.
const ANALYSIS_LOW: [f64; 5] = [
    0.602_949_018_236_360,
    0.266_864_118_442_875,
    -0.078_223_266_528_990,
    -0.016_864_118_442_875,
    0.026_748_757_410_810,
];
const ANALYSIS_HIGH: [f64; 4] = [
    1.115_087_052_457,
    -0.591_271_763_114_250,
    -0.057_543_526_228_500,
    0.091_271_763_114_250,
];

/// 1D_FILTD9-7I (F.4.8.2, Formula F-11) spreads a lone sample over its
/// neighbours by the analysis filters' impulse responses (Table J.1): a
/// low-pass coefficient takes the low-pass filter's tap at its distance
/// from the sample, a high-pass one the high-pass filter's.
#[test]
fn the_97_analyses_by_its_filters_impulse_responses() {
    const N: usize = 20;
    for i0 in 0..2usize {
        for place in [10usize, 11] {
            let r = rect(i0 as u32, 0, N as u32, 1);
            let f = scales(r, 1);
            // The places of the coefficients: the even ones, then the odd.
            let places = (0..N / 2)
                .map(|j| 2 * j + 2 * i0)
                .chain((0..N / 2).map(|j| 2 * j + 1));
            let mut double = [0.0f64; N];
            double[place - i0] = 1.0;
            Forward::default()
                .run(Level::new(), &mut double, r, 1)
                .unwrap();
            let mut single = [0.0f32; N];
            single[place - i0] = 1.0;
            Forward::default()
                .run(Level::new(), &mut single, r, 1)
                .unwrap();
            for (j, k) in places.enumerate() {
                let taps = if k % 2 == 0 {
                    &ANALYSIS_LOW[..]
                } else {
                    &ANALYSIS_HIGH[..]
                };
                let w = taps.get(k.abs_diff(place)).copied().unwrap_or(0.0);
                let (d, s) = (double[j] * f[j], f64::from(single[j]) * f[j]);
                assert!((d - w).abs() < 1e-12, "i0 {i0}, place {k}: {d} against {w}");
                assert!((s - w).abs() < 1e-6, "i0 {i0}, place {k}: {s} against {w}");
            }
        }
    }
}

/// 2D_SD (F.4.2) twice over the source samples of the worked example
/// (Table J.3) gives the 5-3 subbands of Tables J.11 to J.17.
#[test]
fn the_53_decomposes_annex_js_worked_example() {
    let want = J4_53.plane();
    macro_rules! check {
        ($t:ty) => {
            let mut plane: Vec<$t> = J3
                .iter()
                .flatten()
                .map(|&v| <$t>::try_from(v).unwrap())
                .collect();
            Forward::default()
                .run(Level::new(), &mut plane, rect(0, 0, 13, 17), 2)
                .unwrap();
            let got: Vec<i32> = plane.iter().map(|&v| i32::try_from(v).unwrap()).collect();
            assert_eq!(got, want);
        };
    }
    check!(i16);
    check!(i32);
    check!(i64);
}

/// 2D_SD twice over the source samples of the worked example (Table J.3)
/// gives, rounded to the nearest integer, the 9-7 subbands of Tables J.4
/// to J.10.
#[test]
fn the_97_decomposes_annex_js_worked_example() {
    let want = J4_97.plane();
    let r = rect(0, 0, 13, 17);
    let f = scales(r, 2);
    macro_rules! check {
        ($t:ty) => {
            let mut plane: Vec<$t> = J3
                .iter()
                .flatten()
                .map(|&v| <$t>::from(i16::try_from(v).unwrap()))
                .collect();
            Forward::default()
                .run(Level::new(), &mut plane, r, 2)
                .unwrap();
            let got: Vec<i32> = plane
                .iter()
                .zip(&f)
                .map(|(&v, &f)| (f64::from(v) * f).round() as i32)
                .collect();
            assert_eq!(got, want);
        };
    }
    check!(f32);
    check!(f64);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn the_53_matches_the_reference_exactly((rect, px) in plane(), levels in 0u8..=6) {
        let mut got: Vec<i16> = px.iter().map(|&v| v - 128).collect();
        Forward::default().run(Level::new(), &mut got, rect, levels).unwrap();
        let mut want: Vec<i32> = px.iter().map(|&v| i32::from(v) - 128).collect();
        reference(&mut want, rect, levels, analyse_53);
        let got: Vec<i32> = got.iter().map(|&v| i32::from(v)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn the_53_in_32_bits_matches_the_reference_exactly((rect, px) in plane(), levels in 0u8..=6, shift in 0u32..15) {
        // Samples of up to 23 bits.
        let mut got: Vec<i32> = px.iter().map(|&v| (i32::from(v) - 128) << shift).collect();
        let mut want = got.clone();
        Forward::default().run(Level::new(), &mut got, rect, levels).unwrap();
        reference(&mut want, rect, levels, analyse_53);
        prop_assert_eq!(got, want);
    }

    #[test]
    fn the_97_matches_the_reference((rect, px) in plane(), levels in 0u8..=6) {
        let mut got: Vec<f32> = px.iter().map(|&v| f32::from(v) - 128.0).collect();
        Forward::default().run(Level::new(), &mut got, rect, levels).unwrap();
        let mut want: Vec<f64> = px.iter().map(|&v| f64::from(v) - 128.0).collect();
        reference(&mut want, rect, levels, analyse_97);
        let f = scales(rect, levels);
        for (i, ((&g, &want), &f)) in got.iter().zip(&want).zip(&f).enumerate() {
            let g = f64::from(g) * f;
            prop_assert!((g - want).abs() < 2e-3, "sample {i}: {g} against {want}");
        }
    }
}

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

/// A sample type's scalar kernels, which the model runs on.
trait Scalar: Lifting + PartialEq + std::fmt::Debug {
    fn scalar_step(which: usize, x: &mut [Self], a: &[Self], b: &[Self]);
    /// The sample's bits, so that floating-point samples compare to the
    /// bit.
    fn bits(self) -> u64;
}

impl Scalar for f32 {
    fn scalar_step(which: usize, x: &mut [f32], a: &[f32], b: &[f32]) {
        kernels::lift_f32(x, a, b, LIFT[which]);
    }
    fn bits(self) -> u64 {
        u64::from(self.to_bits())
    }
}

impl Scalar for f64 {
    fn scalar_step(which: usize, x: &mut [f64], a: &[f64], b: &[f64]) {
        let c = [
            kernels::ALPHA_64,
            kernels::BETA_64,
            kernels::GAMMA_64,
            kernels::DELTA_64,
        ][which];
        kernels::lift_f64(x, a, b, c);
    }
    fn bits(self) -> u64 {
        self.to_bits()
    }
}

macro_rules! scalar_53 {
    ($t:ty, $predict:ident, $update:ident) => {
        impl Scalar for $t {
            fn scalar_step(which: usize, x: &mut [$t], a: &[$t], b: &[$t]) {
                if which == 0 {
                    kernels::$predict(x, a, b);
                } else {
                    kernels::$update(x, a, b);
                }
            }
            fn bits(self) -> u64 {
                self as u64
            }
        }
    };
}
scalar_53!(i16, predict_i16, update_i16);
scalar_53!(i32, predict_i32, update_i32);
scalar_53!(i64, predict_i64, update_i64);

/// The transform as a pass over a level for each step, the columns of a
/// level and then its rows, by the scalar kernels: as the transform was
/// made before it went down a level's rows once, and what it must give to
/// the bit.
fn by_passes<T: Scalar>(plane: &mut [T], rect: Rect, levels: u8) {
    let width = rect.width() as usize;
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        columns_by_passes(plane, width, rw, rh, r.y0 % 2 == 1);
        for y in 0..rh {
            row_by_passes(&mut plane[y * width..y * width + rw], r.x0 % 2 == 1);
        }
    }
}

fn row_by_passes<T: Scalar>(row: &mut [T], odd: bool) {
    let n = row.len();
    if n < 2 {
        if odd && n == 1 {
            row[0] = row[0].double();
        }
        return;
    }
    let (nl, nh) = halves(n, odd);
    let o = usize::from(odd);
    let (mut lo, mut hi) = (vec![T::default(); nl + 2], vec![T::default(); nh + 2]);
    if odd {
        kernels::split(row, &mut hi[1..=nh], &mut lo[1..=nl]);
    } else {
        kernels::split(row, &mut lo[1..=nl], &mut hi[1..=nh]);
    }
    for (which, &high) in T::STEPS.iter().enumerate() {
        lo[0] = lo[1];
        lo[nl + 1] = lo[nl];
        hi[0] = hi[1];
        hi[nh + 1] = hi[nh];
        if high {
            let (a, b) = (&lo[1 - o..1 - o + nh], &lo[2 - o..2 - o + nh]);
            T::scalar_step(which, &mut hi[1..=nh], a, b);
        } else {
            let (a, b) = (&hi[o..o + nl], &hi[1 + o..1 + o + nl]);
            T::scalar_step(which, &mut lo[1..=nl], a, b);
        }
    }
    row[..nl].copy_from_slice(&lo[1..=nl]);
    row[nl..].copy_from_slice(&hi[1..=nh]);
}

fn columns_by_passes<T: Scalar>(plane: &mut [T], width: usize, rw: usize, rh: usize, odd: bool) {
    if rh < 2 {
        if odd && rh == 1 {
            for v in &mut plane[..rw] {
                *v = v.double();
            }
        }
        return;
    }
    let (nl, nh) = halves(rh, odd);
    let o = usize::from(odd);
    let (mut lo, mut hi) = (vec![T::default(); nl * rw], vec![T::default(); nh * rw]);
    for y in 0..rh {
        let src = &plane[y * width..y * width + rw];
        let dst = if (y + o) % 2 == 0 {
            &mut lo[y / 2 * rw..(y / 2 + 1) * rw]
        } else {
            &mut hi[y / 2 * rw..(y / 2 + 1) * rw]
        };
        dst.copy_from_slice(src);
    }
    let r = |i: usize| i * rw..(i + 1) * rw;
    for (which, &high) in T::STEPS.iter().enumerate() {
        if high {
            for i in 0..nh {
                let a = i.saturating_sub(o).min(nl - 1);
                let b = (i + 1 - o).min(nl - 1);
                T::scalar_step(which, &mut hi[r(i)], &lo[r(a)], &lo[r(b)]);
            }
        } else {
            for i in 0..nl {
                let a = (i + o).saturating_sub(1).min(nh - 1);
                let b = (i + o).min(nh - 1);
                T::scalar_step(which, &mut lo[r(i)], &hi[r(a)], &hi[r(b)]);
            }
        }
    }
    for i in 0..nl {
        plane[i * width..i * width + rw].copy_from_slice(&lo[r(i)]);
    }
    for i in 0..nh {
        let y = nl + i;
        plane[y * width..y * width + rw].copy_from_slice(&hi[r(i)]);
    }
}

/// The rows of planes `width` samples wide, as a streamed transform reads
/// them in: the first tile-component's from the first.
struct Rows<'a, T>(Vec<&'a [T]>, usize);

impl<T: Copy> Feed<T> for Rows<'_, T> {
    fn rows<S: Simd>(&self, _: S, y: usize, rows: Each<&mut [T]>) {
        for (out, plane) in rows.into_iter().flatten().zip(&self.0) {
            out.copy_from_slice(&plane[y * self.1..][..out.len()]);
        }
    }
}

/// Runs the transform at every instruction set level on `px`, in place and
/// streamed from its rows, and checks it against [`by_passes`], sample by
/// sample to the bit. The streamed transform writes every sample of its
/// plane: it starts from a plane of the samples, and from one of zeros.
/// Three tile-components streamed together, `px` between two others,
/// are each transformed as alone.
fn check_against_passes<T: Scalar>(px: &[T], rect: Rect, levels: u8) -> Result<(), String> {
    let mut want = px.to_vec();
    by_passes(&mut want, rect, levels);
    let others = [px.iter().rev().copied().collect::<Vec<T>>(), {
        let mut v = px.to_vec();
        v.rotate_left(px.len() / 3);
        v
    }];
    let wants = others.clone().map(|mut v| {
        by_passes(&mut v, rect, levels);
        v
    });
    let mut forward = Forward::default();
    let mut joint = [Forward::default(), Forward::default(), Forward::default()];
    let width = rect.width() as usize;
    let differs = |got: &[T], want: &[T], how: &str, level: Level| {
        (0..got.len())
            .find(|&i| got[i].bits() != want[i].bits())
            .map(|i| {
                format!(
                    "{level:?}, {rect:?}, {levels} levels, {how}: sample {i} is {:?}, not {:?}",
                    got[i], want[i]
                )
            })
    };
    for level in self::levels() {
        let mut got = px.to_vec();
        forward.run(level, &mut got, rect, levels).unwrap();
        let mut streamed = px.to_vec();
        let rows = Rows(vec![px], width);
        stream(
            level,
            one(&mut forward),
            &rows,
            one(&mut *streamed),
            rect,
            levels,
        )
        .unwrap();
        let mut fresh = vec![T::default(); px.len()];
        stream(
            level,
            one(&mut forward),
            &rows,
            one(&mut *fresh),
            rect,
            levels,
        )
        .unwrap();
        for (how, got) in [("in place", got), ("streamed", streamed), ("fresh", fresh)] {
            if let Some(e) = differs(&got, &want, how, level) {
                return Err(e);
            }
        }
        let rows = Rows(vec![&*others[0], px, &*others[1]], width);
        let mut planes = [px.to_vec(), vec![T::default(); px.len()], px.to_vec()];
        let [f0, f1, f2] = &mut joint;
        let [p0, p1, p2] = &mut planes;
        let forwards = [Some(f0), Some(f1), Some(f2), None];
        let each = [Some(&mut **p0), Some(&mut **p1), Some(&mut **p2), None];
        stream(level, forwards, &rows, each, rect, levels).unwrap();
        for (got, want) in planes.iter().zip([&wants[0], &want, &wants[1]]) {
            if let Some(e) = differs(got, want, "three together", level) {
                return Err(e);
            }
        }
    }
    // None holds more than an encode counts for it, but for the few
    // samples a vector's least room may add to each of its four buffers.
    let counted = (working_samples(rect, levels) + 16) * size_of::<T>() as u64;
    for f in [&forward].into_iter().chain(&joint) {
        if f.held() > counted {
            return Err(format!(
                "{rect:?}, {levels} levels: {} bytes held, {counted} counted",
                f.held()
            ));
        }
    }
    Ok(())
}

/// Pseudo-random samples from -255 to 255, from `seed`.
fn noise(n: usize, seed: u64) -> Vec<i32> {
    let mut s = seed | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % 511) as i32 - 255
        })
        .collect()
}

/// Every region up to 20 by 20 on either parity of each axis, at every
/// level count up to 6: one row and one column, the steps' reflections at
/// both ends, the ring's turns where no row is reflected, and the
/// kernels' scalar ends.
#[test]
fn every_small_region_is_transformed_as_by_passes() {
    for (w, h) in (1u32..=20).flat_map(|w| (1u32..=20).map(move |h| (w, h))) {
        for (x0, y0) in [(0, 0), (1, 0), (0, 1), (1, 1), (6, 3)] {
            let r = rect(x0, y0, w, h);
            let px = noise((w * h) as usize, u64::from(w * 31 + h));
            for levels in 0..=6 {
                let ints: Vec<i16> = px.iter().map(|&v| v as i16).collect();
                check_against_passes(&ints, r, levels).unwrap();
                let floats: Vec<f32> = px.iter().map(|&v| v as f32).collect();
                check_against_passes(&floats, r, levels).unwrap();
            }
        }
    }
}

/// The types past 16 bits, which share the ring and its turns with the
/// others but not their vector kernels.
#[test]
fn the_wide_types_are_transformed_as_by_passes() {
    for (w, h) in [(1, 9), (9, 1), (7, 13), (13, 7), (33, 40), (40, 33)] {
        for (x0, y0) in [(0, 0), (1, 1), (0, 1)] {
            let r = rect(x0, y0, w, h);
            let px = noise((w * h) as usize, u64::from(w + h));
            for levels in [1, 3, 6] {
                let ints: Vec<i32> = px.iter().map(|&v| v << 12).collect();
                check_against_passes(&ints, r, levels).unwrap();
                let longs: Vec<i64> = px.iter().map(|&v| i64::from(v) << 40).collect();
                check_against_passes(&longs, r, levels).unwrap();
                let doubles: Vec<f64> = px.iter().map(|&v| f64::from(v) / 3.0).collect();
                check_against_passes(&doubles, r, levels).unwrap();
            }
        }
    }
}

/// A large region's rows hold several of each vector width, and its
/// levels start on both parities: a row's vectors and its scalar end, on
/// samples across all of 16 bits, where the 5/3 wraps.
#[test]
fn a_large_region_is_transformed_as_by_passes() {
    for (x0, y0, w, h) in [(0, 0, 131, 97), (3, 5, 97, 131), (1, 0, 64, 64)] {
        let r = rect(x0, y0, w, h);
        let px = noise((w * h) as usize, 7);
        let ints: Vec<i16> = px.iter().map(|&v| (v * 129) as i16).collect();
        check_against_passes(&ints, r, 5).unwrap();
        let floats: Vec<f32> = px.iter().map(|&v| v as f32 * 0.37).collect();
        check_against_passes(&floats, r, 5).unwrap();
    }
}

/// The two steps of 1D_FILTD5-3R (Formulae F-9 and F-10) at every level,
/// on the line 11, 4, 3, 3, -10 at an even place, repeated.
#[test]
fn the_53_steps_are_formulae_f9_and_f10() {
    let rep = |v: [i16; 3]| -> Vec<i16> { v.iter().cycle().take(70).copied().collect() };
    for level in levels() {
        let mut odd = rep([4, 3, 4]);
        let (a, b) = (rep([11, 3, 11]), rep([3, -10, 3]));
        dispatch!(level, simd => step_i16(simd, false, &mut odd, &a, &b));
        assert_eq!(odd, rep([-3, 7, -3]), "{level:?}");
        let mut even = rep([11, 3, -10]);
        let (a, b) = (rep([-3, -3, 7]), rep([-3, 7, 7]));
        dispatch!(level, simd => step_i16(simd, true, &mut even, &a, &b));
        assert_eq!(even, rep([10, 4, -6]), "{level:?}");
    }
}

fn floats(n: usize) -> impl Strategy<Value = Vec<f32>> {
    proptest::collection::vec(-5000.0f32..5000.0, n)
}

fn shorts(n: usize) -> impl Strategy<Value = Vec<i16>> {
    proptest::collection::vec(any::<i16>(), n)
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
            dispatch!(level, simd => lift_f32(simd, &mut got, &a, &b, c));
            prop_assert_eq!(bits(&got), bits(&want), "{:?}", level);
        }
    }

    #[test]
    fn the_53_steps_match_their_scalar_form(
        (x, a, b) in (0usize..70).prop_flat_map(|n| (shorts(n), shorts(n + 3), shorts(n + 1)))
    ) {
        for update in [false, true] {
            let mut want = x.clone();
            if update {
                kernels::update_i16(&mut want, &a, &b);
            } else {
                kernels::predict_i16(&mut want, &a, &b);
            }
            for level in levels() {
                let mut got = x.clone();
                dispatch!(level, simd => step_i16(simd, update, &mut got, &a, &b));
                prop_assert_eq!(&got, &want, "{:?}", level);
            }
        }
    }

    #[test]
    fn splitting_matches_its_scalar_form(
        line in (0usize..100).prop_flat_map(shorts),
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
            dispatch!(level, simd => split_i16(simd, &line, &mut l, &mut h));
            prop_assert_eq!(&l, &lo, "{:?}", level);
            prop_assert_eq!(&h, &hi, "{:?}", level);
            let (mut l, mut h) = (vec![0.0; fnl], vec![0.0; fnh]);
            dispatch!(level, simd => split_f32(simd, &fline, &mut l, &mut h));
            prop_assert_eq!(bits(&l), bits(&flo), "{:?}", level);
            prop_assert_eq!(bits(&h), bits(&fhi), "{:?}", level);
        }
    }

    #[test]
    fn the_transform_matches_a_pass_for_each_step(
        (x0, y0, w, h) in (0u32..9, 0u32..9, 1u32..90, 1u32..90),
        levels in 0u8..=6,
        seed: u64,
    ) {
        let r = rect(x0, y0, w, h);
        let px = noise((w * h) as usize, seed);
        let ints: Vec<i16> = px.iter().map(|&v| (v * 97) as i16).collect();
        prop_assert_eq!(check_against_passes(&ints, r, levels), Ok(()));
        let floats: Vec<f32> = px.iter().map(|&v| v as f32 * 0.5).collect();
        prop_assert_eq!(check_against_passes(&floats, r, levels), Ok(()));
    }
}
