//! The kernels the line-based synthesis runs, in scalar form: each is the
//! reference its vector forms are tested against. Targets without vectors
//! run the vector forms through `fearless_simd`'s scalar fallback; these
//! kernels run the line tails the vector forms leave, and the paths with no
//! vector form: the 5/3 in `i32`, its transfers, and the reversible colour
//! transform in `i32`.
//!
//! A lifting step updates a line from the sum of two others, sample by
//! sample: horizontally, one half of a line from the other half read at two
//! offsets; vertically, a row from the rows above and below it. Integer
//! kernels never overflow, since hostile data, and the padding they may
//! run over, can hold any value: the 5/3's in 32 and 64 bits wrap, and
//! those in 16 bits, the 9/7's and the 5/3's, saturate.
//!
//! The irreversible wavelet in 16 bits works on samples with 13 fraction
//! bits, a component's whole range spanning `1 << 13`, and multiplies with
//! rounding high multiplies (`(a * b + (1 << 14)) >> 15`, the arithmetic of
//! x86's `pmulhrsw`). Across a line the odd samples are held at half their
//! value through the steps and doubled after the last, which keeps every
//! factor below 1 and every intermediate of an image's transform, noise
//! and the patterns that take each furthest included, within the 16-bit
//! range. Down the columns every sample is at its own value, which fits
//! there: the last step, whose factor is past 1, adds its neighbours' sum
//! and the sum's product by the rest. A factor too small to keep its
//! precision in Q15 is taken at 8 times its value and the product shifted
//! back.
//!
//! A sample held at half its value is rounded at twice the step. Held so
//! down the columns too, a high-pass row went through the steps across it
//! at half, and its own high-pass samples entered at a quarter: most of
//! what a decode's samples lay from floating point's came from there. The
//! third step's two neighbours are the largest samples a transform holds,
//! and their sum alone may pass 16 bits, so that step takes each one's
//! product and sums those.
//!
//! What a decode makes of a codestream's first bytes is not an image's
//! transform: where a code-block's data is cut, a coefficient may come out
//! several times what the whole file gives it. Nor is a damaged
//! codestream's, though it may parse without a warning: an image's
//! coefficients synthesised on another geometry than theirs came out two
//! to three times the range from its middle. A level's low-pass samples
//! enter at K squared times their value, and a step adds two of them: a
//! flat area further than about 1.3 times the component's range from its
//! middle, 338 code values from 128 in 8 bits, takes that sum past 16
//! bits. So every sum and difference of the 16-bit 9/7 and of its colour
//! transform saturates: a sample that far out stays on its side of the
//! range, where the output's clamp takes it, rather than coming back from
//! the other. What saturated is not what floating point computes, so
//! samples beside a wide area that far out may lie some code values from
//! its own.
//!
//! It takes all of them. A step takes one large term from another, so a
//! sum cut short leaves its sample further out, and further again at each
//! level, until what a sample becomes, the scaling between levels or the
//! colour transform passes 16 bits in its turn: with the sums alone
//! saturating, a wide area still came back from the other end. A
//! saturating sum is one instruction as a wrapping one is, on fewer of a
//! processor's ports: about 1% of the decode of a codestream's first
//! bytes, where the transform is most of the work, and nothing that
//! shows in a whole file's.

use crate::tier1::fast::NEG;

/// Fraction bits of the 16-bit irreversible path.
pub(crate) const FIX: u32 = 13;

pub(crate) use super::K;
use super::{ICT_CB_B, ICT_CB_G, ICT_CR_G, ICT_CR_R};

// The 9/7 lifting parameters in `f32`: the nearest `f32` to each of the
// parent module's, but beta, one ulp larger in magnitude.
pub(crate) const ALPHA: f32 = -1.586_134_3;
pub(crate) const BETA: f32 = -0.052_980_12;
pub(crate) const GAMMA: f32 = 0.882_911_1;
pub(crate) const DELTA: f32 = 0.443_506_87;

/// The lifting factors in Q15, for odd samples held at half their value:
/// 2 delta, gamma / 2, -2 beta at 8 times its value, and -alpha / 2.
///
/// Beta's and alpha's are each one above the nearest. A flat area comes
/// through a direction's steps at 1 - 4 beta gamma times its value in the
/// even samples and at 2 alpha times that less 2 gamma in the odd ones,
/// which is 1 / K for both, and gamma / 2 at its nearest is 3 parts in
/// 100,000 high: with the nearest of the others the odd samples came out
/// a part in 10,000 low at each level, a twelfth of a code value over six
/// levels for an area at either end of the range. With these every sample
/// of a level is within a part in 100,000.
pub(crate) const Q_DELTA: i16 = 29066;
pub(crate) const Q_GAMMA: i16 = 14466;
pub(crate) const Q_BETA: i16 = 27778;
pub(crate) const Q_ALPHA: i16 = 25988;

/// The lifting factors in Q15, for samples all at their value: delta,
/// gamma, -beta at 8 times its value, and -alpha less 1.
pub(crate) const Q_DELTA_WHOLE: i16 = 14533;
pub(crate) const Q_GAMMA_WHOLE: i16 = 28931;
pub(crate) const Q_BETA_WHOLE: i16 = 13888;
pub(crate) const Q_ALPHA_WHOLE: i16 = 19206;

/// The irreversible colour transform's factors ([`ICT_CR_R`] and its
/// siblings) in Q15, each the nearest: each factor below 1 as is, and each
/// above 1 less 1.
pub(crate) const Q_CR_R: i16 = 13173; // 1.402 - 1
pub(crate) const Q_CB_B: i16 = 25297; // 1.772 - 1
pub(crate) const Q_CB_G: i16 = 11277; // 0.344136
pub(crate) const Q_CR_G: i16 = 23401; // 0.714136

/// The irreversible colour transform's factors in `f32`: red's and blue's
/// the nearest to [`ICT_CR_R`] and [`ICT_CB_B`], and green's the nearest
/// to BT.601's to six decimals, 0.344136 and 0.714136. Components of up
/// to 16 bits take them, where they lie within 0.04 of a code value of
/// the exact factors: the nearest to those moved a sample by a code value
/// in about a million, in every set of test codestreams and textures
/// decoded, leaving about as many planes nearer OpenJPEG's decode as
/// further, and slightly further over all. Deeper components take the
/// exact factors, in `f64`.
pub(crate) const CR_R: f32 = ICT_CR_R as f32;
pub(crate) const CB_G: f32 = 0.344_136;
pub(crate) const CR_G: f32 = 0.714_136;
pub(crate) const CB_B: f32 = ICT_CB_B as f32;

/// A rounding high multiply.
#[inline(always)]
pub(crate) fn mulhrs(a: i16, b: i16) -> i16 {
    ((i32::from(a) * i32::from(b) + (1 << 14)) >> 15) as i16
}

/// A factor as Q15, for factors below 1.
pub(crate) fn q15(f: f64) -> i16 {
    (f * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

// 5/3 in integers (T.800 F.3.8.1).
//
// In 16 bits, a step's term is worked out whole and what the sample
// becomes saturates. The 16-bit 5/3 takes components of up to 8 bits whose
// coefficients have up to 14 bit-planes, and an image's never pass 16 bits
// at any step; but a codestream can give any coefficients of that many
// planes, and one step on them can reach two and a half times 2^14. A sum
// of two samples that wrapped there came back from the other end, so that
// a sample the 32-bit path takes to 255 came out 0: saturated, it stays at
// the end of the range it lies past, as the output's clamp takes it, and
// any step whose result fits 16 bits gives the 32-bit path's.

/// `floor((a + b) / 2)`, which no pair of 16-bit samples takes past 16
/// bits, worked out without their sum, which may pass.
#[inline(always)]
pub(crate) fn half_sum(a: i16, b: i16) -> i16 {
    (a & b) + ((a ^ b) >> 1)
}

/// The update step's term, `floor((a + b + 2) / 4)` (Formula F-5): half of
/// [`half_sum`] rounded up, which is the same.
#[inline(always)]
pub(crate) fn update_term(a: i16, b: i16) -> i16 {
    let h = half_sum(a, b);
    h - (h >> 1)
}

pub(crate) fn rev_update_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_sub(update_term(a, b));
    }
}

pub(crate) fn rev_predict_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_add(half_sum(a, b));
    }
}

pub(crate) fn rev_update_i32(x: &mut [i32], a: &[i32], b: &[i32]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_sub(a.wrapping_add(b).wrapping_add(2) >> 2);
    }
}

pub(crate) fn rev_predict_i32(x: &mut [i32], a: &[i32], b: &[i32]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.wrapping_add(a.wrapping_add(b) >> 1);
    }
}

// 9/7 in 16-bit fixed point. The sum of the two neighbours, and what a
// sample becomes, each saturate.

pub(crate) fn irr_delta_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_sub(mulhrs(a.saturating_add(b), Q_DELTA));
    }
}

pub(crate) fn irr_gamma_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_sub(mulhrs(a.saturating_add(b), Q_GAMMA));
    }
}

/// The third step's term at 8 times its value: each neighbour's product by
/// the factor `q`, summed. Not their sum's product: the neighbours are the
/// largest samples a transform holds, and two of them may pass 16 bits
/// where no other step's two do.
#[inline(always)]
fn beta_term(a: i16, b: i16, q: i16) -> i16 {
    mulhrs(a, q).saturating_add(mulhrs(b, q))
}

/// A sample with the third step's term, `term` at 8 times its value,
/// rounded to the sample's last bit. A term halfway between two samples
/// goes up where the sample is odd and down where it is even: one term in
/// eight is halfway, and all of them going up lifted a level's samples by
/// a sixteenth of that bit, and a decode's by more at each level, which
/// the last step spreads to the odd samples three times over.
#[inline(always)]
fn add_beta(x: i16, term: i16) -> i16 {
    x.saturating_add(term.saturating_add(3 + (x & 1)) >> 3)
}

pub(crate) fn irr_beta_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = add_beta(*x, beta_term(a, b, Q_BETA));
    }
}

pub(crate) fn irr_alpha_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_add(mulhrs(a.saturating_add(b), Q_ALPHA));
    }
}

// The same steps on samples all at their value, as the columns hold
// them.

pub(crate) fn irr_delta_whole_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_sub(mulhrs(a.saturating_add(b), Q_DELTA_WHOLE));
    }
}

pub(crate) fn irr_gamma_whole_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = x.saturating_sub(mulhrs(a.saturating_add(b), Q_GAMMA_WHOLE));
    }
}

pub(crate) fn irr_beta_whole_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x = add_beta(*x, beta_term(a, b, Q_BETA_WHOLE));
    }
}

/// The last step: the neighbours' sum, and its product by -alpha less 1.
pub(crate) fn irr_alpha_whole_i16(x: &mut [i16], a: &[i16], b: &[i16]) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        let s = a.saturating_add(b);
        *x = x.saturating_add(mulhrs(s, Q_ALPHA_WHOLE)).saturating_add(s);
    }
}

/// Doubles odd samples held at half their value, saturating.
pub(crate) fn double_i16(x: &mut [i16]) {
    for x in x {
        *x = x.saturating_add(*x);
    }
}

/// Multiplies by a factor between 1 and 2, saturating.
pub(crate) fn scale_i16(x: &mut [i16], f: f32) {
    let q = q15(f64::from(f) - 1.0);
    for x in x {
        *x = x.saturating_add(mulhrs(*x, q));
    }
}

// 9/7 in floating point.

pub(crate) fn irr_step_f32(x: &mut [f32], a: &[f32], b: &[f32], c: f32) {
    for ((x, &a), &b) in x.iter_mut().zip(a).zip(b) {
        *x -= c * (a + b);
    }
}

pub(crate) fn scale_f32(x: &mut [f32], f: f32) {
    for x in x {
        *x *= f;
    }
}

/// Where a level's lines are synthesised horizontally in their two
/// halves, the same for every line of the level. Places are indices of a
/// half's buffer.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Across {
    /// Each lifting step's samples: where they start in the half the step
    /// updates, where the other half's start, the first of the two each is
    /// updated from, and how many there are, none where the step has
    /// nothing to update. The first and third steps update the low-pass
    /// half and the others the high-pass half.
    pub(crate) steps: [(usize, usize, usize); 4],
    /// The low-pass samples of the columns synthesised: where they start
    /// and how many.
    pub(crate) lo: (usize, usize),
    /// Their high-pass samples.
    pub(crate) hi: (usize, usize),
    /// Whether the first of the columns is a low-pass sample.
    pub(crate) lo_first: bool,
}

/// The most pairs of samples a sweep of a line takes at a time
/// ([`Across::sweep`]): the 16-bit lanes of the widest vector. A sweep of
/// floating-point samples takes half as many, its 32-bit lanes.
pub(crate) const SWEEP: usize = 32;

impl Across {
    /// The plan for the columns `cols` of a line at the positions `line`,
    /// each from its first to one past its last, in halves that hold their
    /// first sample at `pad`.
    pub(crate) fn new(line: (u32, u32), cols: (u32, u32), pad: usize) -> Self {
        let mut plan = Self::default();
        let (x0, x1) = (i64::from(line.0), i64::from(line.1));
        if x1 - x0 < 2 {
            return plan;
        }
        let even_first = x0 % 2 == 0;
        // The halves' first positions.
        let xl = x0 + i64::from(!even_first);
        let xh = x0 + i64::from(even_first);
        // The columns synthesised: each step's results reach one position
        // further in, so the columns' own are exact from the halves'
        // samples four positions either side of them, which may be the
        // extension's.
        let (c0, c1) = (i64::from(cols.0), i64::from(cols.1));
        for (s, step) in plan.steps.iter_mut().enumerate() {
            let s = s as i64 + 1;
            // Positions this step updates: of its parity, within
            // c0 - 4 + s..c1 + 4 - s.
            let (lo, hi) = (c0 - 4 + s, c1 + 4 - s);
            let updates_even = s % 2 == 1;
            let first = if updates_even { xl } else { xh };
            let i0 = (lo - first).div_euclid(2) + i64::from((lo - first).rem_euclid(2) != 0);
            let i1 = (hi - first + 1).div_euclid(2);
            if i1 <= i0 {
                continue;
            }
            // The other half's offset: the neighbour before is at
            // index i - 1 when this half starts first, else at i.
            let off = if updates_even == even_first { -1 } else { 0 };
            *step = (
                (pad as i64 + i0) as usize,
                (pad as i64 + i0 + off) as usize,
                (i1 - i0) as usize,
            );
        }
        // The columns' samples of each half.
        let lo_len = ((c1 + 1) / 2 - (c0 + 1) / 2) as usize;
        let hi_len = (c1 - c0) as usize - lo_len;
        plan.lo = (pad + ((c0 + 1) / 2 - (x0 + 1) / 2) as usize, lo_len);
        plan.hi = (pad + (c0 / 2 - x0 / 2) as usize, hi_len);
        plan.lo_first = c0 % 2 == 0;
        plan
    }

    /// Where a sweep of the line starts: the places in the low-pass and
    /// high-pass halves of the pair the columns start in, an even sample
    /// and the odd one after it. `None` where halves of `lo` and `hi`
    /// samples do not hold what a sweep of `out` columns reads: it takes
    /// `pairs` pairs at a time, at most [`SWEEP`], the first from as many
    /// before the columns' own, and reads each whole. Halves that hold what
    /// a sweep of [`SWEEP`] pairs reads hold what one of fewer does.
    pub(crate) fn sweep(
        &self,
        pairs: usize,
        lo: usize,
        hi: usize,
        out: usize,
    ) -> Option<(usize, usize)> {
        let l = self.lo.0.checked_sub(usize::from(!self.lo_first))?;
        let h = self.hi.0;
        let reach = out.div_ceil(2 * pairs) * pairs + 2;
        (l + 2 >= pairs && h + 1 >= pairs && l + reach <= lo && h + reach <= hi).then_some((l, h))
    }
}

/// Synthesises a line horizontally from its halves `lo` and `hi`, extended
/// already, into `out`: the first `steps` lifting steps of `plan`, each run
/// by `step` from its number, then the high-pass samples restored and the
/// halves interleaved. The halves are left as the steps made them, which a
/// line's synthesis need not do: nothing reads them again.
///
/// A line's steps run under one dispatch this way, where the vector forms
/// take it: a dispatch for each step costs about what a step over a short
/// line does.
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "a line's halves and plan, and the three kernels of its sample type"
)]
pub(crate) fn across<T>(
    lo: &mut [T],
    hi: &mut [T],
    out: &mut [T],
    plan: &Across,
    steps: usize,
    step: impl Fn(usize, &mut [T], &[T], &[T]),
    restore: impl Fn(&mut [T]),
    interleave: impl Fn(&mut [T], &[T], &[T], bool),
) {
    for (s, &(xs, os, len)) in plan.steps[..steps].iter().enumerate() {
        if len == 0 {
            continue;
        }
        let (x, other) = if s % 2 == 0 {
            (&mut *lo, &*hi)
        } else {
            (&mut *hi, &*lo)
        };
        step(
            s,
            &mut x[xs..xs + len],
            &other[os..os + len],
            &other[os + 1..os + 1 + len],
        );
    }
    let (lo_at, lo_len) = plan.lo;
    let (hi_at, hi_len) = plan.hi;
    restore(&mut hi[hi_at..hi_at + hi_len]);
    interleave(
        out,
        &lo[lo_at..lo_at + lo_len],
        &hi[hi_at..hi_at + hi_len],
        plan.lo_first,
    );
}

/// How the lines of a level held whole lie for their horizontal synthesis
/// in groups ([`vector::across_fix_groups`](super::vector::across_fix_groups)):
/// each line's halves at the start of a group of `group` samples, the
/// halves of line `i` at `i * group` of their buffers, with no margin, and
/// each line synthesised into `2 * group` samples of its row, the first
/// `lo + hi` its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Groups {
    /// The samples from one line's half to the next: 8 or 16.
    pub(crate) group: usize,
    /// The lines.
    pub(crate) lines: usize,
    /// The samples of each line's low-pass half, and of its high-pass half,
    /// at least one each.
    pub(crate) lo: usize,
    pub(crate) hi: usize,
    /// Whether a line's first sample is a low-pass sample.
    pub(crate) lo_first: bool,
}

/// The samples a step over a level's lines, held whole, runs on to where
/// its halves have room: the narrower vector's lanes ([`across_tight`]).
pub(crate) const WHOLE_RUN: usize = 16;

/// Synthesises lines horizontally from their halves, extended already, as
/// [`across`] does each line: `lo` and `hi` hold the lines' halves `stride`
/// samples apart, each laid out as `plan` says, and `out` the lines
/// `out_stride` samples apart, the plan's columns of each. `interleave`
/// takes a line's row, its halves from their first samples to the end of
/// the buffers, and how many samples of each are the line's.
///
/// Each step runs once over every line, from the first line's first sample
/// the step updates to the last line's last, the samples between the lines'
/// included: those a step makes there are of no line, and no later step
/// reads them, for each step reads only the samples the step before it made
/// (positions within four, then three, two and one of the columns), and the
/// first only those the extension filled. On short lines a call for each
/// step of each line costs many times the arithmetic.
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "a level's halves, their stride and plan, and the three kernels of its sample type"
)]
pub(crate) fn across_tight<T>(
    lo: &mut [T],
    hi: &mut [T],
    stride: usize,
    out: &mut [T],
    out_stride: usize,
    plan: &Across,
    steps: usize,
    step: impl Fn(usize, &mut [T], &[T], &[T]),
    restore: impl Fn(&mut [T]),
    interleave: impl Fn(&mut [T], &[T], &[T], (usize, usize), bool),
) {
    let (lo_at, lo_len) = plan.lo;
    let (hi_at, hi_len) = plan.hi;
    let width = lo_len + hi_len;
    if width == 0 || out_stride < width || out.len() < out_stride {
        return;
    }
    let lines = out.len() / out_stride;
    let span = (lines - 1) * stride;
    // A step's samples, run on to whole vectors where the halves have room
    // past the last line's: what it makes past them, as between the lines,
    // no later step reads, and the vectors' kernels then leave no samples
    // to take one at a time.
    let whole = |n: usize, room: usize| n.next_multiple_of(WHOLE_RUN).min(room).max(n);
    for (s, &(xs, os, len)) in plan.steps[..steps].iter().enumerate() {
        if len == 0 {
            continue;
        }
        let (x, other) = if s % 2 == 0 {
            (&mut *lo, &*hi)
        } else {
            (&mut *hi, &*lo)
        };
        let n = whole(span + len, (x.len() - xs).min(other.len() - os - 1));
        step(
            s,
            &mut x[xs..xs + n],
            &other[os..os + n],
            &other[os + 1..os + 1 + n],
        );
    }
    let m = whole(span + hi_len, hi.len() - hi_at);
    restore(&mut hi[hi_at..hi_at + m]);
    // Each line's row whole, and its halves from their first samples on:
    // a line of 16-bit samples is interleaved a whole vector at a time.
    for (i, out) in out.chunks_exact_mut(out_stride).enumerate() {
        let at = i * stride;
        interleave(
            out,
            &lo[at + lo_at..],
            &hi[at + hi_at..],
            (lo_len, hi_len),
            plan.lo_first,
        );
    }
}

/// The lifting steps down the columns of a level's lines, held whole:
/// `even` holds its even lines and `odd` its odd lines, `w` samples each,
/// the level's first line even where `even_first`. The first and third of
/// `steps` steps update the even lines, the second and fourth the odd; a
/// line is updated from the lines either side of it, of the other parity,
/// reflected into the level at its first and last lines. The lines whose
/// neighbours both lie inside the level are updated in one call to `step`,
/// the rest one at a time.
#[inline(always)]
pub(crate) fn lift_lines<T>(
    even: &mut [T],
    odd: &mut [T],
    w: usize,
    even_first: bool,
    steps: usize,
    step: impl Fn(usize, &mut [T], &[T], &[T]),
) {
    if w == 0 {
        return;
    }
    // The lines of each parity, worked out once: a division for each step
    // costs about what a step over a small level's lines does.
    let (evens, odds) = (even.len() / w, odd.len() / w);
    for s in 0..steps {
        let (updated, from, n, m) = if s % 2 == 0 {
            (&mut *even, &*odd, evens, odds)
        } else {
            (&mut *odd, &*even, odds, evens)
        };
        if n == 0 || m == 0 {
            continue;
        }
        // The lines either side of updated line k are lines k - 1 and k of
        // the other parity where the updated lines start the level, else k
        // and k + 1; reflected, the first and last are taken twice.
        let first = even_first == (s % 2 == 0);
        let (before, after) = if first { (-1, 0) } else { (0, 1) };
        let at = |i: isize| i.clamp(0, m as isize - 1) as usize * w;
        let lo = usize::from(first);
        let hi = n.min((m as isize - after) as usize).max(lo);
        if hi > lo {
            let a = at(lo as isize + before);
            let b = at(lo as isize + after);
            let len = (hi - lo) * w;
            step(
                s,
                &mut updated[lo * w..hi * w],
                &from[a..a + len],
                &from[b..b + len],
            );
        }
        for k in (0..lo).chain(hi..n) {
            let (a, b) = (at(k as isize + before), at(k as isize + after));
            step(
                s,
                &mut updated[k * w..(k + 1) * w],
                &from[a..a + w],
                &from[b..b + w],
            );
        }
    }
}

/// Interleaves `lo` and `hi` into `out`, `lo`'s first sample first when
/// `lo_first`, `out.len()` samples in all.
pub(crate) fn interleave<T: Copy>(out: &mut [T], lo: &[T], hi: &[T], lo_first: bool) {
    let (first, second) = if lo_first { (lo, hi) } else { (hi, lo) };
    let half = out.len() / 2;
    let (pairs, rest) = out.as_chunks_mut::<2>();
    for ((pair, &f), &s) in pairs.iter_mut().zip(first).zip(second) {
        *pair = [f, s];
    }
    if let ([last], Some(&f)) = (rest, first.get(half)) {
        *last = f;
    }
}

// The transfer from Tier-1: magnitudes at twice their value, with the half
// bit, and the sign in the top bit.

/// A code-block's rows, one after another, each given to `row` with the
/// samples it becomes: `mags` holds the rows, `width` magnitudes each, and
/// `out` the block's samples from its first, rows `stride` apart.
#[inline(always)]
pub(crate) fn block<T>(
    out: &mut [T],
    stride: usize,
    mags: &[u32],
    width: usize,
    row: impl Fn(&mut [T], &[u32]),
) {
    if width == 0 || stride == 0 {
        return;
    }
    for (o, m) in out.chunks_mut(stride).zip(mags.chunks_exact(width)) {
        row(&mut o[..width], m);
    }
}

/// 5/3: the half bit dropped, saturated at `i16::MAX`.
pub(crate) fn transfer_rev_i16(out: &mut [i16], mags: &[u32], _: f32) {
    for (o, &m) in out.iter_mut().zip(mags) {
        let v = ((m & !NEG) >> 1).min(i16::MAX as u32) as i16;
        *o = if m & NEG != 0 { -v } else { v };
    }
}

pub(crate) fn transfer_rev_i32(out: &mut [i32], mags: &[u32], _: f32) {
    for (o, &m) in out.iter_mut().zip(mags) {
        let v = ((m & !NEG) >> 1) as i32;
        *o = if m & NEG != 0 { -v } else { v };
    }
}

/// 9/7 in 16-bit fixed point: a magnitude at twice its value, `m`, times the
/// factor `f` in `f32`, rounded half to even and saturated at `i16::MAX`.
/// Every 9/7 sample in 16 bits is dequantised by this, whichever Tier-1
/// decoder gave it, its vector form included.
#[inline(always)]
pub(crate) fn dequantise_i16(m: u64, neg: bool, f: f32) -> i16 {
    let v = (m as f32 * f).round_ties_even().min(32767.0) as i16;
    if neg { -v } else { v }
}

/// 9/7 in `f32`: a magnitude at twice its value, `m`, times the factor `f`
/// in `f32`. Every 9/7 sample in `f32` is dequantised by this, whichever
/// Tier-1 decoder gave it, its vector form included.
#[inline(always)]
pub(crate) fn dequantise_f32(m: u64, neg: bool, f: f32) -> f32 {
    let v = m as f32 * f;
    if neg { -v } else { v }
}

/// 9/7: [`dequantise_i16`] of each magnitude.
pub(crate) fn transfer_irr_i16(out: &mut [i16], mags: &[u32], f: f32) {
    for (o, &m) in out.iter_mut().zip(mags) {
        *o = dequantise_i16(u64::from(m & !NEG), m & NEG != 0, f);
    }
}

/// 9/7: [`dequantise_f32`] of each magnitude.
pub(crate) fn transfer_irr_f32(out: &mut [f32], mags: &[u32], f: f32) {
    for (o, &m) in out.iter_mut().zip(mags) {
        *o = dequantise_f32(u64::from(m & !NEG), m & NEG != 0, f);
    }
}

/// The bit-planes of the most a band's magnitudes may have for a strip of
/// `f32` samples to hold them in 16 bits as they come ([`held_i16`]): a
/// magnitude at twice its value, with the half bit, then has 15.
pub(crate) const HELD_PLANES: i32 = 14;

/// One of Tier-1's magnitudes at twice its value, `m`, the sign in the top
/// bit, held as it comes in 16 bits, for the `f32` 9/7 to dequantise later
/// ([`unheld_f32`]): the sign in the top bit and the magnitude in the 15
/// below, where it has no more ([`HELD_PLANES`]).
#[inline(always)]
pub(crate) fn held_i16(m: u32) -> i16 {
    let m = m.cast_signed();
    (((m >> 31) & -0x8000) | (m & 0x7FFF)) as i16
}

/// A sample of the generic decoder, its magnitude at twice its value `m`
/// and its sign, held as [`held_i16`] holds one of the specialised
/// decoder's; `m` has at most 15 bits.
pub(crate) fn held_sample(m: u64, neg: bool, _: f32) -> i16 {
    held_i16((m as u32 & 0x7FFF) | if neg { NEG } else { 0 })
}

/// [`held_i16`] of each magnitude.
pub(crate) fn transfer_held(out: &mut [i16], mags: &[u32]) {
    for (o, &m) in out.iter_mut().zip(mags) {
        *o = held_i16(m);
    }
}

/// A sample held as [`held_i16`] holds it, dequantised by `f`: the bits
/// [`dequantise_f32`] gives its magnitude and sign, by the conversion and
/// product it takes, the sign put on as the vector form of
/// [`transfer_irr_f32`] puts it on, which for a factor of no sign is the
/// same, a zero magnitude's sign included.
#[inline(always)]
pub(crate) fn unheld_f32(h: i16, f: f32) -> f32 {
    let w = i32::from(h);
    let v = (w & 0x7FFF) as f32 * f;
    f32::from_bits(v.to_bits() | (w.cast_unsigned() & NEG))
}

/// [`unheld_f32`] of each sample held.
pub(crate) fn unhold_f32(out: &mut [f32], held: &[i16], f: f32) {
    for (o, &h) in out.iter_mut().zip(held) {
        *o = unheld_f32(h, f);
    }
}

// The output stage: one row of each component to interleaved 8-bit
// samples, level shifted, rounded and clamped. `rows` holds one row per
// channel, in the order they are interleaved.

/// A 16-bit fixed-point sample of an 8-bit component as a byte: level
/// shifted, rounded half to even and clamped.
#[inline(always)]
pub(crate) fn fix_to_u8(v: i16) -> u8 {
    let v = i32::from(v) + (128 << (FIX - 8));
    let s = (v + (1 << (FIX - 9)) - 1 + ((v >> (FIX - 8)) & 1)) >> (FIX - 8);
    s.clamp(0, 255) as u8
}

/// 16-bit fixed-point samples of 8-bit components, no colour transform.
pub(crate) fn pack_fix(out: &mut [u8], rows: &[&[i16]], width: usize) {
    let n = rows.len();
    for (c, row) in rows.iter().enumerate() {
        for (x, &v) in row[..width].iter().enumerate() {
            out[x * n + c] = fix_to_u8(v);
        }
    }
}

/// A floating-point sample of an 8-bit component as a byte: rounded half
/// to even, level shifted and clamped.
#[inline(always)]
pub(crate) fn f32_to_u8(v: f32) -> u8 {
    // A NaN survives the clamp and becomes 0.
    (v.round_ties_even() + 128.0).clamp(0.0, 255.0) as u8
}

/// Floating-point samples of an 8-bit component as the 16-bit fixed-point
/// samples that [`fix_to_u8`] makes the same bytes of as [`f32_to_u8`]
/// makes of them: a whole code value each, so that the packers of fixed
/// point take a channel decoded in floating point among theirs.
pub(crate) fn f32_as_fix(out: &mut [i16], v: &[f32]) {
    for (o, &v) in out.iter_mut().zip(v) {
        *o = (i16::from(f32_to_u8(v)) - 128) << (FIX - 8);
    }
}

/// Floating-point samples as a plane's integer samples: each rounded half
/// to even, or 0 where it is not finite, then level shifted by `dc` and
/// clamped to `lo..=hi`, which lie within an `i32`.
pub(crate) fn plane_f32(out: &mut [i32], line: &[f32], dc: i64, lo: i64, hi: i64) {
    for (o, &v) in out.iter_mut().zip(line) {
        let r = v.round_ties_even();
        let r = if r.is_finite() { r as i64 } else { 0 };
        *o = r.saturating_add(dc).clamp(lo, hi) as i32;
    }
}

/// Floating-point samples of 8-bit components, no colour transform.
pub(crate) fn pack_f32(out: &mut [u8], rows: &[&[f32]], width: usize) {
    let n = rows.len();
    for (c, row) in rows.iter().enumerate() {
        for (x, &v) in row[..width].iter().enumerate() {
            out[x * n + c] = f32_to_u8(v);
        }
    }
}

/// A 16-bit integer sample of an 8-bit component as a byte: level shifted
/// and clamped.
#[inline(always)]
pub(crate) fn int_to_u8(v: i16) -> u8 {
    (i32::from(v) + 128).clamp(0, 255) as u8
}

/// 16-bit integer samples of 8-bit components, no colour transform.
pub(crate) fn pack_int(out: &mut [u8], rows: &[&[i16]], width: usize) {
    let n = rows.len();
    for (c, row) in rows.iter().enumerate() {
        for (x, &v) in row[..width].iter().enumerate() {
            out[x * n + c] = int_to_u8(v);
        }
    }
}

/// The bytes `p` of a pixel of `n` channels, 1 to 3, as RGBA: one is
/// grey, put into red, green and blue; two are grey and alpha; three are
/// red, green and blue. Alpha is 255 where the pixel has none.
#[inline(always)]
pub(crate) fn rgba_of(p: [u8; 4], n: usize) -> [u8; 4] {
    match n {
        1 => [p[0], p[0], p[0], 255],
        2 => [p[0], p[0], p[0], p[1]],
        _ => [p[0], p[1], p[2], 255],
    }
}

/// A row of a mip level from rows `a` and `b` of the level above it,
/// `above` pixels wide, of `ch` channels, from pixel `from` of `out` on:
/// each pixel the rounded mean of the two by two above it, or of those the
/// level above has where it is one pixel wide. Where the level above is
/// one row high, `a` and `b` are that row.
#[cfg(feature = "rows")]
pub(crate) fn halve_row(out: &mut [u8], a: &[u8], b: &[u8], above: usize, ch: usize, from: usize) {
    for (x, px) in out.chunks_exact_mut(ch).enumerate().skip(from) {
        let l = 2 * x;
        let r = if l + 1 < above { l + 1 } else { l };
        for (k, v) in px.iter_mut().enumerate() {
            let sum = u32::from(a[l * ch + k])
                + u32::from(a[r * ch + k])
                + u32::from(b[l * ch + k])
                + u32::from(b[r * ch + k]);
            *v = ((sum + 2) >> 2) as u8;
        }
    }
}

/// Rows of one to three channels to RGBA pixels ([`rgba_of`]), each
/// sample a byte as `byte` makes it.
#[inline(always)]
fn pack_rgba<T: Copy>(out: &mut [u8], rows: &[&[T]], width: usize, byte: impl Fn(T) -> u8) {
    let n = rows.len();
    assert!(n < 4, "{n} channels widened to RGBA");
    for (x, px) in out[..width * 4]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let mut p = [0u8; 4];
        for (b, row) in p.iter_mut().zip(rows) {
            *b = byte(row[x]);
        }
        *px = rgba_of(p, n);
    }
}

/// [`pack_fix`]'s pixels as RGBA ([`rgba_of`]).
pub(crate) fn pack_fix_rgba(out: &mut [u8], rows: &[&[i16]], width: usize) {
    pack_rgba(out, rows, width, fix_to_u8);
}

/// [`pack_f32`]'s pixels as RGBA ([`rgba_of`]).
pub(crate) fn pack_f32_rgba(out: &mut [u8], rows: &[&[f32]], width: usize) {
    pack_rgba(out, rows, width, f32_to_u8);
}

/// [`pack_int`]'s pixels as RGBA ([`rgba_of`]).
pub(crate) fn pack_int_rgba(out: &mut [u8], rows: &[&[i16]], width: usize) {
    pack_rgba(out, rows, width, int_to_u8);
}

/// One pixel through the irreversible colour transform (T.800 G.3) in
/// 16-bit fixed point: red, green and blue of luma `l` and chroma `u` and
/// `v`, saturating.
///
/// Red and blue add a chroma in two parts of one sign, so a first sum
/// that saturates is of a colour out of range whatever follows. Green's
/// two parts may be of either sign: they are summed first and taken off
/// the luma at once, so that neither alone carries it out of range.
#[inline(always)]
pub(crate) fn ict_pixel_i16(l: i16, u: i16, v: i16) -> [i16; 3] {
    let r = l.saturating_add(v).saturating_add(mulhrs(v, Q_CR_R));
    let g = l.saturating_sub(mulhrs(u, Q_CB_G).saturating_add(mulhrs(v, Q_CR_G)));
    let b = l.saturating_add(u).saturating_add(mulhrs(u, Q_CB_B));
    [r, g, b]
}

/// The irreversible colour transform (T.800 G.3) on 16-bit fixed-point
/// rows in place.
pub(crate) fn ict_i16(y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    for ((y, cb), cr) in y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut()) {
        [*y, *cb, *cr] = ict_pixel_i16(*y, *cb, *cr);
    }
}

/// One pixel through the reversible colour transform (T.800 G.2) in 16
/// bits: red, green and blue of luma `l` and chroma `u` and `v`,
/// saturating as the 5/3's steps in 16 bits do. The chroma's quarter sum
/// is worked out whole (`floor((u + v) / 4)` is [`half_sum`] halved), and
/// green, then red and blue from it, saturate.
#[inline(always)]
pub(crate) fn rct_pixel_i16(l: i16, u: i16, v: i16) -> [i16; 3] {
    let g = l.saturating_sub(half_sum(u, v) >> 1);
    [v.saturating_add(g), g, u.saturating_add(g)]
}

/// The reversible colour transform (T.800 G.2) on 16-bit rows in place.
pub(crate) fn rct_i16(y: &mut [i16], cb: &mut [i16], cr: &mut [i16]) {
    for ((y, cb), cr) in y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut()) {
        [*y, *cb, *cr] = rct_pixel_i16(*y, *cb, *cr);
    }
}

// The output stage with the colour transform: rows of luma and the two
// chroma, and of any channel after them, to interleaved 8-bit samples.
// Each gives the bytes its colour transform in place and then its packer
// give, without the rows between: a line goes from the wavelet to the
// pixels in one pass.

/// A row's pixels from its colour and its other channels: `colour` gives
/// pixel `x` its first three bytes, and `byte` each later channel's from
/// its sample.
#[inline(always)]
fn pack_coloured<T: Copy>(
    out: &mut [u8],
    rows: &[&[T]],
    width: usize,
    colour: impl Fn(T, T, T) -> [u8; 3],
    byte: impl Fn(T) -> u8,
) {
    let n = rows.len();
    let [y, cb, cr, rest @ ..] = rows else {
        panic!("{n} rows for a colour transform of three");
    };
    for (x, px) in out[..width * n].chunks_exact_mut(n).enumerate() {
        px[..3].copy_from_slice(&colour(y[x], cb[x], cr[x]));
        for (p, row) in px[3..].iter_mut().zip(rest) {
            *p = byte(row[x]);
        }
    }
}

/// [`pack_coloured`] of the three rows the colour transform joins and no
/// other, into RGBA pixels of alpha 255.
#[inline(always)]
fn pack_coloured_rgba<T: Copy>(
    out: &mut [u8],
    rows: &[&[T]],
    width: usize,
    colour: impl Fn(T, T, T) -> [u8; 3],
) {
    let n = rows.len();
    let [y, cb, cr] = rows else {
        panic!("{n} rows for a colour transform widened to RGBA");
    };
    for (x, px) in out[..width * 4]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let [r, g, b] = colour(y[x], cb[x], cr[x]);
        *px = [r, g, b, 255];
    }
}

/// Floating-point samples of 8-bit components, the first three rows
/// through [`ict_f32`].
pub(crate) fn ict_pack_f32(out: &mut [u8], rows: &[&[f32]], width: usize) {
    let colour = |l, u, v| ict_pixel_f32(l, u, v).map(f32_to_u8);
    pack_coloured(out, rows, width, colour, f32_to_u8);
}

/// 16-bit fixed-point samples of 8-bit components, the first three rows
/// through [`ict_i16`].
pub(crate) fn ict_pack_fix(out: &mut [u8], rows: &[&[i16]], width: usize) {
    let colour = |l, u, v| ict_pixel_i16(l, u, v).map(fix_to_u8);
    pack_coloured(out, rows, width, colour, fix_to_u8);
}

/// 16-bit integer samples of 8-bit components, the first three rows
/// through [`rct_i16`].
pub(crate) fn rct_pack_int(out: &mut [u8], rows: &[&[i16]], width: usize) {
    let colour = |l, u, v| rct_pixel_i16(l, u, v).map(int_to_u8);
    pack_coloured(out, rows, width, colour, int_to_u8);
}

/// [`ict_pack_f32`]'s pixels as RGBA of alpha 255.
pub(crate) fn ict_pack_f32_rgba(out: &mut [u8], rows: &[&[f32]], width: usize) {
    pack_coloured_rgba(out, rows, width, |l, u, v| {
        ict_pixel_f32(l, u, v).map(f32_to_u8)
    });
}

/// [`ict_pack_fix`]'s pixels as RGBA of alpha 255.
pub(crate) fn ict_pack_fix_rgba(out: &mut [u8], rows: &[&[i16]], width: usize) {
    pack_coloured_rgba(out, rows, width, |l, u, v| {
        ict_pixel_i16(l, u, v).map(fix_to_u8)
    });
}

/// [`rct_pack_int`]'s pixels as RGBA of alpha 255.
pub(crate) fn rct_pack_int_rgba(out: &mut [u8], rows: &[&[i16]], width: usize) {
    pack_coloured_rgba(out, rows, width, |l, u, v| {
        rct_pixel_i16(l, u, v).map(int_to_u8)
    });
}

pub(crate) fn rct_i32(y: &mut [i32], cb: &mut [i32], cr: &mut [i32]) {
    for ((y, cb), cr) in y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut()) {
        let g = y.wrapping_sub(cb.wrapping_add(*cr) >> 2);
        let r = cr.wrapping_add(g);
        let b = cb.wrapping_add(g);
        (*y, *cb, *cr) = (r, g, b);
    }
}

/// The reversible colour transform on 64-bit rows, for tiles decoded whole.
pub(crate) fn rct_i64(y: &mut [i64], cb: &mut [i64], cr: &mut [i64]) {
    for ((y, cb), cr) in y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut()) {
        let g = y.wrapping_sub(cb.wrapping_add(*cr) >> 2);
        let r = cr.wrapping_add(g);
        let b = cb.wrapping_add(g);
        (*y, *cb, *cr) = (r, g, b);
    }
}

/// One pixel through the irreversible colour transform (T.800 G.3) in
/// floating point: red, green and blue of luma `l` and chroma `u` and `v`.
#[inline(always)]
pub(crate) fn ict_pixel_f32(l: f32, u: f32, v: f32) -> [f32; 3] {
    [l + CR_R * v, l - CB_G * u - CR_G * v, l + CB_B * u]
}

/// One pixel through the irreversible colour transform (T.800 G.3) in
/// `f64`, for tiles decoded whole: red, green and blue of luma `l` and
/// chroma `u` and `v`.
#[inline(always)]
pub(crate) fn ict_pixel_f64(l: f64, u: f64, v: f64) -> [f64; 3] {
    [
        l + ICT_CR_R * v,
        l - ICT_CB_G * u - ICT_CR_G * v,
        l + ICT_CB_B * u,
    ]
}

pub(crate) fn ict_f32(y: &mut [f32], cb: &mut [f32], cr: &mut [f32]) {
    for ((y, cb), cr) in y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut()) {
        [*y, *cb, *cr] = ict_pixel_f32(*y, *cb, *cr);
    }
}

#[cfg(test)]
mod tests;
