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
