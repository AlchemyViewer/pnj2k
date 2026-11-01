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
