use super::*;
use crate::transform::tests::{analyse_53, analyse_97};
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn the_53_matches_the_reference_exactly((rect, px) in plane(), levels in 0u8..=6) {
        let mut got: Vec<i16> = px.iter().map(|&v| v - 128).collect();
        Forward::default().run(Level::new(), &mut got, rect, levels);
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
        Forward::default().run(Level::new(), &mut got, rect, levels);
        reference(&mut want, rect, levels, analyse_53);
        prop_assert_eq!(got, want);
    }

    #[test]
    fn the_97_matches_the_reference((rect, px) in plane(), levels in 0u8..=6) {
        let mut got: Vec<f32> = px.iter().map(|&v| f32::from(v) - 128.0).collect();
        Forward::default().run(Level::new(), &mut got, rect, levels);
        let mut want: Vec<f64> = px.iter().map(|&v| f64::from(v) - 128.0).collect();
        reference(&mut want, rect, levels, analyse_97);
        let f = scales(rect, levels);
        for (i, ((&g, &want), &f)) in got.iter().zip(&want).zip(&f).enumerate() {
            let g = f64::from(g) * f;
            prop_assert!((g - want).abs() < 2e-3, "sample {i}: {g} against {want}");
        }
    }
}
