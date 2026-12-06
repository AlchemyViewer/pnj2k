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
//!
//! A tile-component whose rows come from elsewhere, as interleaved pixels'
//! do, is streamed instead ([`stream`]): every level in the one
//! pass down its rows, each level's ring filled by the level before it,
//! and every band's rows written once, straight to their places. The plane
//! is then read by no step, so no row is copied into a ring and none
//! waits.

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
        Self::turn_in(simd, ring, at, len);
    }
    /// [`turn`](Self::turn) with the next row in the ring at `at[last]`
    /// already.
    #[inline(always)]
    fn turn_in<S: Simd>(simd: S, ring: &mut [Self], at: &[usize], len: usize) {
        let last = at.len() - 1;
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
        turn_f32(simd, Some(fresh), ring, at, len);
    }
    #[inline(always)]
    fn turn_in<S: Simd>(simd: S, ring: &mut [f32], at: &[usize], len: usize) {
        turn_f32(simd, None, ring, at, len);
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
        turn_i16(simd, Some(fresh), ring, at, len);
    }
    #[inline(always)]
    fn turn_in<S: Simd>(simd: S, ring: &mut [i16], at: &[usize], len: usize) {
        turn_i16(simd, None, ring, at, len);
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

/// The most tile-components a transform streams at once ([`stream`]).
pub(crate) const JOINT: usize = 4;

/// Up to [`JOINT`] of something, one for each tile-component a transform
/// streams.
pub(crate) type Each<A> = [Option<A>; JOINT];

/// One of something, for a tile-component streamed alone.
pub(crate) fn one<A>(a: A) -> Each<A> {
    [Some(a), None, None, None]
}

/// Transforms the tile-components `planes`, each of the area `rect` and
/// `levels` levels deep, their rows from `feed`, as [`Forward::run`]
/// transforms each in place: every level in one pass down the rows
/// ([`cascade`]), each sample of a plane written once, with its band's
/// coefficient. The tile-components go down their rows together, a row of
/// each at a time, so that `feed` makes the rows of all of them at once;
/// each has the working memory of the [`Forward`] beside it in
/// `forwards`.
///
/// Its working memory, a ring of rows for each level, is reserved before
/// any sample is read: [`Error::OutOfMemory`] where the system refuses it.
pub(crate) fn stream<T: Lifting>(
    level: Level,
    forwards: Each<&mut Forward>,
    feed: &impl Feed<T>,
    mut planes: Each<&mut [T]>,
    rect: Rect,
    levels: u8,
) -> Result<(), Error> {
    // A tile-component for each plane, with the working memory beside it.
    let mut scratch: Each<&mut Scratch<T>> = [None, None, None, None];
    for ((s, f), plane) in scratch.iter_mut().zip(forwards).zip(&planes) {
        debug_assert_eq!(
            f.is_some(),
            plane.is_some(),
            "working memory for each plane"
        );
        if let (Some(f), Some(_)) = (f, plane) {
            let f = T::scratch(f);
            f.reserve(rect, levels)?;
            *s = Some(f);
        }
    }
    dispatch!(level, simd => cascade(simd, &mut scratch, feed, &mut planes, rect, levels));
    Ok(())
}

/// Where the rows a transform is streamed from come from ([`stream`]).
pub(crate) trait Feed<T> {
    /// Row `y` of each tile-component, into `rows`, which hold as many
    /// samples as a row has, the first tile-component's first.
    fn rows<S: Simd>(&self, simd: S, y: usize, rows: Each<&mut [T]>);
}

/// One level of a streamed transform ([`cascade`]): the region it splits,
/// at the top left of the plane, and where it has come to.
#[derive(Clone, Copy, Debug, Default)]
struct Stage {
    rw: usize,
    rh: usize,
    odd_x: bool,
    odd_y: bool,
    /// Its low-pass rows, and the low-pass samples of each row.
    nl: usize,
    nlx: usize,
    /// Its rows' stride in its ring, and where its ring starts among the
    /// rings of the levels after the first.
    stride: usize,
    ring: usize,
    /// Its next turn: the rows before it have come into its ring.
    n: usize,
}

/// [`stream`] for the instruction set of `simd`, each tile-component with
/// its own working memory, `s`, and plane, all of one geometry.
///
/// Each level is the pass [`decompose`] makes down its rows, turn by
/// turn, its ring filled from elsewhere: the first level's from `feed`,
/// and each other's by the level before it, whose low-pass rows' low-pass
/// halves (the band the next level splits) [`across`] writes straight into
/// it, so that the next level takes its turn on each as it comes. The
/// plane is read by no level, so every band's row goes to its place there
/// as soon as it is made, a high-pass row's too, and no low-pass band but
/// the last is written to it. Each sample has the same steps on the same
/// operands as in [`decompose`], so the coefficients are the same to the
/// bit.
#[inline(always)]
fn cascade<S: Simd, T: Lifting, F: Feed<T>>(
    simd: S,
    s: &mut Each<&mut Scratch<T>>,
    feed: &F,
    planes: &mut Each<&mut [T]>,
    rect: Rect,
    levels: u8,
) {
    let width = rect.width() as usize;
    // The levels that run, as `transform` runs them: up to the first whose
    // region is empty. Part 1 allows 32 levels, and the parameters hold a
    // component to them.
    let mut stages = [Stage::default(); 32];
    let mut count = 0;
    let (mut lo_len, mut hi_len, mut rings) = (0, 0, 0);
    for j in 0..levels.min(32) {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        let (odd_x, odd_y) = (r.x0 % 2 == 1, r.y0 % 2 == 1);
        let (nlx, nhx) = halves(rw, odd_x);
        if rw >= 2 {
            lo_len = lo_len.max(nlx + 2);
            hi_len = hi_len.max(nhx + 2);
        }
        let stride = stride(rw);
        stages[count] = Stage {
            rw,
            rh,
            odd_x,
            odd_y,
            nl: halves(rh, odd_y).0,
            nlx,
            stride,
            ring: rings,
            n: 0,
        };
        if count > 0 {
            rings += RING * stride;
        }
        count += 1;
    }
    let line = |y: usize| y * width..(y + 1) * width;
    let Some(first) = stages[..count].first().copied() else {
        // No level: the planes are the rows.
        for y in 0..rect.height() as usize {
            let mut rows: Each<&mut [T]> = [None, None, None, None];
            for (row, plane) in rows.iter_mut().zip(planes.iter_mut().flatten()) {
                *row = Some(&mut plane[line(y)]);
            }
            feed.rows(simd, y, rows);
        }
        return;
    };
    // The first level's ring, and those of the others, one after another.
    for s in s.iter_mut().flatten() {
        grown(&mut s.lo, lo_len);
        grown(&mut s.hi, hi_len);
        grown(&mut s.ring, RING * first.stride);
        grown(&mut s.rows_hi, rings);
    }
    let stages = &mut stages[..count];
    let steps = T::STEPS.len();
    // Each row from `feed` takes the first level's turn on it, and those
    // of the levels it sends rows to; then the turns past each level's last
    // row, which finish its rows and send the next level its last, a level
    // at a time from the first. One place takes every turn.
    let (mut y, mut flushed) = (0, 0);
    loop {
        let j = if y < first.rh {
            let at = (y % RING) * first.stride;
            let mut rows: Each<&mut [T]> = [None, None, None, None];
            for (row, s) in rows.iter_mut().zip(s.iter_mut().flatten()) {
                *row = Some(&mut s.ring[at..at + first.rw]);
            }
            feed.rows(simd, y, rows);
            y += 1;
            0
        } else {
            let end = |st: &Stage| if st.rh == 1 { 1 } else { st.rh + steps };
            while flushed < count && stages[flushed].n >= end(&stages[flushed]) {
                flushed += 1;
            }
            if flushed == count {
                break;
            }
            flushed
        };
        let mut k = j;
        while turn_each(simd, stages, k, s, planes, width) {
            k += 1;
        }
    }
}

/// Takes the next turn of level `j` of each tile-component of a streamed
/// transform ([`advance`]), its working memory in `s` and its plane in
/// `planes`. Says whether a row went to the next level's ring.
#[cfg_attr(not(debug_assertions), inline(always))]
fn turn_each<S: Simd, T: Lifting>(
    simd: S,
    stages: &mut [Stage],
    j: usize,
    s: &mut Each<&mut Scratch<T>>,
    planes: &mut Each<&mut [T]>,
    width: usize,
) -> bool {
    let mut sent = false;
    for (s, plane) in s.iter_mut().flatten().zip(planes.iter_mut().flatten()) {
        let Scratch {
            lo,
            hi,
            ring,
            rows_hi,
        } = &mut **s;
        sent = advance(simd, stages, j, ring, rows_hi, lo, hi, plane, width);
    }
    stages[j].n += 1;
    sent
}

/// Takes the next turn of level `j` of a streamed transform ([`cascade`]),
/// whose ring is `ring` for the first level and in `rings` for the others:
/// a turn of [`decompose`] whose row is in the ring already, and whose
/// rows go to the plane, all but the low-pass band's where a level follows,
/// which go into its ring. Says whether a row went there, so that the next
/// level takes its turn.
#[expect(
    clippy::too_many_arguments,
    reason = "the levels and the working memory they share"
)]
#[cfg_attr(not(debug_assertions), inline(always))]
fn advance<S: Simd, T: Lifting>(
    simd: S,
    stages: &[Stage],
    j: usize,
    ring: &mut [T],
    rings: &mut [T],
    lo: &mut [T],
    hi: &mut [T],
    plane: &mut [T],
    width: usize,
) -> bool {
    let st = stages[j];
    let n = st.n;
    let (rw, rh) = (st.rw, st.rh);
    let steps = T::STEPS.len();
    let o = usize::from(st.odd_y);
    let line = |y: usize| y * width..y * width + rw;
    // This level's ring, and the place of the next level's next row in its
    // own, where a level follows.
    let (mine, mut next): (&mut [T], Option<&mut [T]>) = match (j, stages.get(j + 1)) {
        (0, None) => (ring, None),
        (0, Some(nx)) => {
            let at = nx.ring + (nx.n % RING) * nx.stride;
            (ring, Some(&mut rings[at..at + nx.rw]))
        }
        (_, None) => (&mut rings[st.ring..], None),
        (_, Some(nx)) => {
            let (mine, after) = rings.split_at_mut(nx.ring);
            let at = (nx.n % RING) * nx.stride;
            (&mut mine[st.ring..], Some(&mut after[at..at + nx.rw]))
        }
    };
    let at = |m: usize| (m % RING) * st.stride;
    // The rows this turn finishes: a low-pass one and a high-pass one at
    // the most, each with whether it is low-pass.
    let mut done = [None, None];
    if rh == 1 {
        // One row: low-pass at an even place, and at an odd one high-pass,
        // doubled.
        if st.odd_y {
            for v in &mut mine[..rw] {
                *v = v.double();
            }
        }
        done[0] = Some((0, !st.odd_y));
    } else if (n + o).is_multiple_of(2) {
        // The steps run where row n - 1 is high-pass; the row waits in the
        // ring till then.
        if n > steps && n < rh {
            let mut rows = [0; 6];
            for (i, row) in rows[..steps + 2].iter_mut().enumerate() {
                *row = at(n + i - steps - 1);
            }
            T::turn_in(simd, mine, &rows[..steps + 2], rw);
        } else {
            // The rows either side of row m, reflected at the ends.
            let before = |m: usize| if m == 0 { 1 } else { m - 1 };
            let after = |m: usize| if m + 1 == rh { rh - 2 } else { m + 1 };
            for which in 0..steps {
                let Some(m) = n.checked_sub(1 + which) else {
                    break;
                };
                if m < rh {
                    step_at(simd, which, mine, rw, at(m), at(before(m)), at(after(m)));
                }
            }
        }
        done = [
            n.checked_sub(steps).filter(|&m| m < rh).map(|m| (m, true)),
            (n + 1)
                .checked_sub(steps)
                .filter(|&m| m < rh)
                .map(|m| (m, false)),
        ];
    }
    // Each row to its place: a low-pass row's low-pass half into the next
    // level's ring where one follows.
    let mut sent = false;
    for (m, low) in done.into_iter().flatten() {
        let row = &mine[at(m)..at(m) + rw];
        let y = if low { m / 2 } else { st.nl + m / 2 };
        let (pl, ph) = plane[line(y)].split_at_mut(st.nlx);
        let dst = match next.as_deref_mut() {
            Some(next) if low => {
                sent = true;
                next
            }
            _ => pl,
        };
        across(simd, lo, hi, row, dst, ph, st.odd_x);
    }
    sent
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
/// wait ([`waiting`]), or, where the transform is streamed ([`cascade`]),
/// the rings of the levels after the first, if they take more.
fn needs(rect: Rect, levels: u8) -> [usize; 4] {
    let (mut lo, mut hi, mut ring, mut rows_hi) = (0, 0, 0, 0);
    let mut rings = 0;
    for j in 0..levels {
        let r = rect_at_level(rect, u32::from(j));
        let (rw, rh) = (r.width() as usize, r.height() as usize);
        if rw == 0 || rh == 0 {
            break;
        }
        ring = ring.max(RING * stride(rw));
        if j > 0 {
            rings += RING * stride(rw);
        }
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
    [lo, hi, ring, rows_hi.max(rings)]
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
        across_into(simd, lo, hi, first, &mut plane[..rw], odd_x);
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
                across_into(simd, lo, hi, row, &mut plane[line(m / 2)], odd_x);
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
                across_into(simd, lo, hi, row, to, odd_x);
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

/// Transforms row `src` into its low-pass half, `dst_lo`, and its
/// high-pass half, `dst_hi`; its first sample lies on an odd place where
/// `odd`. `lo` and `hi` hold its halves with a reflected sample at each
/// end.
#[inline(always)]
fn across<S: Simd, T: Lifting>(
    simd: S,
    lo: &mut [T],
    hi: &mut [T],
    src: &[T],
    dst_lo: &mut [T],
    dst_hi: &mut [T],
    odd: bool,
) {
    let n = src.len();
    if n < 2 {
        if let Some(&v) = src.first() {
            // Its one sample is the low-pass half, or doubled the
            // high-pass half.
            let d = if odd {
                dst_hi.first_mut().map(|d| (d, v.double()))
            } else {
                dst_lo.first_mut().map(|d| (d, v))
            };
            if let Some((d, v)) = d {
                *d = v;
            }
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
    dst_lo.copy_from_slice(&lo[1..=nl]);
    dst_hi.copy_from_slice(&hi[1..=nh]);
}

/// [`across`] into a row `dst` of the plane, its low-pass half first.
#[cfg_attr(not(debug_assertions), inline(always))]
fn across_into<S: Simd, T: Lifting>(
    simd: S,
    lo: &mut [T],
    hi: &mut [T],
    src: &[T],
    dst: &mut [T],
    odd: bool,
) {
    let (dst_lo, dst_hi) = dst.split_at_mut(halves(src.len(), odd).0);
    across(simd, lo, hi, src, dst_lo, dst_hi, odd);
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
/// to `n`, at `at[0]` to `at[5]`, `n` from `fresh`, or in the ring already
/// where there is none: each column's four steps on the rows the turn
/// takes, in registers, each sample read and written once. Each step's
/// arithmetic is [`kernels::lift_f32`]'s, its operands in the same order.
#[inline(always)]
fn turn_f32<S: Simd>(simd: S, fresh: Option<&[f32]>, ring: &mut [f32], at: &[usize], len: usize) {
    let row = |i: usize| at[i]..at[i] + len;
    let Ok([r0, r1, r2, r3, r4, r5]) =
        ring.get_disjoint_mut([row(0), row(1), row(2), row(3), row(4), row(5)])
    else {
        debug_assert!(false, "rows of the ring overlap: {at:?}");
        return;
    };
    let [alpha, beta, gamma, delta] = LIFT;
    let lift = [
        f32x16::splat(simd, alpha),
        f32x16::splat(simd, beta),
        f32x16::splat(simd, gamma),
        f32x16::splat(simd, delta),
    ];
    let (c0, t0) = r0.as_chunks::<N>();
    let (c1, t1) = r1.as_chunks_mut::<N>();
    let (c2, t2) = r2.as_chunks_mut::<N>();
    let (c3, t3) = r3.as_chunks_mut::<N>();
    let (c4, t4) = r4.as_chunks_mut::<N>();
    let (c5, t5) = r5.as_chunks_mut::<N>();
    let rows = c0.iter().zip(c1).zip(c2).zip(c3).zip(c4);
    if let Some(fresh) = fresh {
        let (fs, ft) = fresh[..len].as_chunks::<N>();
        for (((((x0, x1), x2), x3), x4), (f, x5)) in rows.zip(fs.iter().zip(c5)) {
            let v5 = f32x16::from_slice(simd, f);
            v5.store_slice(x5);
            column_f32(simd, lift, v5, x0, x1, x2, x3, x4);
        }
        t5.copy_from_slice(ft);
    } else {
        for (((((x0, x1), x2), x3), x4), x5) in rows.zip(c5.iter()) {
            column_f32(simd, lift, f32x16::from_slice(simd, x5), x0, x1, x2, x3, x4);
        }
    }
    kernels::lift_f32(t4, t3, t5, alpha);
    kernels::lift_f32(t3, t2, t4, beta);
    kernels::lift_f32(t2, t1, t3, gamma);
    kernels::lift_f32(t1, t0, t2, delta);
}

/// The four steps of a turn of the 9/7 on one vector of each of its rows,
/// `v5` the newest row's ([`turn_f32`]).
#[expect(
    clippy::too_many_arguments,
    reason = "a vector of each of the six rows a turn takes"
)]
#[cfg_attr(not(debug_assertions), inline(always))]
fn column_f32<S: Simd>(
    simd: S,
    [va, vb, vg, vd]: [f32x16<S>; 4],
    v5: f32x16<S>,
    x0: &[f32; N],
    x1: &mut [f32; N],
    x2: &mut [f32; N],
    x3: &mut [f32; N],
    x4: &mut [f32; N],
) {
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
/// to `n`, at `at[0]` to `at[3]`, `n` from `fresh`, or in the ring already
/// where there is none: each column's two steps in registers, as
/// [`turn_f32`] takes the 9/7's.
#[inline(always)]
fn turn_i16<S: Simd>(simd: S, fresh: Option<&[i16]>, ring: &mut [i16], at: &[usize], len: usize) {
    let row = |i: usize| at[i]..at[i] + len;
    let Ok([r0, r1, r2, r3]) = ring.get_disjoint_mut([row(0), row(1), row(2), row(3)]) else {
        debug_assert!(false, "rows of the ring overlap: {at:?}");
        return;
    };
    let (c0, t0) = r0.as_chunks::<W>();
    let (c1, t1) = r1.as_chunks_mut::<W>();
    let (c2, t2) = r2.as_chunks_mut::<W>();
    let (c3, t3) = r3.as_chunks_mut::<W>();
    let rows = c0.iter().zip(c1).zip(c2);
    if let Some(fresh) = fresh {
        let (fs, ft) = fresh[..len].as_chunks::<W>();
        for (((x0, x1), x2), (f, x3)) in rows.zip(fs.iter().zip(c3)) {
            let v3 = i16x32::from_slice(simd, f);
            v3.store_slice(x3);
            column_i16(simd, v3, x0, x1, x2);
        }
        t3.copy_from_slice(ft);
    } else {
        for (((x0, x1), x2), x3) in rows.zip(c3.iter()) {
            column_i16(simd, i16x32::from_slice(simd, x3), x0, x1, x2);
        }
    }
    kernels::predict_i16(t2, t1, t3);
    kernels::update_i16(t1, t0, t2);
}

/// The two steps of a turn of the 5/3 on one vector of each of its rows,
/// `v3` the newest row's ([`turn_i16`]).
#[cfg_attr(not(debug_assertions), inline(always))]
fn column_i16<S: Simd>(
    simd: S,
    v3: i16x32<S>,
    x0: &[i16; W],
    x1: &mut [i16; W],
    x2: &mut [i16; W],
) {
    let v1 = i16x32::from_slice(simd, x1);
    let v2 = i16x32::from_slice(simd, x2) - ((v1 + v3) >> 1);
    v2.store_slice(x2);
    let v1 = v1 + ((i16x32::from_slice(simd, x0) + v2 + 2) >> 2);
    v1.store_slice(x1);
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
