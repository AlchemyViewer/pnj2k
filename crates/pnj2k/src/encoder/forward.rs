//! The forward wavelet transform (T.800 Annex F.4) on a whole
//! tile-component, in place: each level transforms the columns and then
//! the rows of the last level's low-pass band (2D_SD), leaving its four
//! subbands in its four corners, the low-pass samples first on each axis.
//!
//! Lines are lifted as two halves, their low-pass and high-pass samples,
//! as the decoder lifts them, with symmetric extension (F.4.7, 1D_EXTD) as
//! one reflected sample at the ends of a half, or a reflected row index.
//! Which samples are low-pass is decided by their place on the
//! tile-component's own grid at each level: the even ones, so that a line
//! that starts on an odd place starts with a high-pass sample. The 9/7
//! runs in `f32` (`f64` past 16 bits) without its factors K and 1/K, which
//! [`band_scale`] folds into each band's quantisation instead; the 5/3 in
//! 16-, 32- or 64-bit integers. A one-sample line is unchanged if its grid
//! position is even and doubled if it is odd (F.4.6, 1D_SD).

use super::{kernels, vector};
use crate::Error;
use crate::codestream::Rect;
use crate::tile::rect_at_level;
use fearless_simd::Level;

/// What a band's samples, as the transform leaves them, must be multiplied
/// by to be the standard's 9/7 coefficients: for a band high-pass across
/// (`x_high`) or down (`y_high`) at decomposition level `level` (from 1) of
/// a tile-component whose level `j` region is `regions[j]`, the
/// tile-component first. A high-pass half lacks K, a low-pass one 1/K
/// unless its line had one sample, and each level's input carries the
/// low-pass factors of the levels before it. A high-pass sample alone on
/// its line was doubled to the standard's value outright.
pub(crate) fn band_scale(regions: &[Rect], level: u8, x_high: bool, y_high: bool) -> f64 {
    if level == 0 {
        return 1.0;
    }
    let k = kernels::K;
    let low = |n: u32| if n > 1 { 1.0 / k } else { 1.0 };
    let high = |n: u32| if n > 1 { k } else { 1.0 };
    let mut scale = 1.0;
    for r in &regions[..usize::from(level) - 1] {
        scale *= low(r.width()) * low(r.height());
    }
    let r = regions[usize::from(level) - 1];
    let x = if x_high {
        high(r.width())
    } else {
        low(r.width())
    };
    let y = if y_high {
        high(r.height())
    } else {
        low(r.height())
    };
    scale * x * y
}

/// A sample type the transform runs in, with its kernels.
pub(crate) trait Lifting: Copy + Default {
    /// The steps, in order: whether each updates the high-pass samples.
    const STEPS: &'static [bool];
    /// Splits a line into its first, third, ... samples and its second,
    /// fourth, ... ones.
    fn split(level: Level, line: &[Self], first: &mut [Self], second: &mut [Self]);
    /// Step `which` on `x` from neighbours `a` and `b`.
    fn step(level: Level, which: usize, x: &mut [Self], a: &[Self], b: &[Self]);
    /// A high-pass sample alone on its line: twice the sample.
    fn double(self) -> Self;
    /// This type's working memory in `f`.
    fn scratch(f: &mut Forward) -> &mut Scratch<Self>;
}

impl Lifting for f32 {
    const STEPS: &'static [bool] = &[true, false, true, false];
    fn split(level: Level, line: &[f32], first: &mut [f32], second: &mut [f32]) {
        vector::split_f32(level, line, first, second);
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
    fn double(self) -> Self {
        2.0 * self
    }
    fn scratch(f: &mut Forward) -> &mut Scratch<Self> {
        &mut f.f
    }
}

impl Lifting for i16 {
    const STEPS: &'static [bool] = &[true, false];
    fn split(level: Level, line: &[i16], first: &mut [i16], second: &mut [i16]) {
        vector::split_i16(level, line, first, second);
    }
    fn step(level: Level, which: usize, x: &mut [i16], a: &[i16], b: &[i16]) {
        if which == 0 {
            vector::predict_i16(level, x, a, b);
        } else {
            vector::update_i16(level, x, a, b);
        }
    }
    fn double(self) -> Self {
        self.wrapping_mul(2)
    }
    fn scratch(f: &mut Forward) -> &mut Scratch<Self> {
        &mut f.i
    }
}

impl Lifting for i32 {
    const STEPS: &'static [bool] = &[true, false];
    fn split(_: Level, line: &[i32], first: &mut [i32], second: &mut [i32]) {
        kernels::split(line, first, second);
    }
    fn step(_: Level, which: usize, x: &mut [i32], a: &[i32], b: &[i32]) {
        if which == 0 {
            kernels::predict_i32(x, a, b);
        } else {
            kernels::update_i32(x, a, b);
        }
    }
    fn double(self) -> Self {
        self.wrapping_mul(2)
    }
    fn scratch(f: &mut Forward) -> &mut Scratch<Self> {
        &mut f.w
    }
}

impl Lifting for f64 {
    const STEPS: &'static [bool] = &[true, false, true, false];
    fn split(_: Level, line: &[f64], first: &mut [f64], second: &mut [f64]) {
        kernels::split(line, first, second);
    }
    fn step(_: Level, which: usize, x: &mut [f64], a: &[f64], b: &[f64]) {
        let c = [
            kernels::ALPHA_64,
            kernels::BETA_64,
            kernels::GAMMA_64,
            kernels::DELTA_64,
        ][which];
        kernels::lift_f64(x, a, b, c);
    }
    fn double(self) -> Self {
        2.0 * self
    }
    fn scratch(f: &mut Forward) -> &mut Scratch<Self> {
        &mut f.d
    }
}

impl Lifting for i64 {
    const STEPS: &'static [bool] = &[true, false];
    fn split(_: Level, line: &[i64], first: &mut [i64], second: &mut [i64]) {
        kernels::split(line, first, second);
    }
    fn step(_: Level, which: usize, x: &mut [i64], a: &[i64], b: &[i64]) {
        if which == 0 {
            kernels::predict_i64(x, a, b);
        } else {
            kernels::update_i64(x, a, b);
        }
    }
    fn double(self) -> Self {
        self.wrapping_mul(2)
    }
    fn scratch(f: &mut Forward) -> &mut Scratch<Self> {
        &mut f.l
    }
}

/// The working memory of the forward transform in one sample type: each
/// half of a row with a reflected sample before and after, and the halves'
/// rows of a column pass.
#[derive(Debug, Default)]
pub(crate) struct Scratch<T> {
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
    w: Scratch<i32>,
    d: Scratch<f64>,
    l: Scratch<i64>,
}

impl Forward {
    /// Transforms the row-major samples of tile-component `rect` in place
    /// through `levels` decomposition levels. Floating-point types use the
    /// 9/7 wavelet; integer types use the 5/3 wavelet.
    ///
    /// The working memory, as many samples again as the largest level
    /// transformed holds, is reserved before any sample is changed:
    /// [`Error::OutOfMemory`] where the system refuses it.
    pub(crate) fn run<T: Lifting>(
        &mut self,
        level: Level,
        plane: &mut [T],
        rect: Rect,
        levels: u8,
    ) -> Result<(), Error> {
        let width = rect.width() as usize;
        let s = T::scratch(self);
        s.reserve(rect, levels)?;
        for j in 0..levels {
            let r = rect_at_level(rect, u32::from(j));
            let (rw, rh) = (r.width() as usize, r.height() as usize);
            if rw == 0 || rh == 0 {
                break;
            }
            columns(s, level, plane, width, rw, rh, r.y0 % 2 == 1);
            let odd = r.x0 % 2 == 1;
            for y in 0..rh {
                row(s, level, &mut plane[y * width..y * width + rw], odd);
            }
        }
        Ok(())
    }
}

/// The samples of working memory `levels` levels of tile-component `rect`
/// take: the halves of the longest row, with their reflected samples, and
/// the halves' rows of the largest column pass.
fn needs(rect: Rect, levels: u8) -> [usize; 4] {
    let (mut lo, mut hi, mut rows_lo, mut rows_hi) = (0, 0, 0, 0);
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        if rw >= 2 {
            let (nl, nh) = halves(rw, r.x0 % 2 == 1);
            lo = lo.max(nl + 2);
            hi = hi.max(nh + 2);
        }
        if rh >= 2 {
            let (nl, nh) = halves(rh, r.y0 % 2 == 1);
            rows_lo = rows_lo.max(nl * rw);
            rows_hi = rows_hi.max(nh * rw);
        }
    }
    [lo, hi, rows_lo, rows_hi]
}

/// The samples of working memory the transform of tile-component `rect`
/// by `levels` levels reserves: as many again as the component has, and
/// its longest row's. What an encode counts for a thread that transforms
/// ([`Forward::run`] reserves the same).
pub(crate) fn working_samples(rect: Rect, levels: u8) -> u64 {
    needs(rect, levels).iter().map(|&n| n as u64).sum()
}

impl<T: Lifting> Scratch<T> {
    /// Makes room for what `levels` levels of tile-component `rect` take
    /// ([`needs`]), so that no level's resize allocates.
    fn reserve(&mut self, rect: Rect, levels: u8) -> Result<(), Error> {
        let [lo, hi, rows_lo, rows_hi] = needs(rect, levels);
        let room = |v: &mut Vec<T>, n: usize| v.try_reserve(n.saturating_sub(v.len()));
        room(&mut self.lo, lo)?;
        room(&mut self.hi, hi)?;
        room(&mut self.rows_lo, rows_lo)?;
        room(&mut self.rows_hi, rows_hi)?;
        Ok(())
    }

    /// The bytes it holds, for the tests.
    #[cfg(test)]
    fn held(&self) -> u64 {
        let all = self.lo.capacity()
            + self.hi.capacity()
            + self.rows_lo.capacity()
            + self.rows_hi.capacity();
        (all * size_of::<T>()) as u64
    }
}

impl Forward {
    /// The bytes of working memory it holds, for the tests.
    #[cfg(test)]
    pub(crate) fn held(&self) -> u64 {
        self.f.held() + self.i.held() + self.w.held() + self.d.held() + self.l.held()
    }
}

/// The low-pass and high-pass sample counts of a line of `n` samples whose
/// first lies on an odd place where `odd`.
fn halves(n: usize, odd: bool) -> (usize, usize) {
    if odd {
        (n / 2, n.div_ceil(2))
    } else {
        (n.div_ceil(2), n / 2)
    }
}

/// Transforms one row in place into its low-pass half followed by its
/// high-pass half; its first sample lies on an odd place where `odd`.
fn row<T: Lifting>(s: &mut Scratch<T>, level: Level, row: &mut [T], odd: bool) {
    let n = row.len();
    if n < 2 {
        if odd && n == 1 {
            row[0] = row[0].double();
        }
        return;
    }
    let (nl, nh) = halves(n, odd);
    let o = usize::from(odd);
    let Scratch { lo, hi, .. } = s;
    lo.resize(nl + 2, T::default());
    hi.resize(nh + 2, T::default());
    if odd {
        T::split(level, row, &mut hi[1..=nh], &mut lo[1..=nl]);
    } else {
        T::split(level, row, &mut lo[1..=nl], &mut hi[1..=nh]);
    }
    for (which, &high) in T::STEPS.iter().enumerate() {
        // Each half's reflected samples: past either end, the line's
        // sample one place in from it.
        lo[0] = lo[1];
        lo[nl + 1] = lo[nl];
        hi[0] = hi[1];
        hi[nh + 1] = hi[nh];
        if high {
            // h[i] from l[i - o] and l[i + 1 - o].
            T::step(
                level,
                which,
                &mut hi[1..=nh],
                &lo[1 - o..1 - o + nh],
                &lo[2 - o..2 - o + nh],
            );
        } else {
            // l[i] from h[i - 1 + o] and h[i + o].
            T::step(
                level,
                which,
                &mut lo[1..=nl],
                &hi[o..o + nl],
                &hi[1 + o..1 + o + nl],
            );
        }
    }
    row[..nl].copy_from_slice(&lo[1..=nl]);
    row[nl..].copy_from_slice(&hi[1..=nh]);
}

/// Transforms the columns of the `rw` by `rh` region at the top left of a
/// plane `width` samples wide, leaving its low-pass rows above its
/// high-pass ones; its first row lies on an odd place where `odd`.
fn columns<T: Lifting>(
    s: &mut Scratch<T>,
    level: Level,
    plane: &mut [T],
    width: usize,
    rw: usize,
    rh: usize,
    odd: bool,
) {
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
    s.rows_lo.resize(nl * rw, T::default());
    s.rows_hi.resize(nh * rw, T::default());
    for y in 0..rh {
        let src = &plane[y * width..y * width + rw];
        let dst = if (y + o) % 2 == 0 {
            &mut s.rows_lo[y / 2 * rw..(y / 2 + 1) * rw]
        } else {
            &mut s.rows_hi[y / 2 * rw..(y / 2 + 1) * rw]
        };
        dst.copy_from_slice(src);
    }
    let (lo, hi) = (&mut s.rows_lo, &mut s.rows_hi);
    let r = |i: usize| i * rw..(i + 1) * rw;
    for (which, &high) in T::STEPS.iter().enumerate() {
        if high {
            // h[i] from l[i - o] and l[i + 1 - o], reflected at the ends.
            for i in 0..nh {
                let a = i.saturating_sub(o).min(nl - 1);
                let b = (i + 1 - o).min(nl - 1);
                T::step(level, which, &mut hi[r(i)], &lo[r(a)], &lo[r(b)]);
            }
        } else {
            // l[i] from h[i - 1 + o] and h[i + o], reflected at the ends.
            for i in 0..nl {
                let a = (i + o).saturating_sub(1).min(nh - 1);
                let b = (i + o).min(nh - 1);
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
