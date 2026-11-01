//! The forward wavelet transform (T.800 Annex F.4) on a whole
//! tile-component, in place: each level transforms the columns and then
//! the rows of the last level's low-pass band (2D_SD), leaving its four
//! subbands in its four corners.
//!
//! Lines are lifted as two halves, their even and odd samples, as the
//! decoder lifts them, with symmetric extension (F.4.7, 1D_EXTD) as one
//! reflected sample at the ends of a half, or a reflected row index. The
//! 9/7 runs in `f32` without its factors K and 1/K, which [`band_scale`]
//! folds into each band's quantisation instead; the 5/3 in 16-bit integers.
//! A line of one sample is left as it is, as F.4.6 (1D_SD) has it for an
//! even position, the only kind an image at the origin has.

use super::{kernels, vector};
use fearless_simd::Level;

/// What a band's samples, as the transform leaves them, must be multiplied
/// by to be the standard's 9/7 coefficients: for a band high-pass across
/// (`x_high`) or down (`y_high`) at decomposition level `level` (from 1) of
/// an image whose levels split the regions `regions` (the image first). A
/// high-pass half lacks K, a low-pass one 1/K unless its line had one
/// sample, and each level's input carries the low-pass factors of the
/// levels before it.
pub(crate) fn band_scale(regions: &[(usize, usize)], level: u8, x_high: bool, y_high: bool) -> f64 {
    if level == 0 {
        return 1.0;
    }
    let k = kernels::K;
    let low = |n: usize| if n > 1 { 1.0 / k } else { 1.0 };
    let mut scale = 1.0;
    for &(rw, rh) in &regions[..usize::from(level) - 1] {
        scale *= low(rw) * low(rh);
    }
    let (rw, rh) = regions[usize::from(level) - 1];
    let x = if x_high { k } else { low(rw) };
    let y = if y_high { k } else { low(rh) };
    scale * x * y
}

/// A sample type the transform runs in, with its kernels.
trait Lifting: Copy + Default {
    /// The steps, in order: whether each updates the odd samples.
    const STEPS: &'static [bool];
    /// Splits a line into its even and odd samples.
    fn split(level: Level, line: &[Self], lo: &mut [Self], hi: &mut [Self]);
    /// Step `which` on `x` from neighbours `a` and `b`.
    fn step(level: Level, which: usize, x: &mut [Self], a: &[Self], b: &[Self]);
}

impl Lifting for f32 {
    const STEPS: &'static [bool] = &[true, false, true, false];
    fn split(level: Level, line: &[f32], lo: &mut [f32], hi: &mut [f32]) {
        vector::split_f32(level, line, lo, hi);
    }
    fn step(level: Level, which: usize, x: &mut [f32], a: &[f32], b: &[f32]) {
        let c = [
            kernels::ALPHA,
            kernels::BETA,
            kernels::GAMMA,
            kernels::DELTA,
        ][which];
        vector::lift_f32(level, x, a, b, c);
    }
}

impl Lifting for i16 {
    const STEPS: &'static [bool] = &[true, false];
    fn split(level: Level, line: &[i16], lo: &mut [i16], hi: &mut [i16]) {
        vector::split_i16(level, line, lo, hi);
    }
    fn step(level: Level, which: usize, x: &mut [i16], a: &[i16], b: &[i16]) {
        if which == 0 {
            vector::predict_i16(level, x, a, b);
        } else {
            vector::update_i16(level, x, a, b);
        }
    }
}

/// The working memory of the forward transform in one sample type.
#[derive(Debug, Default)]
struct Scratch<T> {
    lo: Vec<T>,
    hi: Vec<T>,
    rows_lo: Vec<T>,
    rows_hi: Vec<T>,
}

/// The working memory of the forward transform.
#[derive(Debug, Default)]
pub(crate) struct Forward {
    f: Scratch<f32>,
    i: Scratch<i16>,
}

impl Forward {
    /// Transforms `plane`, `width` by `height` samples row after row, by
    /// `levels` levels of the 9/7.
    pub(crate) fn irreversible(
        &mut self,
        level: Level,
        plane: &mut [f32],
        width: usize,
        height: usize,
        levels: u8,
    ) {
        run(&mut self.f, level, plane, width, height, levels);
    }

    /// Transforms `plane` by `levels` levels of the 5/3.
    pub(crate) fn reversible(
        &mut self,
        level: Level,
        plane: &mut [i16],
        width: usize,
        height: usize,
        levels: u8,
    ) {
        run(&mut self.i, level, plane, width, height, levels);
    }
}

fn run<T: Lifting>(
    s: &mut Scratch<T>,
    level: Level,
    plane: &mut [T],
    width: usize,
    height: usize,
    levels: u8,
) {
    let (mut rw, mut rh) = (width, height);
    for _ in 0..levels {
        if rw == 0 || rh == 0 {
            break;
        }
        columns(s, level, plane, width, rw, rh);
        for y in 0..rh {
            row(s, level, &mut plane[y * width..y * width + rw]);
        }
        (rw, rh) = (rw.div_ceil(2), rh.div_ceil(2));
    }
}

/// Transforms one row in place into its low-pass half followed by its
/// high-pass half.
fn row<T: Lifting>(s: &mut Scratch<T>, level: Level, row: &mut [T]) {
    let n = row.len();
    if n < 2 {
        return;
    }
    let (nl, nh) = (n.div_ceil(2), n / 2);
    // The halves, with one reflected sample: after the low half's end, and
    // before and after the high half.
    s.lo.resize(nl + 1, T::default());
    s.hi.resize(nh + 2, T::default());
    T::split(level, row, &mut s.lo[..nl], &mut s.hi[1..=nh]);
    for (which, &odd) in T::STEPS.iter().enumerate() {
        if odd {
            // h[i] from l[i] and l[i + 1].
            s.lo[nl] = s.lo[nl - 1];
            T::step(level, which, &mut s.hi[1..=nh], &s.lo[..nh], &s.lo[1..=nh]);
        } else {
            // l[i] from h[i - 1] and h[i].
            s.hi[0] = s.hi[1];
            s.hi[nh + 1] = s.hi[nh];
            T::step(level, which, &mut s.lo[..nl], &s.hi[..nl], &s.hi[1..=nl]);
        }
    }
    row[..nl].copy_from_slice(&s.lo[..nl]);
    row[nl..].copy_from_slice(&s.hi[1..=nh]);
}

/// Transforms the columns of the `rw` by `rh` region at the top left of a
/// plane `width` samples wide, leaving its low-pass rows above its
/// high-pass ones.
fn columns<T: Lifting>(
    s: &mut Scratch<T>,
    level: Level,
    plane: &mut [T],
    width: usize,
    rw: usize,
    rh: usize,
) {
    if rh < 2 {
        return;
    }
    let (nl, nh) = (rh.div_ceil(2), rh / 2);
    s.rows_lo.resize(nl * rw, T::default());
    s.rows_hi.resize(nh * rw, T::default());
    for y in 0..rh {
        let src = &plane[y * width..y * width + rw];
        let dst = if y % 2 == 0 {
            &mut s.rows_lo[y / 2 * rw..(y / 2 + 1) * rw]
        } else {
            &mut s.rows_hi[y / 2 * rw..(y / 2 + 1) * rw]
        };
        dst.copy_from_slice(src);
    }
    let (lo, hi) = (&mut s.rows_lo, &mut s.rows_hi);
    let r = |i: usize| i * rw..(i + 1) * rw;
    for (which, &odd) in T::STEPS.iter().enumerate() {
        if odd {
            // h[i] from l[i] and l[i + 1], reflected at the end.
            for i in 0..nh {
                let j = (i + 1).min(nl - 1);
                T::step(level, which, &mut hi[r(i)], &lo[r(i)], &lo[r(j)]);
            }
        } else {
            // l[i] from h[i - 1] and h[i], reflected at both ends.
            for i in 0..nl {
                let (a, b) = (i.saturating_sub(1), i.min(nh - 1));
                T::step(level, which, &mut lo[r(i)], &hi[r(a)], &hi[r(b)]);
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

#[cfg(test)]
mod tests;
