use super::*;
use crate::transform::tests::{analyse_53, analyse_97};
use proptest::prelude::*;

/// The forward transform of a whole plane by the decoder's reference 1D
/// analyses: each level's columns, then its rows, in a region at the top
/// left that holds the last level's low-pass band.
fn reference<T: Copy + Default>(
    plane: &mut [T],
    width: usize,
    height: usize,
    levels: u8,
    analyse: impl Fn(&[T]) -> Vec<T>,
) {
    let (mut rw, mut rh) = (width, height);
    for _ in 0..levels {
        if rw == 0 || rh == 0 {
            break;
        }
        let split = |line: &[T]| -> Vec<T> {
            let y = analyse(line);
            let mut out: Vec<T> = y.iter().step_by(2).copied().collect();
            out.extend(y.iter().skip(1).step_by(2).copied());
            out
        };
        for x in 0..rw {
            let col: Vec<T> = (0..rh).map(|y| plane[y * width + x]).collect();
            for (y, v) in split(&col).into_iter().enumerate() {
                plane[y * width + x] = v;
            }
        }
        for y in 0..rh {
            let row = split(&plane[y * width..y * width + rw]);
            plane[y * width..y * width + rw].copy_from_slice(&row);
        }
        (rw, rh) = (rw.div_ceil(2), rh.div_ceil(2));
    }
}

/// The scale [`band_scale`] gives each sample of a transformed plane.
fn scales(width: usize, height: usize, levels: u8) -> Vec<f64> {
    let mut regions = vec![(width, height)];
    for _ in 0..levels {
        let &(rw, rh) = regions.last().unwrap();
        regions.push((rw.div_ceil(2), rh.div_ceil(2)));
    }
    let mut f = vec![None; width * height];
    for level in 1..=levels {
        let (rw, rh) = regions[usize::from(level) - 1];
        let (lw, lh) = regions[usize::from(level)];
        for y in 0..rh {
            for x in 0..rw {
                let (xh, yh) = (x >= lw, y >= lh);
                if (xh || yh) && f[y * width + x].is_none() {
                    f[y * width + x] = Some(band_scale(&regions, level, xh, yh));
                }
            }
        }
    }
    // What is left is the last low-pass band.
    let ll = band_scale(&regions, levels, false, false);
    f.into_iter().map(|v| v.unwrap_or(ll)).collect()
}

fn plane() -> impl Strategy<Value = (usize, usize, Vec<i16>)> {
    (1usize..48, 1usize..48).prop_flat_map(|(w, h)| {
        let sample = prop_oneof![0i16..256, Just(0i16), Just(255i16)];
        (Just(w), Just(h), proptest::collection::vec(sample, w * h))
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn the_53_matches_the_reference_exactly((w, h, px) in plane(), levels in 0u8..=6) {
        let mut got: Vec<i16> = px.iter().map(|&v| v - 128).collect();
        Forward::default().reversible(Level::new(), &mut got, w, h, levels);
        let mut want: Vec<i32> = px.iter().map(|&v| i32::from(v) - 128).collect();
        reference(&mut want, w, h, levels, |l| analyse_53(l, 0));
        let got: Vec<i32> = got.iter().map(|&v| i32::from(v)).collect();
        prop_assert_eq!(got, want);
    }

    #[test]
    fn the_97_matches_the_reference((w, h, px) in plane(), levels in 0u8..=6) {
        let mut got: Vec<f32> = px.iter().map(|&v| f32::from(v) - 128.0).collect();
        Forward::default().irreversible(Level::new(), &mut got, w, h, levels);
        let mut want: Vec<f64> = px.iter().map(|&v| f64::from(v) - 128.0).collect();
        reference(&mut want, w, h, levels, |l| analyse_97(l, 0));
        let f = scales(w, h, levels);
        for (i, ((&g, &want), &f)) in got.iter().zip(&want).zip(&f).enumerate() {
            let g = f64::from(g) * f;
            prop_assert!((g - want).abs() < 2e-3, "sample {i}: {g} against {want}");
        }
    }
}
