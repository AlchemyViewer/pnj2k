//! Tier-1 encoder for T.800 Annex D. Records each pass's cumulative byte
//! length and the distortion that pass removes. Without BYPASS or TERMALL,
//! all passes share one MQ codeword.
//!
//! With selective arithmetic coding bypass, the first ten passes share an
//! MQ segment. Starting at the fifth coded bit-plane, significance
//! propagation and refinement share a raw segment and cleanup has its own
//! MQ segment. TERMALL gives every pass its own segment. MQ contexts carry
//! over unless RESET is set. See D.6 and Table D.9.
//!
//! Segments are terminated and trimmed to the bytes their last pass needs.
//! Predictable termination retains the full termination pattern from D.4.2
//! (MQ) or D.6 (raw).
//!
//! The encoder shares the context words' windows and signs, and the
//! tables, with [`crate::tier1::fast`], and keeps each stripe row's
//! refinement and visit flags in a word's top bits. It uses padding instead
//! of edge tests and takes a stripe's words 16 at a time to find work. It
//! encodes the sample bits where the decoder would read decisions.
//!
//! A pass of the arithmetic encoder makes of each 16 words a map of the
//! samples it is to code, a bit a sample in the order of the scan, and goes
//! from one set bit to the next, where a loop over a column's four rows
//! asks each in turn whether it has work. What a pass reads of the block it
//! holds in locals, and its distortion sums too. The words are a slice the
//! block borrows, and a store through them may, for all the optimiser
//! knows, change any of the block's own fields: held in the block, each is
//! read again after every sample marked significant, and the sums are added
//! in memory.
//!
//! A cleanup pass takes a run of columns together where each has nothing
//! significant in or around it and no bit of the plane in its four samples.
//! Such a column codes one run-length decision, a 0, and changes nothing
//! else, and the vectors that find a stripe's work find these too, from
//! the samples' own bits. As many of a run's decisions as cannot
//! renormalise are one step of the arithmetic encoder
//! ([`MqEncoder::encode_zeros`]). In a photograph they were three
//! quarters of a cleanup pass's columns, and a quarter of all an encode's
//! decisions.
//!
//! Distortion uses midpoint reconstruction, E.1 with r = 1/2. The squared
//! terms cancel when computing a pass's error reduction. The result is
//! linear in the coefficient's fraction below the coded plane, so a pass
//! can sum fractions and count decisions instead of using a per-coefficient
//! lookup table.
//!
//! Irreversible coefficients retain fraction bits below plane 0 and use
//! the midpoint of the remaining interval. Reversible coefficients have
//! no fraction bits and reconstruct exactly at the last plane.

use std::hint::select_unpredictable;
use std::ops::BitOr;

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, mask32x16, u32x16};

use super::mq::{self, MqEncoder, RawEncoder, Snapshot};
use crate::codestream::block_style;
use crate::tier1::fast::{Cx, INITIAL_CX, NEIGHBOURS, SC, ZC, sig};
use crate::tier1::{CTX_RUN, CTX_SIGN, CTX_UNIFORM};
use crate::tier2::segment_end;
use crate::tile::Orient;

/// The sign bit of a quantised coefficient of 32 bits.
pub(crate) const NEG: u32 = 1 << 31;

/// The bit of a column's word saying its sample in row `r` of the stripe
/// has been refined.
const fn refined(r: u32) -> u32 {
    1 << (24 + r)
}

/// The bit of a column's word saying a pass of this plane has visited its
/// sample in row `r` of the stripe.
const fn visited(r: u32) -> u32 {
    1 << (28 + r)
}

const SIG_ANY: u32 = sig(0) | sig(1) | sig(2) | sig(3);
const VISITED_ALL: u32 = 0xF << 28;

/// What `row` gives for each of a stripe's four rows, in one.
///
/// `row` is a closure marked `#[inline(always)]`, as is everything between
/// a dispatch and a vector operation. A closure bound with `let` cannot be
/// marked, and a function passed by its name is called through a shim that
/// is not: where the optimiser leaves either out of line, it is compiled
/// without the instruction set, and every vector operation in it is a call.
#[inline(always)]
fn rows<T: BitOr<Output = T>>(row: impl Fn(u32) -> T) -> T {
    row(0) | row(1) | row(2) | row(3)
}

/// Which of 16 columns' words show work for significance propagation: a
/// row neither significant nor visited, with a significant neighbour.
#[inline(always)]
fn propagates<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    let zero = u32x16::splat(simd, 0);
    rows(
        #[inline(always)]
        |r| {
            let free = (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(zero);
            free & (v & u32x16::splat(simd, NEIGHBOURS << (3 * r))).simd_ne(zero)
        },
    )
}

/// Which of 16 columns' words show work for refinement: a row significant
/// before this plane.
#[inline(always)]
fn refines<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    rows(
        #[inline(always)]
        |r| (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(u32x16::splat(simd, sig(r))),
    )
}

/// A bit of each of 16 columns as the first of the column's four in a map
/// of their samples: bit `x` to bit `4 * x`.
///
/// A map has a bit a sample in the order a pass scans them, bit `4 * x + r`
/// for row `r` of column `x`, so that its lowest set bit is the next sample
/// to code.
#[inline(always)]
fn spread(x: u64) -> u64 {
    let x = (x | x << 24) & 0x0000_00FF_0000_00FF;
    let x = (x | x << 12) & 0x000F_000F_000F_000F;
    let x = (x | x << 6) & 0x0303_0303_0303_0303;
    (x | x << 3) & 0x1111_1111_1111_1111
}

/// Sets the flags a map has for each of `words`' columns: a column's four
/// bits of `map` as the four flags from `first`, the flag of row 0.
#[inline(always)]
fn flag(words: &mut [u32], map: u64, first: u32) {
    for (c, word) in words.iter_mut().enumerate() {
        *word |= ((map >> (4 * c)) as u32 & 0xF) * first;
    }
}

/// The samples that a sample of row `r` becoming significant gives a
/// significant neighbour, of those a pass has yet to reach in its 16
/// columns: the one under it and those beside it in the next column, in a
/// map, from the first bit of its own column.
///
/// The samples it gives one in the stripe below are in that stripe's words
/// by the time they are read.
const GAINS: [u64; 4] = [0x32, 0x74, 0xE8, 0xC0];

/// Marks row `r` of the column at word `i` significant, with sign `neg`.
///
/// `f` is the column's own word as its caller holds it; the windows of the
/// words around it are marked in `words`. There is no branch on the row,
/// which a pass going from sample to sample cannot predict: a row with no
/// neighbour in another stripe ORs nothing into the stripe below.
#[inline(always)]
fn set_significant(
    words: &mut [u32],
    stride: usize,
    vcausal: bool,
    f: &mut u32,
    i: usize,
    r: u32,
    neg: u32,
) {
    *f |= sig(r) | neg << (19 + r);
    words[i - 1] |= 1 << (3 * r + 5);
    words[i + 1] |= 1 << (3 * r + 3);
    // The stripe above sees a first row and the stripe below a last one.
    // Under vertically causal contexts the stripe above takes the stripe
    // below as insignificant (D.7), in every context.
    let first = r == 0;
    let seen = u32::from((first && !vcausal) || r == 3);
    let j = select_unpredictable(first, i - stride, i + stride);
    let low = select_unpredictable(first, 15u32, 0);
    let sign = select_unpredictable(first, 23u32, 18);
    let far = &mut words[j - 1..j + 2];
    far[0] |= seen << (low + 2);
    far[1] |= seen << (low + 1) | (neg & seen) << sign;
    far[2] |= seen << low;
}

/// The sign table's entry for row `r` of a column whose word is `f`,
/// between the words `west` and `east`: the context in its low three bits,
/// and above them whether the sign is coded flipped.
#[inline(always)]
fn sign_entry(f: u32, west: u32, east: u32, r: u32) -> u32 {
    let index = (f >> (3 * r + 1) & 1)
        | (f >> (18 + r) & 1) << 1
        | (f >> (3 * r + 7) & 1) << 2
        | (f >> (20 + r) & 1) << 3
        | (f >> (3 * r + 3) & 1) << 4
        | (west >> (19 + r) & 1) << 5
        | (f >> (3 * r + 5) & 1) << 6
        | (east >> (19 + r) & 1) << 7;
    u32::from(SC[index as usize])
}

/// A quantised coefficient: its magnitude, with its sign in the top bit,
/// in 32 bits or, for deeper code-blocks, 64.
pub(crate) trait Magnitude: Copy + Default + 'static {
    /// The sums of the figures of a pass's decisions.
    type Wide: Copy + Default + std::ops::AddAssign + Figures;
    /// Bit `shift` of the magnitude.
    fn bit(self, shift: u32) -> u32;
    /// 1 where the coefficient is negative.
    fn sign(self) -> u32;
    /// The magnitude, without the sign.
    fn magnitude(self) -> u64;
    /// Twice the magnitude below the plane above bit `shift`, plus `half`.
    fn t(self, shift: u32, half: u32) -> Self::Wide;
    /// The magnitudes as 32-bit ones, where they are.
    fn narrow(data: &[Self]) -> Option<&[u32]>;
    /// The columns with bit `shift` clear in each of four rows.
    ///
    /// The rows are of `w` samples and the first starts at `data[m]`; the
    /// columns are those of `of`, a bit each from the lowest, among the
    /// `n` from there, at most 16. Bits outside `of` are meaningless.
    fn clear<S: Simd>(
        simd: S,
        data: &[Self],
        m: usize,
        w: usize,
        shift: u32,
        of: u64,
        n: usize,
    ) -> u64;
}

impl Magnitude for u32 {
    type Wide = u64;
    #[inline(always)]
    fn bit(self, shift: u32) -> u32 {
        self >> shift & 1
    }
    #[inline(always)]
    fn sign(self) -> u32 {
        self >> 31
    }
    #[inline(always)]
    fn magnitude(self) -> u64 {
        u64::from(self & !NEG)
    }
    #[inline(always)]
    fn t(self, shift: u32, half: u32) -> u64 {
        let below = self & !NEG & ((2u32 << shift) - 1);
        u64::from(2 * below + half)
    }
    #[inline(always)]
    fn narrow(data: &[u32]) -> Option<&[u32]> {
        Some(data)
    }
    /// Sixteen columns at once, whichever are asked for.
    #[inline(always)]
    fn clear<S: Simd>(
        simd: S,
        data: &[u32],
        m: usize,
        w: usize,
        shift: u32,
        _: u64,
        n: usize,
    ) -> u64 {
        // A row's 16 samples; short of 16 columns, those there are, since
        // the block's last row has nothing after it.
        let any = rows(
            #[inline(always)]
            |r| {
                let at = m + r as usize * w;
                if n == 16 {
                    u32x16::from_slice(simd, &data[at..at + 16])
                } else {
                    let mut part = [0u32; 16];
                    part[..n].copy_from_slice(&data[at..at + n]);
                    u32x16::from_slice(simd, &part)
                }
            },
        );
        let bit = any & u32x16::splat(simd, 1 << shift);
        bit.simd_eq(u32x16::splat(simd, 0)).to_bitmask()
    }
}

impl Magnitude for u64 {
    type Wide = u128;
    #[inline(always)]
    fn bit(self, shift: u32) -> u32 {
        (self >> shift & 1) as u32
    }
    #[inline(always)]
    fn sign(self) -> u32 {
        (self >> 63) as u32
    }
    #[inline(always)]
    fn magnitude(self) -> u64 {
        self & !(1 << 63)
    }
    #[inline(always)]
    fn t(self, shift: u32, half: u32) -> u128 {
        let below = self & !(1 << 63) & ((2u64 << shift) - 1);
        u128::from(below) * 2 + u128::from(half)
    }
    #[inline(always)]
    fn narrow(_: &[u64]) -> Option<&[u32]> {
        None
    }
    /// A column at a time, and only those asked for: the deep blocks these
    /// are for are few.
    #[inline(always)]
    fn clear<S: Simd>(
        _: S,
        data: &[u64],
        m: usize,
        w: usize,
        shift: u32,
        of: u64,
        _: usize,
    ) -> u64 {
        let (mut rest, mut found) = (of, 0);
        while rest != 0 {
            let x = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            let any = data[m + x] | data[m + w + x] | data[m + 2 * w + x] | data[m + 3 * w + x];
            found |= u64::from(any >> shift & 1 == 0) << x;
        }
        found
    }
}

/// What the sums of a pass's figures give: the squared error it removed.
pub(crate) trait Figures: Sized {
    /// The squared error a pass whose decisions sum to `acc` removed at
    /// `plane`, in units of the step's square, for magnitudes with `frac`
    /// fraction bits.
    fn gain(acc: &Acc<Self>, plane: u32, frac: u32, reversible: bool) -> f64;
}

/// The largest code-block side the coder takes, and the most samples.
pub(crate) const MAX_BLOCK_SIDE: usize = 1024;
pub(crate) const MAX_BLOCK_AREA: usize = 4096;

/// One coded pass: the bytes from the block's start that a decoder needs
/// to decode every pass up to it, and the squared error it removes, in
/// units of the step's square.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PassOut {
    pub(crate) len: u32,
    pub(crate) gain: f64,
}

/// A code-block to code.
pub(crate) struct Job<'a, M = u32> {
    /// Magnitudes, the sign in their top bit, row after row.
    pub(crate) data: &'a [M],
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) orient: Orient,
    /// Bit-planes to code: the highest set bit of any magnitude above its
    /// fraction bits, plus one.
    pub(crate) planes: u32,
    /// Coding passes to code, at most `3 * planes - 2`.
    pub(crate) passes: u32,
    pub(crate) reversible: bool,
    /// Fraction bits below plane 0 in each magnitude.
    pub(crate) frac: u32,
    /// Where coding may stop: after a bit-plane whose passes remove less
    /// weighted squared error per byte than this, the planes below it, which
    /// remove less still, are not coded. A plane that removes none says
    /// nothing of those below it: refinement can add error to coefficients
    /// that sat at the middle of their interval, and the planes after it
    /// still remove plenty. 0 codes every pass.
    pub(crate) stop: f64,
    /// The weight of a unit squared error in the band, for `stop`.
    pub(crate) weight: f64,
    /// The code-block style (T.800 Table A.19).
    pub(crate) style: u8,
}

/// A code-block coder, holding its buffers between blocks.
#[derive(Debug, Default)]
pub(crate) struct Coder {
    words: Vec<u32>,
    snaps: Vec<Snapshot>,
    marks: Vec<u32>,
    lens: Vec<u32>,
}

impl Coder {
    /// Codes `job` onto the end of `out`, one [`PassOut`] per pass onto
    /// `passes`, at instruction set level `level`, leaving only the bytes
    /// its last pass needs.
    ///
    /// Gives the least slope of a bit-plane that the job's `stop` let
    /// coding go on past, infinity where there was none: with any `stop`
    /// up to it the block is coded to the same bytes and passes, since
    /// coding would stop nowhere sooner, and where it stopped it stops
    /// still. An encode spread over threads codes a block before the bound
    /// on the last layer's threshold is known for it, and by this tells
    /// whether the bound it came to would have coded the block otherwise.
    pub(crate) fn code<M: Magnitude>(
        &mut self,
        level: Level,
        job: &Job<'_, M>,
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
    ) -> f64 {
        let (w, h) = (job.width, job.height);
        debug_assert!(
            w <= MAX_BLOCK_SIDE && h <= MAX_BLOCK_SIDE && w * h <= MAX_BLOCK_AREA,
            "a code-block of {w}x{h}, larger than Part 1 has"
        );
        if job.planes == 0 || job.passes == 0 || w == 0 || h == 0 {
            return f64::INFINITY;
        }
        let stripes = h.div_ceil(4);
        let stride = w + 2;
        self.words.clear();
        // A padding stripe above and below, a padding column either side,
        // and spare words for the 16-word loads in `columns` that run past
        // the last row's end.
        self.words.resize((stripes + 2) * stride + 64, 0);
        let short = h % 4;
        // Row r's visit flag is bit 28 + r: these are rows `short` to 3.
        let outside = if short == 0 {
            0
        } else {
            VISITED_ALL & !((1 << (28 + short)) - 1)
        };
        // Mark unused rows in the final stripe visited so every coding pass
        // skips them without a separate height check.
        if outside != 0 {
            let row = stripes * stride + 1;
            self.words[row..row + w].fill(outside);
        }
        // LL and LH share zero coding contexts (Table D.1).
        let zc = match job.orient {
            Orient::Ll | Orient::Lh => &ZC[0],
            Orient::Hl => &ZC[1],
            Orient::Hh => &ZC[2],
        };
        let mut b = Block {
            words: &mut self.words,
            snaps: &mut self.snaps,
            marks: &mut self.marks,
            lens: &mut self.lens,
            data: &job.data[..w * h],
            w,
            stride,
            stripes,
            outside,
            zc,
            plane: 0,
            shift: 0,
            frac: job.frac,
            half: u32::from(!job.reversible),
            vcausal: job.style & block_style::VCAUSAL != 0,
            acc: Acc::default(),
        };
        dispatch!(level, simd => b.passes(simd, out, passes, job))
    }
}

/// What a pass coded, for its distortion: for each kind of decision that
/// changes a reconstruction, how many and the sum of `t`, twice the
/// coefficient's value below the plane above with its fraction bits, plus
/// one for the middle of what those leave (irreversible only).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Acc<W> {
    sig_n: u64,
    sig_t: W,
    one_n: u64,
    one_t: W,
    zero_n: u64,
    zero_t: W,
}

impl<W: Figures> Acc<W> {
    /// The squared error the pass removed at `plane`, in units of the
    /// step's square, for magnitudes with `frac` fraction bits.
    fn gain(&self, plane: u32, frac: u32, reversible: bool) -> f64 {
        W::gain(self, plane, frac, reversible)
    }
}

impl Figures for u64 {
    /// Exactly, in 128-bit integers, for code-blocks of up to 25 planes
    /// and their fraction bits.
    fn gain(acc: &Acc<u64>, plane: u32, frac: u32, reversible: bool) -> f64 {
        acc.exact_gain(plane, frac, reversible)
    }
}

impl Figures for u128 {
    /// In `f64`, for deeper code-blocks, whose sums pass 128 bits once
    /// multiplied out.
    fn gain(acc: &Acc<u128>, plane: u32, frac: u32, reversible: bool) -> f64 {
        if reversible && plane == 0 {
            return (acc.sig_n + acc.zero_n) as f64;
        }
        let p2 = f64::from(plane + 1).exp2();
        let q = f64::from(2 * plane + frac).exp2();
        let (sn, st) = (acc.sig_n as f64, acc.sig_t as f64);
        let (on, ot) = (acc.one_n as f64, acc.one_t as f64);
        let (zn, zt) = (acc.zero_n as f64, acc.zero_t as f64);
        let d = 3.0 * p2 * st - 9.0 * q * sn + p2 * ot - 5.0 * q * on + 3.0 * q * zn - p2 * zt;
        d / (4.0 * f64::from(frac).exp2())
    }
}

impl Acc<u64> {
    fn exact_gain(&self, plane: u32, frac: u32, reversible: bool) -> f64 {
        if reversible && plane == 0 {
            // The last plane is decoded exactly: a coefficient becoming
            // significant was 1 off, and a refinement to 0 corrects the
            // provisional 1 below the plane above.
            return (self.sig_n + self.zero_n) as f64;
        }
        let p2 = 1i128 << (plane + 1);
        let q = 1i128 << (2 * plane + frac);
        let (sn, st) = (i128::from(self.sig_n), i128::from(self.sig_t));
        let (on, ot) = (i128::from(self.one_n), i128::from(self.one_t));
        let (zn, zt) = (i128::from(self.zero_n), i128::from(self.zero_t));
        // 4 x 2^frac times: significance, 4^p (3u - 9/4); refinement to 1,
        // 4^p (u - 5/4); to 0, 4^p (3/4 - u); with u = t / 2^(p+1+frac).
        let d = 3 * p2 * st - 9 * q * sn + p2 * ot - 5 * q * on + 3 * q * zn - p2 * zt;
        d as f64 / f64::from(4u32 << frac)
    }
}

/// Visits active stripe columns left to right, scanning 64 at a time
/// with `$work`. Calls `$body` with column `$x`. If the body makes a sample
/// significant, it returns true so the next column is visited even if the
/// initial scan found no work there.
///
/// `$work` is a function's name, called here from a closure marked
/// `#[inline(always)]` (see [`rows`]).
macro_rules! each_column {
    ($blk:ident, $simd:ident, $row:expr, $work:path, |$x:ident| $body:expr) => {{
        let mut c0 = 0;
        while c0 < $blk.w {
            let n = ($blk.w - c0).min(64);
            let all = u64::MAX >> (64 - n);
            let found = $blk.columns(
                $simd,
                $row + c0,
                n,
                #[inline(always)]
                |simd, v| $work(simd, v),
            );
            let mut rest = found & all;
            while rest != 0 {
                let at = rest.trailing_zeros() as usize;
                rest &= rest - 1;
                let $x = c0 + at;
                let changed: bool = $body;
                rest |= u64::from(changed) << at << 1 & all;
            }
            c0 += 64;
        }
    }};
}

/// One pass's place in the plane order.
#[derive(Clone, Copy)]
enum Kind {
    Significance,
    Refinement,
    Cleanup,
}

#[inline(always)]
fn pass(k: u32, planes: u32) -> (Kind, u32) {
    let kind = match k % 3 {
        1 => Kind::Significance,
        2 => Kind::Refinement,
        _ => Kind::Cleanup,
    };
    (kind, planes - 1 - k.div_ceil(3))
}

struct Block<'b, M: Magnitude> {
    words: &'b mut [u32],
    snaps: &'b mut Vec<Snapshot>,
    marks: &'b mut Vec<u32>,
    lens: &'b mut Vec<u32>,
    data: &'b [M],
    w: usize,
    stride: usize,
    stripes: usize,
    outside: u32,
    zc: &'static [u8; 512],
    plane: u32,
    /// The bit of a magnitude the plane is: the plane, past the fraction
    /// bits.
    shift: u32,
    frac: u32,
    /// 1 for the middle of what a coefficient's fraction bits leave.
    half: u32,
    /// Whether contexts are vertically causal.
    vcausal: bool,
    acc: Acc<M::Wide>,
}

impl<M: Magnitude> Block<'_, M> {
    #[inline(always)]
    fn passes<S: Simd>(
        &mut self,
        simd: S,
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
        job: &Job<'_, M>,
    ) -> f64 {
        let mut cx = INITIAL_CX;
        let start = out.len();
        // The distortion removed and the bytes output at the last plane's
        // end.
        let (mut plane_gain, mut plane_bytes) = (0.0, 0usize);
        let mut gain = 0.0;
        // The least slope of a plane that coding went on past.
        let mut least = f64::INFINITY;
        let style = job.style;
        let raw = |k: u32| style & block_style::BYPASS != 0 && k >= 10 && !k.is_multiple_of(3);
        let reset = style & block_style::RESET != 0;
        let segmark = style & block_style::SEGMARK != 0;
        let predictable = style & block_style::ERTERM != 0;
        let mut k = 0;
        let mut stopped = false;
        while k < job.passes && !stopped {
            // One codeword segment.
            let end = segment_end(style, k).min(job.passes);
            let seg = out.len();
            let first = passes.len();
            if raw(k) {
                let mut bits = RawEncoder::new(out);
                self.marks.clear();
                while k < end {
                    // Contexts reset at every pass boundary, raw passes'
                    // included.
                    if reset {
                        cx = INITIAL_CX;
                    }
                    self.acc = Acc::default();
                    let (kind, plane) = pass(k, job.planes);
                    self.plane = plane;
                    self.shift = plane + self.frac;
                    self.raw_pass(simd, kind, &mut bits, out);
                    let g = self.acc.gain(plane, self.frac, job.reversible);
                    gain += g;
                    passes.push(PassOut { len: 0, gain: g });
                    self.marks.push(bits.mark(out));
                    k += 1;
                }
                if predictable {
                    bits.flush_predictable(out);
                } else {
                    bits.flush(out);
                }
                mq::raw_lengths(&out[seg..], self.marks, self.lens);
            } else {
                let mut mq = MqEncoder::new(out);
                self.snaps.clear();
                while k < end {
                    if reset && k > 0 {
                        cx = INITIAL_CX;
                    }
                    self.acc = Acc::default();
                    let (kind, plane) = pass(k, job.planes);
                    self.plane = plane;
                    self.shift = plane + self.frac;
                    self.pass(simd, kind, &mut mq, out, &mut cx);
                    if segmark && matches!(kind, Kind::Cleanup) {
                        // The segmentation symbol, 1010, in the uniform
                        // context (D.5).
                        for d in [1, 0, 1, 0] {
                            mq.encode(out, &mut cx[CTX_UNIFORM], d);
                        }
                    }
                    let g = self.acc.gain(plane, self.frac, job.reversible);
                    gain += g;
                    passes.push(PassOut { len: 0, gain: g });
                    self.snaps.push(mq.snapshot(out));
                    k += 1;
                    if matches!(kind, Kind::Cleanup) {
                        // A plane done: the bytes it took, as near as the
                        // output so far says, and what it removed.
                        let bytes = out.len() - start;
                        let slope =
                            (gain - plane_gain) * job.weight / (bytes - plane_bytes).max(1) as f64;
                        if k > 1 && slope > 0.0 {
                            if slope < job.stop {
                                stopped = true;
                                break;
                            }
                            // The last plane's slope stops nothing: no
                            // pass follows it.
                            if k < job.passes {
                                least = least.min(slope);
                            }
                        }
                        (plane_gain, plane_bytes) = (gain, bytes);
                    }
                }
                if predictable {
                    mq.flush_predictable(out);
                } else {
                    mq.flush(out);
                }
                mq::pass_lengths(&out[seg..], self.snaps, self.lens);
            }
            // The segment keeps only the bytes its last pass needs; under
            // predictable termination, all it was flushed to (D.4.2), which
            // a decoder checking it reads whole.
            if predictable && let Some(last) = self.lens.last_mut() {
                *last = (out.len() - seg) as u32;
            }
            out.truncate(seg + self.lens.last().map_or(0, |&l| l as usize));
            let at = (seg - start) as u32;
            for (p, &len) in passes[first..].iter_mut().zip(self.lens.iter()) {
                p.len = at + len;
            }
        }
        least
    }

    /// Codes a significance propagation or refinement pass in raw bits.
    #[inline(always)]
    fn raw_pass<S: Simd>(&mut self, simd: S, kind: Kind, bits: &mut RawEncoder, out: &mut Vec<u8>) {
        match kind {
            Kind::Significance => {
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    each_column!(self, simd, row, propagates, |x| {
                        self.significance_raw(bits, out, s, row + x, x)
                    });
                }
            }
            Kind::Refinement => {
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    each_column!(self, simd, row, refines, |x| {
                        self.refinement_raw(bits, out, s, row + x, x);
                        false
                    });
                }
            }
            Kind::Cleanup => unreachable!("a cleanup pass is never raw"),
        }
    }

    /// Codes a pass of the arithmetic encoder.
    ///
    /// Each kind of pass is a function of its own, compiled for the
    /// instruction set, with the encoder's registers in a local: the
    /// optimiser keeps a loop's registers better in a function that holds
    /// one kind than in one that holds all three.
    #[inline(always)]
    fn pass<S: Simd>(
        &mut self,
        simd: S,
        kind: Kind,
        mq: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
    ) {
        match kind {
            Kind::Significance => self.significance_pass(simd, mq, out, cx),
            Kind::Refinement => self.refinement_pass(simd, mq, out, cx),
            Kind::Cleanup => self.cleanup_pass(simd, mq, out, cx),
        }
    }

    /// A significance propagation pass of the arithmetic encoder.
    #[inline(never)]
    fn significance_pass<S: Simd>(
        &mut self,
        simd: S,
        enc: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let mut held = *enc;
                self.significance_groups(simd, &mut held, out, cx);
                *enc = held;
            },
        );
    }

    /// The significance propagation of every stripe, 16 columns at a time.
    ///
    /// The samples of a group to code are a map (see [`spread`]): those
    /// neither significant nor visited that have a significant neighbour as
    /// the group is reached, and those a sample coded before them in the
    /// group gives one ([`GAINS`]). The next group's words are read after
    /// this one's samples are coded, and tell of what those gave it.
    #[inline(always)]
    fn significance_groups<S: Simd>(
        &mut self,
        simd: S,
        mq: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
    ) {
        let (w, stride, stripes) = (self.w, self.stride, self.stripes);
        let (shift, half, vcausal) = (self.shift, self.half, self.vcausal);
        let (zc, data) = (self.zc, self.data);
        let words = &mut *self.words;
        let (mut sig_n, mut sig_t) = (0u64, M::Wide::default());
        let zero = u32x16::splat(simd, 0);
        for s in 0..stripes {
            let row = (s + 1) * stride + 1;
            let top = 4 * s * w;
            let mut x0 = 0;
            while x0 < w {
                let n = (w - x0).min(16);
                let base = row + x0;
                let v = u32x16::from_slice(simd, &words[base..base + 16]);
                // The samples neither significant nor visited, and those of
                // them with a significant neighbour.
                let (mut free, mut rest) = (0u64, 0u64);
                for r in 0..4u32 {
                    let unseen = (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(zero);
                    let near = (v & u32x16::splat(simd, NEIGHBOURS << (3 * r))).simd_ne(zero);
                    free |= spread(unseen.to_bitmask()) << r;
                    rest |= spread((unseen & near).to_bitmask()) << r;
                }
                // Short of 16 columns, the words after the stripe's last
                // are not its samples.
                let inside = u64::MAX >> (64 - 4 * n);
                free &= inside;
                rest &= inside;
                let mut coded = rest;
                while rest != 0 {
                    let p = rest.trailing_zeros();
                    rest &= rest - 1;
                    let (x, r) = ((p >> 2) as usize, p & 3);
                    let i = base + x;
                    let mut f = words[i];
                    let ctx = zc[(f >> (3 * r) & 0x1FF) as usize];
                    let sample = data[top + x0 + x + r as usize * w];
                    let bit = sample.bit(shift);
                    mq.encode(out, &mut cx[usize::from(ctx)], bit);
                    if bit != 0 {
                        let neg = sample.sign();
                        let t = sign_entry(f, words[i - 1], words[i + 1], r);
                        mq.encode(out, &mut cx[CTX_SIGN + (t & 7) as usize], neg ^ (t >> 3));
                        sig_n += 1;
                        sig_t += sample.t(shift, half);
                        set_significant(words, stride, vcausal, &mut f, i, r, neg);
                        words[i] = f;
                        let gained = GAINS[r as usize] << (p & !3) & free & !coded;
                        rest |= gained;
                        coded |= gained;
                    }
                }
                // Every sample coded is visited.
                if coded != 0 {
                    flag(&mut words[base..base + n], coded, visited(0));
                }
                x0 += 16;
            }
        }
        self.acc.sig_n += sig_n;
        self.acc.sig_t += sig_t;
    }

    /// A magnitude refinement pass of the arithmetic encoder.
    #[inline(never)]
    fn refinement_pass<S: Simd>(
        &mut self,
        simd: S,
        enc: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let mut held = *enc;
                self.refinement_groups(simd, &mut held, out, cx);
                *enc = held;
            },
        );
    }

    /// The magnitude refinement of every stripe, 16 columns at a time.
    ///
    /// The samples of a group to refine, those significant before this
    /// plane, are a map (see [`spread`]). No decision of the pass changes
    /// what another reads, so the map is whole from the start, and its
    /// samples' flags are set together after them.
    #[inline(always)]
    fn refinement_groups<S: Simd>(
        &mut self,
        simd: S,
        mq: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
    ) {
        let (w, stride, stripes) = (self.w, self.stride, self.stripes);
        let (shift, half) = (self.shift, self.half);
        let data = self.data;
        let words = &mut *self.words;
        let none = M::Wide::default();
        let (mut all_n, mut one_n) = (0u64, 0u64);
        let (mut one_t, mut zero_t) = (none, none);
        for s in 0..stripes {
            let row = (s + 1) * stride + 1;
            let top = 4 * s * w;
            let mut x0 = 0;
            while x0 < w {
                let n = (w - x0).min(16);
                let base = row + x0;
                let v = u32x16::from_slice(simd, &words[base..base + 16]);
                let mut rest = 0u64;
                for r in 0..4u32 {
                    let old = (v & u32x16::splat(simd, sig(r) | visited(r)))
                        .simd_eq(u32x16::splat(simd, sig(r)));
                    rest |= spread(old.to_bitmask()) << r;
                }
                rest &= u64::MAX >> (64 - 4 * n);
                let refining = rest;
                all_n += u64::from(refining.count_ones());
                while rest != 0 {
                    let p = rest.trailing_zeros();
                    rest &= rest - 1;
                    let (x, r) = ((p >> 2) as usize, p & 3);
                    let f = words[base + x];
                    let first = 14 + usize::from(f >> (3 * r) & NEIGHBOURS != 0);
                    let ctx = select_unpredictable(f & refined(r) != 0, 16, first);
                    let sample = data[top + x0 + x + r as usize * w];
                    let bit = sample.bit(shift);
                    mq.encode(out, &mut cx[ctx], bit);
                    // No branch on the bit: it is as often one as the other.
                    let one = bit != 0;
                    let t = sample.t(shift, half);
                    one_n += u64::from(one);
                    one_t += select_unpredictable(one, t, none);
                    zero_t += select_unpredictable(one, none, t);
                }
                if refining != 0 {
                    flag(&mut words[base..base + n], refining, refined(0));
                }
                x0 += 16;
            }
        }
        self.acc.one_n += one_n;
        self.acc.one_t += one_t;
        self.acc.zero_n += all_n - one_n;
        self.acc.zero_t += zero_t;
    }

    /// A cleanup pass.
    #[inline(never)]
    fn cleanup_pass<S: Simd>(
        &mut self,
        simd: S,
        enc: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let mut held = *enc;
                let mq = &mut held;
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    self.cleanup_stripe(simd, mq, out, cx, s);
                    // Cleanup is the plane's last pass: the stripe's visit
                    // flags clear for the next plane, save those marking
                    // rows outside the block.
                    let keep = if s + 1 == self.stripes {
                        !VISITED_ALL | self.outside
                    } else {
                        !VISITED_ALL
                    };
                    for f in &mut self.words[row..row + self.w] {
                        *f &= keep;
                    }
                }
                *enc = held;
            },
        );
    }

    /// Which of the `n` columns, at most 64, from `row` have work by
    /// `work`, a bit each. `work` is a closure marked `#[inline(always)]`
    /// (see [`rows`]).
    #[inline(always)]
    fn columns<S: Simd>(
        &self,
        simd: S,
        row: usize,
        n: usize,
        work: impl Fn(S, u32x16<S>) -> mask32x16<S>,
    ) -> u64 {
        let mut found = 0;
        let mut x = 0;
        while x < n {
            let v = u32x16::from_slice(simd, &self.words[row + x..row + x + 16]);
            found |= work(simd, v).to_bitmask() << x;
            x += 16;
        }
        found
    }

    /// The cleanup of stripe `s`.
    ///
    /// The stripe's quiet columns are found 64 at a time ([`Self::quiet`]),
    /// and the samples to code 16 columns at a time, as a map (see
    /// [`spread`]): those neither significant nor visited. Nothing a
    /// decision of the pass does adds a sample to them or takes one away.
    #[inline(always)]
    fn cleanup_stripe<S: Simd>(
        &mut self,
        simd: S,
        mq: &mut MqEncoder,
        out: &mut Vec<u8>,
        cx: &mut [Cx; 19],
        s: usize,
    ) {
        let (w, stride) = (self.w, self.stride);
        let (shift, half, vcausal) = (self.shift, self.half, self.vcausal);
        let (zc, data) = (self.zc, self.data);
        let (mut sig_n, mut sig_t) = (0u64, M::Wide::default());
        let zero = u32x16::splat(simd, 0);
        let row = (s + 1) * stride + 1;
        let top = 4 * s * w;
        let mut c0 = 0;
        while c0 < w {
            let n64 = (w - c0).min(64);
            let quiet = self.quiet(simd, s, row, c0, n64);
            let words = &mut *self.words;
            // The first of the 64 columns that no run has taken.
            let mut from = 0;
            let mut g = 0;
            while g < n64 {
                let n = (n64 - g).min(16);
                if from >= g + n {
                    g += 16;
                    continue;
                }
                let base = row + c0 + g;
                let v = u32x16::from_slice(simd, &words[base..base + 16]);
                let mut rest = 0u64;
                for r in 0..4u32 {
                    let unseen = (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(zero);
                    rest |= spread(unseen.to_bitmask()) << r;
                }
                // Short of 16 columns, the words after the stripe's last
                // are not its samples; nor are the columns a run took.
                rest &= u64::MAX >> (64 - 4 * n);
                rest &= u64::MAX << (4 * from.saturating_sub(g));
                while rest != 0 {
                    let p = rest.trailing_zeros();
                    let (x, r) = ((p >> 2) as usize, p & 3);
                    let i = base + x;
                    let m = top + c0 + g + x;
                    let mut f = words[i];
                    if f == 0 {
                        // Nothing significant in or around the column, so
                        // none of its samples is coded yet and this is its
                        // first: run-length mode.
                        debug_assert!(r == 0, "an empty column met at row {r}");
                        // The quiet columns from this one on. Coding a
                        // column changes, of the columns after it in its
                        // stripe, only the next, and a quiet column changes
                        // none: so the first of a run is looked at again,
                        // here, and the rest are as they were.
                        let run = (quiet >> (g + x)).trailing_ones();
                        if run > 1 {
                            mq.encode_zeros(out, &mut cx[CTX_RUN], run);
                            from = g + x + run as usize;
                            rest &= u64::MAX.checked_shl(p + 4 * run).unwrap_or(0);
                            continue;
                        }
                        rest &= !(0xF << p);
                        let bits = data[m].bit(shift)
                            | data[m + w].bit(shift) << 1
                            | data[m + 2 * w].bit(shift) << 2
                            | data[m + 3 * w].bit(shift) << 3;
                        if bits == 0 {
                            mq.encode(out, &mut cx[CTX_RUN], 0);
                            continue;
                        }
                        mq.encode(out, &mut cx[CTX_RUN], 1);
                        let first = bits.trailing_zeros();
                        mq.encode(out, &mut cx[CTX_UNIFORM], first >> 1);
                        mq.encode(out, &mut cx[CTX_UNIFORM], first & 1);
                        let sample = data[m + first as usize * w];
                        let neg = sample.sign();
                        // No neighbour is significant: the first sign
                        // context, no flip.
                        mq.encode(out, &mut cx[CTX_SIGN], neg);
                        sig_n += 1;
                        sig_t += sample.t(shift, half);
                        set_significant(words, stride, vcausal, &mut f, i, first, neg);
                        words[i] = f;
                        // The rows under it are zero coded.
                        rest |= (0xE << first & 0xF) << p;
                        continue;
                    }
                    rest &= rest - 1;
                    let ctx = zc[(f >> (3 * r) & 0x1FF) as usize];
                    let sample = data[m + r as usize * w];
                    let bit = sample.bit(shift);
                    mq.encode(out, &mut cx[usize::from(ctx)], bit);
                    if bit != 0 {
                        let neg = sample.sign();
                        let t = sign_entry(f, words[i - 1], words[i + 1], r);
                        mq.encode(out, &mut cx[CTX_SIGN + (t & 7) as usize], neg ^ (t >> 3));
                        sig_n += 1;
                        sig_t += sample.t(shift, half);
                        set_significant(words, stride, vcausal, &mut f, i, r, neg);
                        words[i] = f;
                    }
                }
                g += 16;
            }
            c0 += 64;
        }
        self.acc.sig_n += sig_n;
        self.acc.sig_t += sig_t;
    }

    /// The quiet columns among `n`, at most 64, of a stripe: a bit each.
    ///
    /// The columns are those from column `c0` of stripe `s`, whose words
    /// start at `row`.
    ///
    /// A quiet column has nothing significant in or around it, so that it
    /// is coded in run-length mode, and no bit of the plane in its four
    /// samples, so that its run-length decision is a 0 and nothing of it
    /// changes. A last stripe short of four rows has none: its words mark
    /// the rows outside the block.
    #[inline(always)]
    fn quiet<S: Simd>(&self, simd: S, s: usize, row: usize, c0: usize, n: usize) -> u64 {
        let zero = u32x16::splat(simd, 0);
        let mut quiet = 0;
        let mut x = 0;
        while x < n {
            let at = row + c0 + x;
            let v = u32x16::from_slice(simd, &self.words[at..at + 16]);
            // The words past the block's last column are empty too, and
            // have no samples.
            let columns = (n - x).min(16);
            let empty = v.simd_eq(zero).to_bitmask() & ((1 << columns) - 1);
            if empty != 0 {
                let m = 4 * s * self.w + c0 + x;
                let clear = M::clear(simd, self.data, m, self.w, self.shift, empty, columns);
                quiet |= (empty & clear) << x;
            }
            x += 16;
        }
        quiet
    }

    /// The sample of row `R` of the column whose top sample is `m`.
    #[inline(always)]
    fn sample<const R: u32>(&self, m: usize) -> M {
        self.data[m + R as usize * self.w]
    }

    /// Twice the magnitude below the plane above, with its fraction bits
    /// and the half bit.
    #[inline(always)]
    fn t(&self, v: M) -> M::Wide {
        v.t(self.shift, self.half)
    }

    /// Counts a refinement whose bit is `bit`, of a coefficient whose
    /// figure is `t`, with no branch on the bit: it is as often one as the
    /// other.
    #[inline(always)]
    fn count_refined(&mut self, bit: u32, t: M::Wide) {
        let one = bit != 0;
        let none = M::Wide::default();
        self.acc.one_n += u64::from(one);
        self.acc.one_t += select_unpredictable(one, t, none);
        self.acc.zero_n += u64::from(!one);
        self.acc.zero_t += select_unpredictable(one, none, t);
    }

    #[inline(always)]
    fn significance_raw(
        &mut self,
        bits: &mut RawEncoder,
        out: &mut Vec<u8>,
        s: usize,
        i: usize,
        x: usize,
    ) -> bool {
        let was = self.words[i];
        let mut f = was;
        let m = 4 * s * self.w + x;
        self.significance_raw_row::<0>(bits, out, &mut f, i, m);
        self.significance_raw_row::<1>(bits, out, &mut f, i, m);
        self.significance_raw_row::<2>(bits, out, &mut f, i, m);
        self.significance_raw_row::<3>(bits, out, &mut f, i, m);
        self.words[i] = f;
        (f ^ was) & SIG_ANY != 0
    }

    /// Significance propagation of row `R` in raw bits: its bit, and its
    /// sign where the bit is set.
    #[inline(always)]
    fn significance_raw_row<const R: u32>(
        &mut self,
        bits: &mut RawEncoder,
        out: &mut Vec<u8>,
        f: &mut u32,
        i: usize,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == 0 && *f >> (3 * R) & NEIGHBOURS != 0 {
            let v = self.sample::<R>(m);
            let bit = v.bit(self.shift);
            bits.put(out, bit);
            if bit != 0 {
                let neg = v.sign();
                bits.put(out, neg);
                self.acc.sig_n += 1;
                self.acc.sig_t += self.t(v);
                set_significant(self.words, self.stride, self.vcausal, f, i, R, neg);
            }
            *f |= visited(R);
        }
    }

    #[inline(always)]
    fn refinement_raw(
        &mut self,
        bits: &mut RawEncoder,
        out: &mut Vec<u8>,
        s: usize,
        i: usize,
        x: usize,
    ) {
        let mut f = self.words[i];
        let m = 4 * s * self.w + x;
        self.refinement_raw_row::<0>(bits, out, &mut f, m);
        self.refinement_raw_row::<1>(bits, out, &mut f, m);
        self.refinement_raw_row::<2>(bits, out, &mut f, m);
        self.refinement_raw_row::<3>(bits, out, &mut f, m);
        self.words[i] = f;
    }

    #[inline(always)]
    fn refinement_raw_row<const R: u32>(
        &mut self,
        bits: &mut RawEncoder,
        out: &mut Vec<u8>,
        f: &mut u32,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == sig(R) {
            let v = self.sample::<R>(m);
            let bit = v.bit(self.shift);
            bits.put(out, bit);
            self.count_refined(bit, self.t(v));
            *f |= refined(R);
        }
    }
}

#[cfg(test)]
mod tests;
