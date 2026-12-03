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
//!
//! A level is one pass down its rows. Each row is copied into a ring of a
//! few rows, and each lifting step of the columns runs on a row as soon as
//! the rows either side of it have had the step before, so that the steps
//! find their rows in the cache: a pass over the level for each step, as
//! the transform once made, read the whole level from memory four times
//! over at the 9/7. A row done down its column is transformed along it at
//! once: a low-pass row into its place in the plane, whose own row the ring
//! has taken already, and a high-pass row, whose place below has still to
//! be read, into a ring of rows that wait, from which each is copied down
//! as its place comes into the ring of rows lifted. Each sample has the
//! same steps on the same operands as a pass for each step gives it, so
//! the coefficients are the same to the bit; the vector kernels take them
//! in the scalar kernels' order.

use super::kernels;
use crate::Error;
use crate::codestream::Rect;
use crate::tile::rect_at_level;
use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, f32x16, i16x16, i16x32};

/// Samples of 32 bits a vector takes at a time.
const N: usize = 16;

/// Samples of 16 bits a vector takes at a time down the columns.
const W: usize = 32;

/// The rows a level's ring holds: the six a turn of the 9/7's steps reads
/// and writes, rounded up to a power of two.
const RING: usize = 8;

/// The 9/7's lifting steps in `f32`, in order.
const LIFT: [f32; 4] = [
    kernels::ALPHA,
    kernels::BETA,
    kernels::GAMMA,
    kernels::DELTA,
];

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

/// A sample type the transform runs in, with its kernels, each for the
/// instruction set of `simd`.
pub(crate) trait Lifting: Copy + Default {
    /// The steps, in order: whether each updates the high-pass samples.
    /// The last updates the low-pass ones.
    const STEPS: &'static [bool];
    /// Splits a line into its first, third, ... samples and its second,
    /// fourth, ... ones.
    fn split<S: Simd>(simd: S, line: &[Self], first: &mut [Self], second: &mut [Self]);
    /// Step `which` on `x` from neighbours `a` and `b`.
    fn step<S: Simd>(simd: S, which: usize, x: &mut [Self], a: &[Self], b: &[Self]);
    /// A turn of the steps down the columns where no row is reflected:
    /// `fresh`, the next row, into the ring at `at[last]`, then step `k` on
    /// the row at `at[last - 1 - k]` from the rows either side of it, each
    /// row `len` samples from its place in `ring`.
    #[inline(always)]
    fn turn<S: Simd>(simd: S, fresh: &[Self], ring: &mut [Self], at: &[usize], len: usize) {
        let last = at.len() - 1;
        ring[at[last]..at[last] + len].copy_from_slice(fresh);
        for which in 0..Self::STEPS.len() {
            let m = last - 1 - which;
            step_at(simd, which, ring, len, at[m], at[m - 1], at[m + 1]);
        }
    }
    /// A high-pass sample alone on its line: twice the sample.
    fn double(self) -> Self;
    /// This type's working memory in `f`.
    fn scratch(f: &mut Forward) -> &mut Scratch<Self>;
}

impl Lifting for f32 {
    const STEPS: &'static [bool] = &[true, false, true, false];
    #[inline(always)]
    fn split<S: Simd>(simd: S, line: &[f32], first: &mut [f32], second: &mut [f32]) {
        split_f32(simd, line, first, second);
    }
    #[inline(always)]
    fn step<S: Simd>(simd: S, which: usize, x: &mut [f32], a: &[f32], b: &[f32]) {
        lift_f32(simd, x, a, b, LIFT[which]);
    }
    #[inline(always)]
    fn turn<S: Simd>(simd: S, fresh: &[f32], ring: &mut [f32], at: &[usize], len: usize) {
        turn_f32(simd, fresh, ring, at, len);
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
    #[inline(always)]
    fn split<S: Simd>(simd: S, line: &[i16], first: &mut [i16], second: &mut [i16]) {
        split_i16(simd, line, first, second);
    }
    #[inline(always)]
    fn step<S: Simd>(simd: S, which: usize, x: &mut [i16], a: &[i16], b: &[i16]) {
        step_i16(simd, which == 1, x, a, b);
    }
    #[inline(always)]
    fn turn<S: Simd>(simd: S, fresh: &[i16], ring: &mut [i16], at: &[usize], len: usize) {
        turn_i16(simd, fresh, ring, at, len);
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
    #[inline(always)]
    fn split<S: Simd>(_: S, line: &[i32], first: &mut [i32], second: &mut [i32]) {
        kernels::split(line, first, second);
    }
    #[inline(always)]
    fn step<S: Simd>(_: S, which: usize, x: &mut [i32], a: &[i32], b: &[i32]) {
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
    #[inline(always)]
    fn split<S: Simd>(_: S, line: &[f64], first: &mut [f64], second: &mut [f64]) {
        kernels::split(line, first, second);
    }
    #[inline(always)]
    fn step<S: Simd>(_: S, which: usize, x: &mut [f64], a: &[f64], b: &[f64]) {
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
    #[inline(always)]
    fn split<S: Simd>(_: S, line: &[i64], first: &mut [i64], second: &mut [i64]) {
        kernels::split(line, first, second);
    }
    #[inline(always)]
    fn step<S: Simd>(_: S, which: usize, x: &mut [i64], a: &[i64], b: &[i64]) {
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
/// half of a row with a reflected sample before and after, the ring of
/// rows a level is lifted down its columns in, and the ring of a level's
/// high-pass rows that wait for the rows they go to to be read
/// ([`waiting`]).
#[derive(Debug, Default)]
pub(crate) struct Scratch<T> {
    lo: Vec<T>,
    hi: Vec<T>,
    ring: Vec<T>,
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
    /// The working memory, about a quarter as many samples again as the
    /// largest level transformed holds, is reserved before any sample is
    /// changed: [`Error::OutOfMemory`] where the system refuses it.
    pub(crate) fn run<T: Lifting>(
        &mut self,
        level: Level,
        plane: &mut [T],
        rect: Rect,
        levels: u8,
    ) -> Result<(), Error> {
        let s = T::scratch(self);
        s.reserve(rect, levels)?;
        dispatch!(level, simd => transform(simd, s, plane, rect, levels));
        Ok(())
    }
}

/// [`Forward::run`] for the instruction set of `simd`, every level under
/// one dispatch.
#[inline(always)]
fn transform<S: Simd, T: Lifting>(
    simd: S,
    s: &mut Scratch<T>,
    plane: &mut [T],
    rect: Rect,
    levels: u8,
) {
    let width = rect.width() as usize;
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        if r.width() == 0 || r.height() == 0 {
            break;
        }
        decompose(simd, s, plane, width, r);
    }
}

/// The samples a row of `rw` lies apart from the next in the ring: whole
/// vectors, and one more, so that the rows' samples at one place do not
/// lie a multiple of 4096 bytes apart, where the processor takes them for
/// one another.
fn stride(rw: usize) -> usize {
    rw.next_multiple_of(N) + N
}

/// The samples of working memory `levels` levels of tile-component `rect`
/// take: the halves of the longest row, with their reflected samples, the
/// ring of the widest level, and the most high-pass rows of a level that
/// wait ([`waiting`]).
fn needs(rect: Rect, levels: u8) -> [usize; 4] {
    let (mut lo, mut hi, mut ring, mut rows_hi) = (0, 0, 0, 0);
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        ring = ring.max(RING * stride(rw));
        if rw >= 2 {
            let (nl, nh) = halves(rw, r.x0 % 2 == 1);
            lo = lo.max(nl + 2);
            hi = hi.max(nh + 2);
        }
        if rh >= 2 {
            let (nl, nh) = halves(rh, r.y0 % 2 == 1);
            rows_hi = rows_hi.max(waiting(nl, nh) * rw);
        }
    }
    [lo, hi, ring, rows_hi]
}

/// The samples of working memory the transform of tile-component `rect`
/// by `levels` levels reserves: about a quarter as many again as the
/// component has, two rings of its rows and its longest row's halves.
/// What an encode counts for a thread that transforms ([`Forward::run`]
/// reserves the same).
pub(crate) fn working_samples(rect: Rect, levels: u8) -> u64 {
    needs(rect, levels).iter().map(|&n| n as u64).sum()
}

impl<T: Lifting> Scratch<T> {
    /// Makes room for what `levels` levels of tile-component `rect` take
    /// ([`needs`]), so that no level's resize allocates.
    fn reserve(&mut self, rect: Rect, levels: u8) -> Result<(), Error> {
        let [lo, hi, ring, rows_hi] = needs(rect, levels);
        let room = |v: &mut Vec<T>, n: usize| v.try_reserve(n.saturating_sub(v.len()));
        room(&mut self.lo, lo)?;
        room(&mut self.hi, hi)?;
        room(&mut self.ring, ring)?;
        room(&mut self.rows_hi, rows_hi)?;
        Ok(())
    }

    /// The bytes it holds, for the tests.
    #[cfg(test)]
    fn held(&self) -> u64 {
        let all = self.lo.capacity()
            + self.hi.capacity()
            + self.ring.capacity()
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

/// The first `n` samples of `v`, which is lengthened to them where it is
/// shorter and never shortened: the next encode's first level would only
/// fill again what a shortening let go.
fn grown<T: Copy + Default>(v: &mut Vec<T>, n: usize) -> &mut [T] {
    if v.len() < n {
        v.resize(n, T::default());
    }
    &mut v[..n]
}

/// The places for the high-pass rows of a level of `nl` low-pass and `nh`
/// high-pass rows that wait for the rows they go to to come into the ring
/// ([`decompose`]), with room to spare. High-pass row `j` is done at turn
/// `2j - o + steps`, `o` 1 where the level's first row is high-pass, and
/// its place, plane row `nl + j`, comes in at turn `nl + j`, when it goes
/// down before the turn's rows are done: the rows waiting at turn `n` are
/// those from `n - nl + 1` to `(n + o - steps) / 2`, never more than
/// `nl / 2`, and row `j + waiting`, which takes row `j`'s place here, is
/// done at a turn after row `j` went down.
fn waiting(nl: usize, nh: usize) -> usize {
    (nl / 2 + 2).min(nh)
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

/// Transforms the region `r` at the top left of a plane `width` samples
/// wide: its columns, leaving its low-pass rows above its high-pass ones,
/// and then each of its rows, into its low-pass half followed by its
/// high-pass half.
///
/// Row `n` of the region comes into the ring at turn `n`, and at a turn
/// where row `n - 1` is high-pass, step `k` runs on row `n - 1 - k`, whose
/// neighbours have had step `k - 1` by then: row `n - 1 - k + 1` at this
/// turn, before it, and row `n - 1 - k - 1` at the turn before. A row
/// reflected at either end is the row on its other side, as it stands at
/// that point. A low-pass row has its last step at turn `m + steps`, and
/// is read by no step after it; a high-pass row at turn `m + steps - 1`,
/// and is read by the steps of the turn after, which is why the ring
/// keeps rows `n - 5` to `n`. A low-pass row `m` goes to plane row `m / 2`,
/// which came into the ring at turn `m / 2` and whose own row is done with
/// by turn `m + steps`. High-pass row `j` goes to plane row `nl + j`, at
/// once where that came into the ring already, and otherwise once it does,
/// waiting until then in a ring of its own ([`waiting`]).
#[inline(always)]
fn decompose<S: Simd, T: Lifting>(
    simd: S,
    s: &mut Scratch<T>,
    plane: &mut [T],
    width: usize,
    r: Rect,
) {
    let (rw, rh) = (r.width() as usize, r.height() as usize);
    let (odd_x, odd_y) = (r.x0 % 2 == 1, r.y0 % 2 == 1);
    let Scratch {
        lo,
        hi,
        ring,
        rows_hi,
    } = s;
    let (lo, hi) = if rw >= 2 {
        let (nl, nh) = halves(rw, odd_x);
        (grown(lo, nl + 2), grown(hi, nh + 2))
    } else {
        (&mut lo[..0], &mut hi[..0])
    };
    let stride = stride(rw);
    let ring = grown(ring, RING * stride);
    let line = |y: usize| y * width..y * width + rw;
    if rh == 1 {
        let first = &mut ring[..rw];
        for (v, &p) in first.iter_mut().zip(&plane[..rw]) {
            *v = if odd_y { p.double() } else { p };
        }
        across(simd, lo, hi, first, &mut plane[..rw], odd_x);
        return;
    }
    let (nl, nh) = halves(rh, odd_y);
    let waiting = waiting(nl, nh);
    let rows_hi = grown(rows_hi, waiting * rw);
    let steps = T::STEPS.len();
    let o = usize::from(odd_y);
    let at = |m: usize| (m % RING) * stride;
    // The rows either side of row m, reflected at the ends.
    let before = |m: usize| if m == 0 { 1 } else { m - 1 };
    let after = |m: usize| if m + 1 == rh { rh - 2 } else { m + 1 };
    for n in 0..rh + steps {
        // The steps run where row n - 1 is high-pass.
        let turn = (n + o) % 2 == 0;
        if turn && n > steps && n < rh {
            let mut rows = [0; 6];
            for (i, row) in rows[..steps + 2].iter_mut().enumerate() {
                *row = at(n + i - steps - 1);
            }
            T::turn(simd, &plane[line(n)], ring, &rows[..steps + 2], rw);
        } else {
            if n < rh {
                ring[at(n)..at(n) + rw].copy_from_slice(&plane[line(n)]);
            }
            if turn {
                for which in 0..steps {
                    let Some(m) = n.checked_sub(1 + which) else {
                        break;
                    };
                    if m < rh {
                        step_at(simd, which, ring, rw, at(m), at(before(m)), at(after(m)));
                    }
                }
            }
        }
        // Plane row n came into the ring at this turn: the high-pass row
        // that goes there goes down, where it waits.
        if let Some(j) = n.checked_sub(nl)
            && j < nh
            && 2 * j + steps < n + o
        {
            let k = j % waiting;
            plane[line(n)].copy_from_slice(&rows_hi[k * rw..(k + 1) * rw]);
        }
        if turn {
            if let Some(m) = n.checked_sub(steps)
                && m < rh
            {
                let row = &ring[at(m)..at(m) + rw];
                across(simd, lo, hi, row, &mut plane[line(m / 2)], odd_x);
            }
            if let Some(m) = (n + 1).checked_sub(steps)
                && m < rh
            {
                let j = m / 2;
                let row = &ring[at(m)..at(m) + rw];
                let to = if nl + j <= n {
                    &mut plane[line(nl + j)]
                } else {
                    let k = j % waiting;
                    &mut rows_hi[k * rw..(k + 1) * rw]
                };
                across(simd, lo, hi, row, to, odd_x);
            }
        }
    }
}

/// Step `which` on the `len` samples at `x` in `ring` from those at `a`
/// and `b`, which may be one row.
#[inline(always)]
fn step_at<S: Simd, T: Lifting>(
    simd: S,
    which: usize,
    ring: &mut [T],
    len: usize,
    x: usize,
    a: usize,
    b: usize,
) {
    if a == b {
        let Ok([x, a]) = ring.get_disjoint_mut([x..x + len, a..a + len]) else {
            debug_assert!(false, "a step's row is its own neighbour");
            return;
        };
        T::step(simd, which, x, a, a);
    } else {
        let Ok([x, a, b]) = ring.get_disjoint_mut([x..x + len, a..a + len, b..b + len]) else {
            debug_assert!(false, "a step's row is its own neighbour");
            return;
        };
        T::step(simd, which, x, a, b);
    }
}

/// Transforms row `src` into `dst`: its low-pass half followed by its
/// high-pass half; its first sample lies on an odd place where `odd`.
/// `lo` and `hi` hold its halves with a reflected sample at each end.
#[inline(always)]
fn across<S: Simd, T: Lifting>(
    simd: S,
    lo: &mut [T],
    hi: &mut [T],
    src: &[T],
    dst: &mut [T],
    odd: bool,
) {
    let n = src.len();
    if n < 2 {
        if let (Some(&v), Some(d)) = (src.first(), dst.first_mut()) {
            *d = if odd { v.double() } else { v };
        }
        return;
    }
    let (nl, nh) = halves(n, odd);
    let o = usize::from(odd);
    if odd {
        T::split(simd, src, &mut hi[1..=nh], &mut lo[1..=nl]);
    } else {
        T::split(simd, src, &mut lo[1..=nl], &mut hi[1..=nh]);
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
                simd,
                which,
                &mut hi[1..=nh],
                &lo[1 - o..1 - o + nh],
                &lo[2 - o..2 - o + nh],
            );
        } else {
            // l[i] from h[i - 1 + o] and h[i + o].
            T::step(
                simd,
                which,
                &mut lo[1..=nl],
                &hi[o..o + nl],
                &hi[1 + o..1 + o + nl],
            );
        }
    }
    dst[..nl].copy_from_slice(&lo[1..=nl]);
    dst[nl..n].copy_from_slice(&hi[1..=nh]);
}

/// `x += c * (a + b)`, as [`kernels::lift_f32`].
#[inline(always)]
fn lift_f32<S: Simd>(simd: S, x: &mut [f32], a: &[f32], b: &[f32], c: f32) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let cv = f32x16::splat(simd, c);
    let (xs, xr) = x.as_chunks_mut::<N>();
    let (av, ar) = a.as_chunks::<N>();
    let (bv, br) = b.as_chunks::<N>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = f32x16::from_slice(simd, a) + f32x16::from_slice(simd, b);
        (f32x16::from_slice(simd, x) + cv * s).store_slice(x);
    }
    kernels::lift_f32(xr, ar, br, c);
}

/// A turn of the 9/7 down the columns ([`Lifting::turn`]) on rows `n - 5`
/// to `n`, at `at[0]` to `at[5]`, `n` from `fresh`: each column's four
/// steps on the rows the turn takes, in registers, each sample read and
/// written once. Each step's arithmetic is [`kernels::lift_f32`]'s, its
/// operands in the same order.
#[inline(always)]
fn turn_f32<S: Simd>(simd: S, fresh: &[f32], ring: &mut [f32], at: &[usize], len: usize) {
    let row = |i: usize| at[i]..at[i] + len;
    let Ok([r0, r1, r2, r3, r4, r5]) =
        ring.get_disjoint_mut([row(0), row(1), row(2), row(3), row(4), row(5)])
    else {
        debug_assert!(false, "rows of the ring overlap: {at:?}");
        return;
    };
    let [alpha, beta, gamma, delta] = LIFT;
    let (va, vb) = (f32x16::splat(simd, alpha), f32x16::splat(simd, beta));
    let (vg, vd) = (f32x16::splat(simd, gamma), f32x16::splat(simd, delta));
    let (fs, ft) = fresh[..len].as_chunks::<N>();
    let (c0, t0) = r0.as_chunks::<N>();
    let (c1, t1) = r1.as_chunks_mut::<N>();
    let (c2, t2) = r2.as_chunks_mut::<N>();
    let (c3, t3) = r3.as_chunks_mut::<N>();
    let (c4, t4) = r4.as_chunks_mut::<N>();
    let (c5, t5) = r5.as_chunks_mut::<N>();
    let rows = fs.iter().zip(c0).zip(c1).zip(c2).zip(c3).zip(c4).zip(c5);
    for ((((((f, x0), x1), x2), x3), x4), x5) in rows {
        let v5 = f32x16::from_slice(simd, f);
        v5.store_slice(x5);
        let v3 = f32x16::from_slice(simd, x3);
        let v4 = f32x16::from_slice(simd, x4) + va * (v3 + v5);
        v4.store_slice(x4);
        let v2 = f32x16::from_slice(simd, x2);
        let v3 = v3 + vb * (v2 + v4);
        v3.store_slice(x3);
        let v1 = f32x16::from_slice(simd, x1);
        let v2 = v2 + vg * (v1 + v3);
        v2.store_slice(x2);
        let v1 = v1 + vd * (f32x16::from_slice(simd, x0) + v2);
        v1.store_slice(x1);
    }
    t5.copy_from_slice(ft);
    kernels::lift_f32(t4, t3, t5, alpha);
    kernels::lift_f32(t3, t2, t4, beta);
    kernels::lift_f32(t2, t1, t3, gamma);
    kernels::lift_f32(t1, t0, t2, delta);
}

/// Splits a line into its even and odd samples, as [`kernels::split`].
#[inline(always)]
fn split_f32<S: Simd>(simd: S, line: &[f32], lo: &mut [f32], hi: &mut [f32]) {
    let pairs = (line.len() / 2).min(lo.len()).min(hi.len());
    let whole = pairs / N * N;
    let (ls, _) = line[..2 * whole].as_chunks::<{ 2 * N }>();
    let (los, _) = lo[..whole].as_chunks_mut::<N>();
    let (his, _) = hi[..whole].as_chunks_mut::<N>();
    for ((l, even), odd) in ls.iter().zip(los).zip(his) {
        let a = f32x16::from_slice(simd, &l[..N]);
        let b = f32x16::from_slice(simd, &l[N..]);
        let (e, o) = a.deinterleave(b);
        e.store_slice(even);
        o.store_slice(odd);
    }
    kernels::split(&line[2 * whole..], &mut lo[whole..], &mut hi[whole..]);
}

/// The 5/3's update `x += (a + b + 2) >> 2` of even samples where
/// `update`, else its prediction `x -= (a + b) >> 1` of odd ones,
/// wrapping, as [`kernels::update_i16`] and [`kernels::predict_i16`].
#[inline(always)]
fn step_i16<S: Simd>(simd: S, update: bool, x: &mut [i16], a: &[i16], b: &[i16]) {
    let len = x.len().min(a.len()).min(b.len());
    let (x, a, b) = (&mut x[..len], &a[..len], &b[..len]);
    let (xs, xr) = x.as_chunks_mut::<W>();
    let (av, ar) = a.as_chunks::<W>();
    let (bv, br) = b.as_chunks::<W>();
    for ((x, a), b) in xs.iter_mut().zip(av).zip(bv) {
        let s = i16x32::from_slice(simd, a) + i16x32::from_slice(simd, b);
        let v = i16x32::from_slice(simd, x);
        let v = if update {
            v + ((s + 2) >> 2)
        } else {
            v - (s >> 1)
        };
        v.store_slice(x);
    }
    if update {
        kernels::update_i16(xr, ar, br);
    } else {
        kernels::predict_i16(xr, ar, br);
    }
}

/// A turn of the 5/3 down the columns ([`Lifting::turn`]) on rows `n - 3`
/// to `n`, at `at[0]` to `at[3]`, `n` from `fresh`: each column's two
/// steps in registers, as [`turn_f32`] takes the 9/7's.
#[inline(always)]
fn turn_i16<S: Simd>(simd: S, fresh: &[i16], ring: &mut [i16], at: &[usize], len: usize) {
    let row = |i: usize| at[i]..at[i] + len;
    let Ok([r0, r1, r2, r3]) = ring.get_disjoint_mut([row(0), row(1), row(2), row(3)]) else {
        debug_assert!(false, "rows of the ring overlap: {at:?}");
        return;
    };
    let (fs, ft) = fresh[..len].as_chunks::<W>();
    let (c0, t0) = r0.as_chunks::<W>();
    let (c1, t1) = r1.as_chunks_mut::<W>();
    let (c2, t2) = r2.as_chunks_mut::<W>();
    let (c3, t3) = r3.as_chunks_mut::<W>();
    for ((((f, x0), x1), x2), x3) in fs.iter().zip(c0).zip(c1).zip(c2).zip(c3) {
        let v3 = i16x32::from_slice(simd, f);
        v3.store_slice(x3);
        let v1 = i16x32::from_slice(simd, x1);
        let v2 = i16x32::from_slice(simd, x2) - ((v1 + v3) >> 1);
        v2.store_slice(x2);
        let v1 = v1 + ((i16x32::from_slice(simd, x0) + v2 + 2) >> 2);
        v1.store_slice(x1);
    }
    t3.copy_from_slice(ft);
    kernels::predict_i16(t2, t1, t3);
    kernels::update_i16(t1, t0, t2);
}

/// Splits a line into its even and odd samples, as [`kernels::split`].
#[inline(always)]
fn split_i16<S: Simd>(simd: S, line: &[i16], lo: &mut [i16], hi: &mut [i16]) {
    let pairs = (line.len() / 2).min(lo.len()).min(hi.len());
    let whole = pairs / N * N;
    let (ls, _) = line[..2 * whole].as_chunks::<{ 2 * N }>();
    let (los, _) = lo[..whole].as_chunks_mut::<N>();
    let (his, _) = hi[..whole].as_chunks_mut::<N>();
    for ((l, even), odd) in ls.iter().zip(los).zip(his) {
        let a = i16x16::from_slice(simd, &l[..N]);
        let b = i16x16::from_slice(simd, &l[N..]);
        let (e, o) = a.deinterleave(b);
        e.store_slice(even);
        o.store_slice(odd);
    }
    kernels::split(&line[2 * whole..], &mut lo[whole..], &mut hi[whole..]);
}

#[cfg(test)]
mod tests;
