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

/// The whole-plane 5/3 wraps as the line-based kernels in 32 bits do,
/// rather than overflowing, on samples at the ends of its type's range, as
/// hostile code-blocks give it.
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

/// The inverse irreversible colour transform's factors (Formulae G-12 to
/// G-14): red's and blue's digit for digit, and green's BT.601's, which
/// G-13 gives to five decimals (0.34413 and 0.71414, the one cut short
/// and the other rounded).
#[test]
fn the_colour_transforms_factors_are_formulae_g12_to_g14s() {
    assert_eq!(ICT_CR_R.to_string(), "1.402");
    assert_eq!(ICT_CB_G.to_string(), "0.3441362862010222");
    assert_eq!(ICT_CR_G.to_string(), "0.7141362862010221");
    assert_eq!(ICT_CB_B.to_string(), "1.772");
    assert!((ICT_CB_G - 0.344_13).abs() < 1e-5);
    assert!((ICT_CR_G - 0.714_14).abs() < 1e-5);
}

/// The forward irreversible colour transform the encoder takes in `f64`
/// is the decoder's inverse's exact inverse, their product the identity to
/// the precision of `f64` (RECONSTRUCT3-02: rounded to six decimals, it
/// was so only to about a millionth); and its factors are Formulae G-9 to
/// G-11's to within their last digit and a half (G-10 prints 0.16875 for
/// BT.601's 0.1687359).
#[test]
fn the_forward_colour_transform_undoes_the_inverse() {
    let inverse = [
        [1.0, 0.0, ICT_CR_R],
        [1.0, -ICT_CB_G, -ICT_CR_G],
        [1.0, ICT_CB_B, 0.0],
    ];
    for (i, row) in inverse.iter().enumerate() {
        for j in 0..3 {
            let product: f64 = row.iter().zip(&ICT_FORWARD).map(|(a, f)| a * f[j]).sum();
            let want = if i == j { 1.0 } else { 0.0 };
            assert!((product - want).abs() < 1e-15, "({i}, {j}): {product}");
        }
    }
    let printed = [
        [0.299, 0.587, 0.114],
        [-0.16875, -0.33126, 0.5],
        [0.5, -0.41869, -0.08131],
    ];
    for (row, printed) in ICT_FORWARD.iter().zip(printed) {
        for (&factor, digits) in row.iter().zip(printed) {
            assert!(
                (factor - digits).abs() < 1.5e-5,
                "{factor} against {digits}"
            );
        }
    }
}

/// A colour round trip at 32 bits through the 9/7's `f64` path, at a step
/// of a quarter of a code value, comes back within a few code values of
/// each sample, as the same image does without the colour transform: the
/// forward and inverse colour transforms undo each other. With both
/// rounded to six decimals (RECONSTRUCT3-02) the round trip was held only
/// to about a millionth of the range, thousands of code values where green
/// and blue lie far apart.
#[test]
fn a_32_bit_colour_round_trip_comes_back_within_its_step() {
    use crate::decode::Samples;
    use crate::encode::{ComponentRef, Components, Quantisation};
    use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Mode};

    let (w, h) = (24u32, 20u32);
    // Red and green up the range and blue down it, so that green and blue
    // lie far apart.
    let samples: Vec<Vec<i64>> = (0..3i64)
        .map(|c| {
            (0..i64::from(w * h))
                .map(|i| {
                    let v = (i * 8_191 + c * 131_071) % 977 * (1i64 << 32) / 977;
                    if c == 2 { (1i64 << 32) - 1 - v } else { v }
                })
                .collect()
        })
        .collect();
    let comps: Vec<ComponentRef<'_>> = samples
        .iter()
        .map(|s| ComponentRef::new(&**s, w, h, w as usize).precision(32, false))
        .collect();
    let mut worst = [0.0f64; 2];
    for (mct, worst) in [false, true].into_iter().zip(&mut worst) {
        let params = EncodeParams::builder()
            .reversible(false)
            .levels(2)
            .colour_transform(Some(mct))
            .quantisation(Quantisation::new().step(2f64.powi(-34)).guard_bits(2))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode_components(&Components::new(w, h, &comps))
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &DecodeRequest::new().float_planes(true))
            .unwrap();
        assert_eq!(planes.warnings(), []);
        for (c, (p, want)) in planes.planes().iter().zip(&samples).enumerate() {
            let Samples::F64(got) = p.samples() else {
                panic!("component {c} not decoded whole: {:?}", p.samples());
            };
            for (&g, &s) in got.iter().zip(want) {
                *worst = worst.max((g - s as f64).abs());
            }
        }
    }
    // The inverse transform adds up to 2.772 times a component's error in
    // blue (luma's and 1.772 times Cb's).
    assert!(worst[0] < 8.0, "without the colour transform: {worst:?}");
    assert!(worst[1] < 3.0 * 8.0, "with the colour transform: {worst:?}");
}

/// A tile of components past 16 bits is decoded whole, its colour
/// transform in `f64` ([`kernels::ict_pixel_f64`]): an image of three
/// 20-bit components coded with the 9/7 and the irreversible colour
/// transform at a fine step decodes to within a code value of each
/// sample, the encoder's forward transform (T.800 G.3.1) undone.
#[test]
fn a_tile_decoded_whole_takes_the_colour_transform_back() {
    use crate::decode::Samples;
    use crate::encode::{ComponentRef, Components, Quantisation};
    use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Mode};

    let (w, h) = (24u32, 20u32);
    let samples: Vec<Vec<i32>> = (0..3i32)
        .map(|c| {
            (0..w * h)
                .map(|i| (i as i32 * 7_919 + c * 104_729 + (i as i32 / 7) * 3_571) % (1 << 20))
                .collect()
        })
        .collect();
    let comps: Vec<ComponentRef<'_>> = samples
        .iter()
        .map(|s| ComponentRef::new(&**s, w, h, w as usize).precision(20, false))
        .collect();
    let params = EncodeParams::builder()
        .reversible(false)
        .levels(2)
        .colour_transform(Some(true))
        .quantisation(Quantisation::new().step(2f64.powi(-26)))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode_components(&Components::new(w, h, &comps))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &DecodeRequest::new().float_planes(true))
        .unwrap();
    assert_eq!(planes.warnings(), []);
    for (c, (p, want)) in planes.planes().iter().zip(&samples).enumerate() {
        let Samples::F64(got) = p.samples() else {
            panic!("component {c} not decoded whole: {:?}", p.samples());
        };
        let worst = got
            .iter()
            .zip(want)
            .map(|(&g, &s)| (g - f64::from(s)).abs())
            .fold(0.0, f64::max);
        assert!(worst < 1.0, "component {c}: {worst}");
    }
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

/// Packet header bits (T.800 B.10), with a zero stuffed after every 0xFF
/// byte.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    cur: u8,
    n: u8,
}

impl Bits {
    fn capacity(&self) -> u8 {
        if self.bytes.last() == Some(&0xFF) {
            7
        } else {
            8
        }
    }

    fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.cur = self.cur << 1 | (v >> i & 1) as u8;
            self.n += 1;
            if self.n == self.capacity() {
                self.bytes.push(self.cur);
                (self.cur, self.n) = (0, 0);
            }
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let cap = self.capacity();
            self.bytes.push(self.cur << (cap - self.n));
        }
        if self.bytes.last() == Some(&0xFF) {
            self.bytes.push(0);
        }
        self.bytes
    }
}

/// The packet of a precinct holding one code-block of one coefficient,
/// `value`, of a band of `mb` bit-planes (T.800 B.10, D): its header, then
/// the code-block's data, all its passes in one codeword segment. The
/// first cleanup pass makes the coefficient significant at its top bit and
/// each refinement pass after it gives one bit more. An empty packet where
/// `value` is 0.
fn one_coefficient_packet(value: i32, mb: u32) -> Vec<u8> {
    use crate::tier1::mq::{Context, encoder::MqEncoder};

    let mut header = Bits::default();
    let magnitude = value.unsigned_abs();
    if magnitude == 0 {
        header.bits(0, 1);
        return header.finish();
    }
    let planes = 32 - magnitude.leading_zeros();
    let mut mq = MqEncoder::new();
    // The zero-coding, sign, first and later refinement contexts of a
    // sample with no significant neighbours, at their first states.
    let (mut zc, mut sign, mut first, mut later) = (
        Context::new(4),
        Context::new(0),
        Context::new(0),
        Context::new(0),
    );
    mq.encode(&mut zc, 1);
    mq.encode(&mut sign, u32::from(value < 0));
    for plane in (0..planes - 1).rev() {
        let cx = if plane == planes - 2 {
            &mut first
        } else {
            &mut later
        };
        mq.encode(cx, magnitude >> plane & 1);
    }
    let body = mq.finish();
    let passes = 3 * planes - 2;
    // Not empty; included in this layer; the zero bit-planes; the passes
    // (Table B.4); the length, Lblock 3 plus as many bits as it needs.
    header.bits(0b11, 2);
    header.bits(1, mb - planes + 1);
    match passes {
        1 => header.bits(0, 1),
        2 => header.bits(0b10, 2),
        3..=5 => header.bits(0b1100 | (passes - 3), 4),
        6..=36 => header.bits(0b1_1110_0000 | (passes - 6), 9),
        _ => header.bits(0xFF80 | (passes - 37), 16),
    }
    let len = body.len() as u32;
    let base = 3 + passes.ilog2();
    let extra = (32 - len.leading_zeros()).saturating_sub(base);
    header.bits((1 << extra) - 1, extra);
    header.bits(0, 1);
    header.bits(len, base + extra);
    let mut packet = header.finish();
    packet.extend_from_slice(&body);
    packet
}

/// The packet of a precinct holding one HT code-block of one coefficient,
/// `value`, of a band of `mb` bit-planes: its header, then the block's one
/// HT cleanup segment, which codes the coefficient at the block's one
/// bit-plane and the bits of its magnitude above that in the block's zero
/// bit-planes (T.814 7.6), as many as it has, whether or not `mb` holds
/// them. An empty packet where `value` is 0.
fn one_coefficient_ht_packet(value: i32, mb: u32) -> Vec<u8> {
    use crate::codestream::block_style;
    use crate::encoder::block::Job;
    use crate::encoder::ht::{Coder, SET_VALUES, Sets};

    let mut header = Bits::default();
    let magnitude = value.unsigned_abs();
    if magnitude == 0 {
        header.bits(0, 1);
        return header.finish();
    }
    let planes = 32 - magnitude.leading_zeros();
    let data = [magnitude | u32::from(value < 0) << 31];
    let job = Job {
        data: &data,
        width: 1,
        height: 1,
        orient: crate::tile::Orient::Ll,
        planes,
        passes: 3 * planes - 2,
        reversible: true,
        frac: 0,
        stop: 0.0,
        weight: 1.0,
        style: block_style::HT,
    };
    let (mut out, mut passes, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    Coder::default().code(
        &job,
        false,
        Sets::EVERY,
        true,
        &mut out,
        &mut passes,
        &mut sets,
    );
    // The last set's cleanup segment, which codes every bit-plane.
    let last = &sets[SET_VALUES * (planes as usize - 1)..][..SET_VALUES];
    let body = &out[last[0] as usize..][..last[1] as usize];
    // Not empty; included in this layer; mb - 1 zero bit-planes; one pass;
    // the length, Lblock 3 plus as many bits as it needs.
    header.bits(0b11, 2);
    header.bits(1, mb);
    header.bits(0, 1);
    let len = body.len() as u32;
    let extra = (32 - len.leading_zeros()).saturating_sub(3);
    header.bits((1 << extra) - 1, extra);
    header.bits(0, 1);
    header.bits(len, 3 + extra);
    let mut packet = header.finish();
    packet.extend_from_slice(body);
    packet
}

/// A 2 by 1 image of 8-bit unsigned components, reversible with one
/// decomposition level, each component's low-pass and high-pass
/// coefficients those `coefficients` gives it, every band of `planes`
/// bit-planes (one guard bit, exponent `planes`): 14 is the most the 16-bit
/// 5/3 takes, and 27 the most the 32-bit one does at one level. Its
/// code-blocks are HT ones where `ht` says, in an HTJ2K codestream whose
/// magnitude bound, B 31 (T.814 A.3.7), holds magnitudes of 30 bits.
fn two_samples(coefficients: &[(i32, i32)], planes: u8, mct: bool, ht: bool) -> Vec<u8> {
    use crate::codestream::{RSIZ_HT, block_style, cap_body};

    let segment = |out: &mut Vec<u8>, code: u16, body: &[u8]| {
        out.extend_from_slice(&code.to_be_bytes());
        out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(body);
    };
    let n = coefficients.len() as u16;
    let mut b = vec![0xFF, 0x4F];
    let rsiz = if ht { RSIZ_HT } else { 0 };
    let mut siz = rsiz.to_be_bytes().to_vec();
    for v in [2u32, 1, 0, 0, 2, 1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&n.to_be_bytes());
    for _ in 0..n {
        siz.extend_from_slice(&[7, 1, 1]);
    }
    segment(&mut b, 0xFF51, &siz);
    if ht {
        segment(&mut b, 0xFF50, &cap_body(20));
    }
    // LRCP, one layer, the colour transform or none; one level, 64 by 64
    // code-blocks, HT or no style, the 5/3.
    let style = if ht { block_style::HT } else { 0 };
    segment(
        &mut b,
        0xFF52,
        &[0, 0, 0, 1, u8::from(mct), 1, 4, 4, style, 1],
    );
    let eps = planes << 3;
    segment(&mut b, 0xFF5C, &[1 << 5, eps, eps, eps, eps]);
    // The low-pass band's packets, then the first level's, whose HL band
    // alone has samples (the image is one row high).
    let mut data = Vec::new();
    for r in 0..2 {
        for &(low, high) in coefficients {
            let value = if r == 0 { low } else { high };
            data.extend(if ht {
                one_coefficient_ht_packet(value, planes.into())
            } else {
                one_coefficient_packet(value, planes.into())
            });
        }
    }
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((12 + 2 + data.len()) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1, 0xFF, 0x93]);
    b.extend_from_slice(&data);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// A codestream may give the 16-bit 5/3 coefficients whose synthesis
/// passes 16 bits, which no image's does. Low-pass 16383 and high-pass
/// -16383, each of 14 bit-planes, make the even sample 16383 + 8191 =
/// 24574 (Formula F-5) and the odd one -16383 + (24574 + 24574) / 2 =
/// 8191 (Formula F-6), whose sum of two samples passes 16 bits: both clamp
/// to 255, as the 32-bit path takes them, where a wrapping sum took the odd
/// sample to -24577 and 0. Through the reversible colour transform (G-6 to
/// G-8), with no luma, green is -(24574 + 24574) / 4 = -12287 at the first
/// pixel and -4095 at the second, and red and blue 12287 and 4096: each
/// pixel is 255, 0, 255, where a wrapping sum made the first white.
#[test]
fn a_16_bit_53_synthesis_past_16_bits_clamps_as_wider_samples_do() {
    two_samples_decode_to(
        14,
        false,
        &[
            (&[(16383, -16383)], false, &[255, 255]),
            (
                &[(0, 0), (16383, -16383), (16383, -16383)],
                true,
                &[255, 0, 255, 255, 0, 255],
            ),
        ],
    );
}

/// A case of [`two_samples_decode_to`]: each component's coefficients,
/// whether the colour transform joins them, and the pixels they decode to.
type TwoSamples<'a> = (&'a [(i32, i32)], bool, &'a [u8]);

/// Each case's [`two_samples`] of `planes` bit-planes, of HT code-blocks
/// where `ht` says, decoded to pixels and to planes.
fn two_samples_decode_to(planes: u8, ht: bool, cases: &[TwoSamples<'_>]) {
    use crate::decode::Samples;
    use crate::{Codestream, DecodeRequest, Decoder, Mode};

    for &(coefficients, mct, want) in cases {
        let data = two_samples(coefficients, planes, mct, ht);
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let mut decoder = Decoder::new();
        let image = decoder.decode(&cs, &data, &DecodeRequest::new()).unwrap();
        let case = format!("{coefficients:?}, colour transform {mct}");
        assert_eq!(image.as_u8(), Some(want), "pixels, {case}");
        assert!(image.warnings().is_empty(), "{:?}", image.warnings());
        let planes = decoder
            .decode_planes(&cs, &data, &DecodeRequest::new())
            .unwrap();
        let channels = coefficients.len();
        for (c, p) in planes.planes().iter().enumerate() {
            let Samples::I32(got) = p.samples() else {
                panic!("{:?}", p.samples());
            };
            let want: Vec<i32> = (0..2).map(|x| i32::from(want[x * channels + c])).collect();
            assert_eq!(got, &want, "component {c}, {case}");
        }
    }
}

/// A codestream may give an 8-bit component, say, coefficients of up to
/// 30 bit-planes, whose synthesis can pass 32 bits where no image's does.
/// Each decodes to the exact transform's samples clamped: of 27 bit-planes
/// through the 32-bit 5/3, which coefficients of that many cannot take past
/// 32 bits at one level with the colour transform, and of 30 through the
/// 64-bit one. The 32-bit 5/3 took 30 as well, and wrapped.
///
/// With M = 2^30 - 1, the most a coefficient of 30 bit-planes holds,
/// low-pass M and high-pass -M make the even sample M + (2^29 - 1) = 3 *
/// 2^29 - 2 (Formula F-5) and the odd one -M + 3 * 2^29 - 2 = 2^29 - 1
/// (Formula F-6), whose sum of two even samples passes 32 bits: both clamp
/// to 255, where the 32-bit path's wrapping sum took the odd sample to 0.
/// Low-pass -M and high-pass M make the even sample -M - 2^29 and the odd
/// one -2^29, both 0, where the update's sum of two high-pass samples and 2
/// wrapped and made the odd one 255.
///
/// Through the reversible colour transform (G-6 to G-8), with no luma and
/// both chroma of the first pair, green is -(3 * 2^28 - 1) at the first
/// pixel and -(2^28 - 1) at the second, and red and blue 3 * 2^28 - 1 and
/// 2^28: each pixel is 255, 0, 255, where wrapping sums made the first
/// white and the second black. With luma of the first pair and chroma of
/// the second, green at the first pixel is 3 * 2^29 - 2 + 3 * 2^28, past
/// 32 bits, and red and blue that less 3 * 2^29 - 1, which is 3 * 2^28 -
/// 1: the pixel is white, as is the second, whose green is 3 * 2^28 - 1
/// and red and blue 2^28 - 1; a wrapping sum made the second black. Of 27
/// bit-planes, every sample is about an eighth of these, and the pixels
/// the same.
#[test]
fn coefficients_of_up_to_30_bit_planes_decode_as_the_exact_53_clamps_them() {
    for planes in [27, 30] {
        let m = (1 << planes) - 1;
        two_samples_decode_to(
            planes,
            false,
            &[
                (&[(m, -m)], false, &[255, 255]),
                (&[(-m, m)], false, &[0, 0]),
                (
                    &[(0, 0), (m, -m), (m, -m)],
                    true,
                    &[255, 0, 255, 255, 0, 255],
                ),
                (&[(m, -m), (-m, m), (-m, m)], true, &[255; 6]),
            ],
        );
    }
}

/// An HT code-block's cleanup pass may code a magnitude of more bits than
/// its band's Mb, which T.814 7.6 gives no place and Part 1's passes cannot
/// code. Of an 8-bit component and 27 bit-planes, which the 32-bit 5/3
/// takes at one level, coefficients of 30 bits take its synthesis past 32
/// bits, as those of 30 bit-planes do (see
/// [`coefficients_of_up_to_30_bit_planes_decode_as_the_exact_53_clamps_them`]).
/// Such a block is damaged: a lenient decode reports it and takes its
/// coefficients as zeros, and a strict one refuses it. The 32-bit 5/3 took
/// the 30 bits as they read, and wrapped: the first image came out 255, 0.
/// Of 27 bits, HT code-blocks decode as Part 1's, to the exact samples
/// clamped.
#[test]
fn ht_magnitudes_past_their_bands_bit_planes_are_damage() {
    use crate::{Codestream, DecodeRequest, Decoder, Error, Mode, Warning};

    let m = (1 << 27) - 1;
    two_samples_decode_to(
        27,
        true,
        &[
            (&[(m, -m)], false, &[255, 255]),
            (&[(-m, m)], false, &[0, 0]),
            (
                &[(0, 0), (m, -m), (m, -m)],
                true,
                &[255, 0, 255, 255, 0, 255],
            ),
            (&[(m, -m), (-m, m), (-m, m)], true, &[255; 6]),
        ],
    );
    let m = (1 << 30) - 1;
    let damaged = Warning::BadHtCodeBlock { tile: 0 };
    for (coefficients, mct) in [
        (&[(m, -m)][..], false),
        (&[(-m, m)], false),
        (&[(m, -m), (-m, m), (-m, m)], true),
    ] {
        let data = two_samples(coefficients, 27, mct, true);
        let case = format!("{coefficients:?}, colour transform {mct}");
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let image = Decoder::new()
            .decode(&cs, &data, &DecodeRequest::new())
            .unwrap();
        let pixels = 2 * coefficients.len();
        assert_eq!(image.as_u8(), Some(&[128; 6][..pixels]), "{case}");
        assert_eq!(image.warnings(), std::slice::from_ref(&damaged), "{case}");
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        let strict = Decoder::new().decode(&cs, &data, &DecodeRequest::new());
        assert_eq!(strict.err(), Some(Error::Strict(damaged.clone())), "{case}");
    }
}
