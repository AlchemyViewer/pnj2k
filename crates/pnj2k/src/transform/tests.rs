use super::*;
use proptest::prelude::*;

/// The forward 5/3 (1D_SD, F.4.6; 1D_FILTD5-3R, F.4.8.1), for round trips.
pub(crate) fn analyse_53(x: &[i32], i0: u32) -> Vec<i32> {
    let n = x.len();
    if n == 1 {
        return vec![if i0 % 2 == 1 { 2 * x[0] } else { x[0] }];
    }
    let mut e = Vec::new();
    extend(x, &mut e);
    let len = e.len();
    for j in 1..len - 1 {
        if !is_even(i0, j) {
            e[j] -= (e[j - 1] + e[j + 1]) >> 1;
        }
    }
    for j in 2..len - 2 {
        if is_even(i0, j) {
            e[j] += (e[j - 1] + e[j + 1] + 2) >> 2;
        }
    }
    e[MARGIN..MARGIN + n].to_vec()
}

/// The forward 9/7 (1D_SD, F.4.6; 1D_FILTD9-7I, F.4.8.2).
pub(crate) fn analyse_97(x: &[f64], i0: u32) -> Vec<f64> {
    let n = x.len();
    if n == 1 {
        return vec![if i0 % 2 == 1 { 2.0 * x[0] } else { x[0] }];
    }
    let mut e = Vec::new();
    extend(x, &mut e);
    let len = e.len();
    let step = |e: &mut Vec<f64>, even: bool, from: usize, c: f64| {
        for j in from..len - from {
            if is_even(i0, j) == even {
                e[j] += c * (e[j - 1] + e[j + 1]);
            }
        }
    };
    step(&mut e, false, 1, ALPHA);
    step(&mut e, true, 2, BETA);
    step(&mut e, false, 3, GAMMA);
    step(&mut e, true, 4, DELTA);
    for (j, v) in e.iter_mut().enumerate() {
        *v *= if is_even(i0, j) { 1.0 / K } else { K };
    }
    e[MARGIN..MARGIN + n].to_vec()
}

proptest! {
    #[test]
    fn the_53_inverts_exactly(x in proptest::collection::vec(-5000i32..5000, 1..40), i0 in 0u32..7) {
        let mut y = analyse_53(&x, i0);
        let mut ext = Vec::new();
        i32::synthesize(&mut y, i0, &mut ext);
        prop_assert_eq!(&y, &x);
        let mut wide: Vec<i64> = analyse_53(&x, i0).iter().map(|&v| i64::from(v)).collect();
        i64::synthesize(&mut wide, i0, &mut Vec::new());
        prop_assert!(wide.iter().zip(&x).all(|(&a, &b)| a == i64::from(b)));
    }

    #[test]
    fn the_97_inverts_closely(x in proptest::collection::vec(-255.0f64..255.0, 1..40), i0 in 0u32..7) {
        let mut y = analyse_97(&x, i0);
        f64::synthesize(&mut y, i0, &mut Vec::new());
        for (a, b) in y.iter().zip(&x) {
            prop_assert!((a - b).abs() < 1e-9, "{a} vs {b}");
        }
        let mut single: Vec<f32> = analyse_97(&x, i0).iter().map(|&v| v as f32).collect();
        f32::synthesize(&mut single, i0, &mut Vec::new());
        for (a, b) in single.iter().zip(&x) {
            prop_assert!((f64::from(*a) - b).abs() < 1e-3);
        }
    }
}

/// The whole-plane 5/3 wraps as the line-based kernels do, rather than
/// overflowing, on samples at the ends of its type's range, as hostile
/// code-blocks give it.
#[test]
fn the_53_wraps_at_the_ends_of_its_range() {
    macro_rules! check {
        ($t:ty) => {
            let line = [
                <$t>::MAX,
                <$t>::MIN,
                <$t>::MAX - 1,
                <$t>::MAX,
                <$t>::MIN + 1,
                -1,
                <$t>::MAX,
            ];
            for i0 in 0..2 {
                // The lifting steps as the line-based kernels take them.
                let mut e = Vec::new();
                extend(&line, &mut e);
                let len = e.len();
                for j in 1..len - 1 {
                    if is_even(i0, j) {
                        let s = e[j - 1].wrapping_add(e[j + 1]).wrapping_add(2) >> 2;
                        e[j] = e[j].wrapping_sub(s);
                    }
                }
                for j in 2..len - 2 {
                    if !is_even(i0, j) {
                        e[j] = e[j].wrapping_add(e[j - 1].wrapping_add(e[j + 1]) >> 1);
                    }
                }
                let mut got = line.to_vec();
                <$t>::synthesize(&mut got, i0, &mut Vec::new());
                assert_eq!(got, e[MARGIN..MARGIN + line.len()]);
            }
        };
    }
    check!(i32);
    check!(i64);
}

#[test]
fn the_97_keeps_a_constant_signal() {
    // A constant signal's low band is the constant and its high band zero.
    for i0 in 0..2 {
        let mut y: Vec<f64> = (0..9)
            .map(|j| if (i0 + j) % 2 == 0 { 7.0 } else { 0.0 })
            .collect();
        f64::synthesize(&mut y, i0, &mut Vec::new());
        assert!(y.iter().all(|v| (v - 7.0).abs() < 1e-9), "{y:?}");
    }
}

#[test]
fn reflection_is_whole_sample_symmetric() {
    let r: Vec<i64> = (-4..8).map(|i| reflect(i, 0, 4)).collect();
    assert_eq!(r, [2, 3, 2, 1, 0, 1, 2, 3, 2, 1, 0, 1]);
    assert_eq!(reflect(-3, 0, 2), 1);
    let r: Vec<i64> = (1..9).map(|i| reflect(i, 3, 6)).collect();
    assert_eq!(r, [5, 4, 3, 4, 5, 4, 3, 4]);
}

#[test]
fn a_level_interleaves_by_absolute_parity() {
    // One level over x 1..4, y 0..1: positions 1 and 3 are high, 2 low.
    let ll = BandBuf {
        x0: 1,
        y0: 0,
        width: 1,
        height: 1,
        data: &[10],
    };
    let hl = BandBuf {
        x0: 0,
        y0: 0,
        width: 2,
        height: 1,
        data: &[0, 0],
    };
    let empty = BandBuf {
        x0: 0,
        y0: 0,
        width: 0,
        height: 0,
        data: &[],
    };
    let mut out = Vec::new();
    synthesize_level(
        &ll,
        &hl,
        &empty,
        &empty,
        (1, 0, 4, 1),
        &mut out,
        &mut Vec::new(),
        &mut Vec::new(),
    );
    assert_eq!(out, [10, 10, 10]);
}

/// 1D_FILTR5-3R (F.3.8.1, Formulae F-5 and F-6) over the extension of
/// Formula F-4, on a line starting at an even place and at an odd one; the
/// forward helper takes each result back (Formulae F-9 and F-10).
#[test]
fn the_53_synthesises_a_line_worked_from_its_formulae() {
    let y = [10, -3, 4, 7, -6];
    for (i0, x) in [(0, [11, 4, 3, 3, -10]), (1, [3, -7, 4, 7, 1])] {
        let mut narrow = y;
        i32::synthesize(&mut narrow, i0, &mut Vec::new());
        assert_eq!(narrow, x, "i0 {i0}");
        let mut wide = y.map(i64::from);
        i64::synthesize(&mut wide, i0, &mut Vec::new());
        assert_eq!(wide, x.map(i64::from), "i0 {i0}");
        assert_eq!(analyse_53(&x, i0), y, "i0 {i0}");
    }
}

/// 1D_SR on a line of one sample (F.3.6): the sample at an even place, half
/// of it at an odd one; 1D_SD (F.4.6) doubles it there.
#[test]
fn a_lone_sample_is_kept_at_an_even_place_and_halved_at_an_odd_one() {
    macro_rules! check {
        ($t:ty, $even:expr, $odd:expr, $half:expr) => {
            for i0 in [0, 2] {
                let mut line: [$t; 1] = [$even];
                <$t>::synthesize(&mut line, i0, &mut Vec::new());
                assert_eq!(line, [$even]);
            }
            for i0 in [1, 3] {
                let mut line: [$t; 1] = [$odd];
                <$t>::synthesize(&mut line, i0, &mut Vec::new());
                assert_eq!(line, [$half]);
            }
        };
    }
    check!(i32, 7, 6, 3);
    check!(i64, 7, 6, 3);
    check!(f32, 7.0, 5.0, 2.5);
    check!(f64, 7.0, 5.0, 2.5);
    assert_eq!(analyse_53(&[7], 0), [7]);
    assert_eq!(analyse_53(&[3], 1), [6]);
    assert_eq!(analyse_97(&[7.0], 0), [7.0]);
    assert_eq!(analyse_97(&[2.5], 1), [5.0]);
}

/// 2D_SR (F.3.2) on a region one sample wide at an odd place across: its
/// rows are lone high-pass samples, halved (F.3.6), and its column is then
/// synthesised by Formulae F-5 and F-6.
#[test]
fn a_level_one_sample_wide_at_an_odd_place_halves_its_rows() {
    fn band(data: &[i32]) -> BandBuf<'_, i32> {
        BandBuf {
            x0: 0,
            y0: 0,
            width: u32::from(!data.is_empty()),
            height: data.len() as u32,
            data,
        }
    }
    let run = |hl: &[i32], hh: &[i32], region| {
        let mut out = Vec::new();
        synthesize_level(
            &band(&[]),
            &band(hl),
            &band(&[]),
            &band(hh),
            region,
            &mut out,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        out
    };
    assert_eq!(run(&[20, -12], &[6], (1, 0, 2, 3)), [8, 3, -8]);
    assert_eq!(run(&[6], &[], (1, 0, 2, 1)), [3]);
    assert_eq!(run(&[], &[12], (1, 1, 2, 2)), [3]);
}

/// The lifting parameters and K, digit for digit (Table F.4).
#[test]
fn the_lifting_parameters_are_table_f4s() {
    assert_eq!(ALPHA.to_string(), "-1.586134342059924");
    assert_eq!(BETA.to_string(), "-0.052980118572961");
    assert_eq!(GAMMA.to_string(), "0.882911075530934");
    assert_eq!(DELTA.to_string(), "0.443506852043971");
    assert_eq!(K.to_string(), "1.230174104914001");
}

/// The 9-7 synthesis filters' impulse responses (Table J.2), from the
/// centre tap outwards.
pub(crate) const SYNTHESIS_LOW: [f64; 4] = [
    1.115_087_052_457,
    0.591_271_763_114_250,
    -0.057_543_526_228_500,
    -0.091_271_763_114_250,
];
pub(crate) const SYNTHESIS_HIGH: [f64; 5] = [
    0.602_949_018_236_360,
    -0.266_864_118_442_875,
    -0.078_223_266_528_990,
    0.016_864_118_442_875,
    0.026_748_757_410_811,
];

/// 1D_FILTR9-7I (F.3.8.2, Formula F-7) gives a lone low-pass or high-pass
/// sample the synthesis filters' impulse responses (Table J.2), on a line
/// starting at an even place and at an odd one.
#[test]
fn the_97_synthesises_its_filters_impulse_responses() {
    for i0 in 0..2u32 {
        for (place, taps) in [(8, &SYNTHESIS_LOW[..]), (9, &SYNTHESIS_HIGH[..])] {
            let at = place - i0 as usize;
            let want: Vec<f64> = (0..18usize)
                .map(|j| taps.get(j.abs_diff(at)).copied().unwrap_or(0.0))
                .collect();
            let mut double = vec![0.0f64; 18];
            double[at] = 1.0;
            f64::synthesize(&mut double, i0, &mut Vec::new());
            for (j, (g, w)) in double.iter().zip(&want).enumerate() {
                assert!(
                    (g - w).abs() < 1e-12,
                    "i0 {i0}, sample {j}: {g} against {w}"
                );
            }
            let mut single = vec![0.0f32; 18];
            single[at] = 1.0;
            f32::synthesize(&mut single, i0, &mut Vec::new());
            for (j, (g, w)) in single.iter().zip(&want).enumerate() {
                assert!(
                    (f64::from(*g) - w).abs() < 1e-6,
                    "i0 {i0}, sample {j}: {g} against {w}"
                );
            }
        }
    }
}

/// The source tile-component samples of the worked example of J.4
/// (Table J.3), 13 wide and 17 high.
pub(crate) const J3: [[i32; 13]; 17] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
    [1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
    [2, 2, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
    [3, 3, 3, 4, 5, 5, 6, 7, 8, 9, 10, 11, 12],
    [4, 4, 4, 5, 5, 6, 7, 8, 8, 9, 10, 11, 12],
    [5, 5, 5, 5, 6, 7, 7, 8, 9, 10, 11, 12, 13],
    [6, 6, 6, 6, 7, 7, 8, 9, 10, 10, 11, 12, 13],
    [7, 7, 7, 7, 8, 8, 9, 9, 10, 11, 12, 13, 13],
    [8, 8, 8, 8, 8, 9, 10, 10, 11, 12, 12, 13, 14],
    [9, 9, 9, 9, 9, 10, 10, 11, 12, 12, 13, 14, 15],
    [10, 10, 10, 10, 10, 11, 11, 12, 12, 13, 14, 14, 15],
    [11, 11, 11, 11, 11, 12, 12, 13, 13, 14, 14, 15, 16],
    [12, 12, 12, 12, 12, 13, 13, 13, 14, 15, 15, 16, 16],
    [13, 13, 13, 13, 13, 13, 14, 14, 15, 15, 16, 17, 17],
    [14, 14, 14, 14, 14, 14, 15, 15, 16, 16, 17, 17, 18],
    [15, 15, 15, 15, 15, 15, 16, 16, 17, 17, 18, 18, 19],
    [16, 16, 16, 16, 16, 16, 17, 17, 17, 18, 18, 19, 20],
];

/// The subbands of a two-level decomposition of [`J3`], row by row.
pub(crate) struct Bands {
    pub(crate) ll2: [[i32; 4]; 5],
    pub(crate) hl2: [[i32; 3]; 5],
    pub(crate) lh2: [[i32; 4]; 4],
    pub(crate) hh2: [[i32; 3]; 4],
    pub(crate) hl1: [[i32; 6]; 9],
    pub(crate) lh1: [[i32; 7]; 8],
    pub(crate) hh1: [[i32; 6]; 8],
}

impl Bands {
    /// The 13 by 17 plane with each subband in its corner: a level's
    /// low-pass band at the top left, HL to its right, LH below it.
    pub(crate) fn plane(&self) -> Vec<i32> {
        fn put<const W: usize, const H: usize>(
            plane: &mut [i32],
            (x0, y0): (usize, usize),
            band: &[[i32; W]; H],
        ) {
            for (y, row) in band.iter().enumerate() {
                plane[(y0 + y) * 13 + x0..][..W].copy_from_slice(row);
            }
        }
        let mut plane = vec![0; 13 * 17];
        put(&mut plane, (0, 0), &self.ll2);
        put(&mut plane, (4, 0), &self.hl2);
        put(&mut plane, (0, 5), &self.lh2);
        put(&mut plane, (4, 5), &self.hh2);
        put(&mut plane, (7, 0), &self.hl1);
        put(&mut plane, (0, 9), &self.lh1);
        put(&mut plane, (7, 9), &self.hh1);
        plane
    }
}

/// The 9-7 decomposition of [`J3`], rounded to the nearest integer
/// (Tables J.4 to J.10).
pub(crate) const J4_97: Bands = Bands {
    ll2: [
        [1, 4, 8, 11],
        [4, 5, 8, 11],
        [8, 9, 11, 13],
        [12, 12, 14, 16],
        [15, 15, 17, 18],
    ],
    hl2: [[0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0], [0, 0, 0]],
    lh2: [[0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]],
    hh2: [[-1, 0, 0], [0, -1, 0], [0, 0, 0], [0, 0, 0]],
    hl1: [
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
        [0, -1, 0, 0, 0, 0],
        [0, 0, 0, -1, 0, 0],
        [0, 0, 1, 1, 0, -1],
        [0, 0, 0, 0, 0, 0],
        [0, 0, -1, -1, -1, 0],
        [0, 0, 0, 0, 0, 0],
    ],
    lh1: [
        [0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, -1, 0, 0, 0],
        [0, 0, 0, 0, 0, 1, 1],
        [0, 0, 0, 0, -1, 1, 0],
        [0, 0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0, 0],
    ],
    hh1: [
        [-1, 0, 0, 0, 0, 0],
        [0, 0, -1, 0, 0, 0],
        [0, -1, 1, 0, 0, 0],
        [0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, -1, 0],
        [0, 0, 0, 0, 0, 0],
        [0, 0, -1, 0, -1, 1],
        [0, 0, 0, 0, -1, 0],
    ],
};

/// The 5-3 decomposition of [`J3`] (Tables J.11 to J.17).
pub(crate) const J4_53: Bands = Bands {
    ll2: [
        [0, 4, 8, 12],
        [4, 5, 8, 12],
        [8, 8, 11, 15],
        [12, 12, 14, 18],
        [16, 16, 18, 20],
    ],
    hl2: [[0, 0, 0], [0, 1, 0], [0, 1, 0], [0, 0, 1], [0, 0, 0]],
    lh2: [[0, 0, 0, 0], [0, 1, 1, 1], [0, 0, 0, 0], [0, 0, 0, 0]],
    hh2: [[-1, 0, 0], [0, -1, 0], [0, 1, 0], [0, 0, 0]],
    hl1: [
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
        [0, 1, 0, 1, 0, 0],
        [0, 0, 0, 0, -1, 1],
        [0, 0, 0, 0, 1, 1],
        [0, 0, 1, 1, 0, -1],
        [0, 0, 1, 0, 1, 1],
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
    ],
    lh1: [
        [0, 0, 0, 0, 0, 0, 0],
        [0, 0, 1, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 1, 1],
        [0, 0, 1, 0, 0, 1, 1],
        [0, 0, 0, 0, 1, 0, 2],
        [0, 0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, 1, 1, 0],
    ],
    hh1: [
        [0, 0, 0, 0, 0, 0],
        [0, 0, 0, 0, 0, 0],
        [0, 0, 1, 0, 1, 0],
        [0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, 0, 1],
        [0, 0, 0, 1, 0, 0],
        [0, 0, 0, 0, 0, 1],
        [0, 0, 0, 0, -1, 0],
    ],
};

/// Two levels of 2D_SR (F.3.2) of subbands at the grid's origin.
fn reconstruct<T: Coef + From<i32>>(bands: &Bands) -> Vec<T> {
    fn flat<T: From<i32>, const W: usize, const H: usize>(band: &[[i32; W]; H]) -> Vec<T> {
        band.iter().flatten().map(|&v| T::from(v)).collect()
    }
    fn band<T>(width: u32, data: &[T]) -> BandBuf<'_, T> {
        BandBuf {
            x0: 0,
            y0: 0,
            width,
            height: data.len() as u32 / width,
            data,
        }
    }
    let (ll2, hl2, lh2, hh2) = (
        flat::<T, 4, 5>(&bands.ll2),
        flat::<T, 3, 5>(&bands.hl2),
        flat::<T, 4, 4>(&bands.lh2),
        flat::<T, 3, 4>(&bands.hh2),
    );
    let (hl1, lh1, hh1) = (
        flat::<T, 6, 9>(&bands.hl1),
        flat::<T, 7, 8>(&bands.lh1),
        flat::<T, 6, 8>(&bands.hh1),
    );
    let (mut ll1, mut out) = (Vec::new(), Vec::new());
    let (mut line, mut ext) = (Vec::new(), Vec::new());
    synthesize_level(
        &band(4, &ll2),
        &band(3, &hl2),
        &band(4, &lh2),
        &band(3, &hh2),
        (0, 0, 7, 9),
        &mut ll1,
        &mut line,
        &mut ext,
    );
    synthesize_level(
        &band(7, &ll1),
        &band(6, &hl1),
        &band(7, &lh1),
        &band(6, &hh1),
        (0, 0, 13, 17),
        &mut out,
        &mut line,
        &mut ext,
    );
    out
}

/// Two levels of 2D_SR take the 5-3 subbands of the worked example
/// (Tables J.11 to J.17) back to its source samples (Table J.3).
#[test]
fn the_53_reconstructs_annex_js_worked_example() {
    let source: Vec<i32> = J3.iter().flatten().copied().collect();
    assert_eq!(reconstruct::<i32>(&J4_53), source);
    let wide: Vec<i64> = source.iter().map(|&v| i64::from(v)).collect();
    assert_eq!(reconstruct::<i64>(&J4_53), wide);
}
