//! The code-block decoder for the common case: no code-block style flags
//! but predictable termination and selective arithmetic coding bypass, at
//! most 64x64 samples and at most [`MAX_PLANES`] bit-planes. It decodes
//! exactly what the generic decoder does, faster.
//!
//! - **One context word per column of a stripe.** Each word holds the
//!   significance of the column's 3x6 neighbourhood (the row above the
//!   stripe, its four rows and the row below, each with the columns to
//!   either side), so that row `r`'s eight neighbours and itself are the
//!   nine bits at `3r`. Beside them sit the column's six signs and, for
//!   each of its four rows, whether it has been refined and whether the
//!   current bit-plane has visited it.
//! - **Contexts from tables**: zero coding from the nine-bit window, sign
//!   coding from the four neighbours' significance and signs.
//! - **No edge tests.** The words have a column of padding on either side
//!   and a stripe of padding above and below, and the rows of a last
//!   stripe that lie outside the block are marked visited for good, so no
//!   pass tests a coordinate.
//! - **Only columns with work.** A pass finds a stripe's columns with work
//!   for it from their words, 16 at a time, and visits only those.
//!   Significance propagation has work in a row neither significant nor
//!   visited with a significant neighbour, and in the column after one
//!   that gains a significant sample. Refinement has work in a row
//!   significant before the plane. Cleanup has work in a row neither
//!   significant nor visited, and clears the stripe's visited bits
//!   together once it is done. A column's four rows are straight code,
//!   each with its shifts constant.
//! - **An MQ decoder without branches.** Its registers are locals of each
//!   pass, the code register reading up to six bytes ahead, and a decision
//!   selects its sub-interval, exchange, renormalisation shift and next
//!   state with no branch, only the refill of read-ahead bytes branching.
//!   In the high-rate blocks where Tier-1's time goes, half or more of the
//!   decisions renormalise and their symbols are close to a coin's toss,
//!   which leaves the common-path shortcut (Taubman and Marcellin, section
//!   17.1.1) mostly mispredicting.
//! - **The instruction set's vectors and bit instructions.** The passes are
//!   compiled for each instruction set level and run at the decoder's,
//!   which gives them the vectors that find columns with work and, at AVX2
//!   and above, `lzcnt` and BMI2's shifts.
//! - **Bypass in passes of its own.** Under selective arithmetic coding
//!   bypass (D.6) the significance propagation and refinement passes from
//!   the tenth on are raw bits, each such pair a codeword segment of its
//!   own and each cleanup another, on which the MQ decoder starts again.
//!   Their raw twins find columns with work as the others do and read a bit
//!   where those decide one, the sign with no context.
//!
//! Magnitudes are held at twice their value with the half bit of the last
//! plane decoded, as the generic decoder holds them, the sign in the top
//! bit. Only the block's own area is cleared before it is decoded.

use fearless_simd::prelude::*;
use fearless_simd::{Level, Simd, dispatch, mask32x16, u32x16};

use super::mq::Raw;
use super::{CTX_RUN, CTX_SIGN, CTX_UNIFORM, Faults, ZERO_CODING, grow, holds_marker};
use crate::Error;
use crate::tile::Orient;

/// The most bit-planes this decoder takes: a magnitude at twice its value,
/// with its half bit, and the intermediate a refinement adds before it
/// subtracts, stay clear of the sign bit.
pub(crate) const MAX_PLANES: u32 = 29;

/// The largest code-block side this decoder takes.
pub(crate) const MAX_SIDE: u32 = 64;

/// The sign bit of a decoded magnitude.
pub(crate) const NEG: u32 = 1 << 31;

/// The bit of a column's word holding the significance of the sample in
/// row `row` of the stripe (-1, the row above it, to 4, the row below it)
/// and column offset `dx` (-1, 0 or 1).
#[inline(always)]
const fn window_shift(row: i32, dx: i32) -> u32 {
    (3 * (row + 1) + dx + 1) as u32
}

/// The bit of a column's word holding the sign of its own sample in row
/// `row` of the stripe (-1 to 4).
#[inline(always)]
const fn sign_shift(row: i32) -> u32 {
    (19 + row) as u32
}

pub(crate) const fn sig(r: u32) -> u32 {
    1 << window_shift(r as i32, 0)
}

pub(crate) const fn refined(r: u32) -> u32 {
    1 << (24 + r)
}

pub(crate) const fn visited(r: u32) -> u32 {
    1 << (28 + r)
}

pub(crate) const SIG_ANY: u32 = sig(0) | sig(1) | sig(2) | sig(3);
pub(crate) const VISITED_ALL: u32 = 0xF << 28;
/// The nine-bit window less the sample itself.
pub(crate) const NEIGHBOURS: u32 = 0x1EF;

/// Zero coding contexts indexed by a row's nine-bit window, for LL and LH,
/// HL, and HH subbands.
pub(crate) static ZC: [[u8; 512]; 3] = window_tables();

const fn window_tables() -> [[u8; 512]; 3] {
    use super::{SIG_E, SIG_N, SIG_NE, SIG_NW, SIG_S, SIG_SE, SIG_SW, SIG_W};
    // Window bit to neighbour flag: NW N NE / W self E / SW S SE.
    const MAP: [u32; 9] = [
        SIG_NW, SIG_N, SIG_NE, SIG_W, 0, SIG_E, SIG_SW, SIG_S, SIG_SE,
    ];
    let mut t = [[0u8; 512]; 3];
    let mut i = 0;
    while i < 512 {
        let mut flags = 0;
        let mut b = 0;
        while b < 9 {
            if i >> b & 1 != 0 {
                flags |= MAP[b];
            }
            b += 1;
        }
        let mut o = 0;
        while o < 3 {
            t[o][i] = ZERO_CODING[o][flags as usize];
            o += 1;
        }
        i += 1;
    }
    t
}

/// Sign contexts (T.800 Table D.3) indexed by the north, south, west and
/// east neighbours' significance and sign, two bits each in that order
/// from the bottom: the context's offset from the first sign context, and
/// the predicted sign's flip in bit 3.
pub(crate) static SC: [u8; 256] = sign_table();

/// One neighbour's contribution to a sign context: 0 where insignificant,
/// else 1 or -1 by its sign.
const fn contribution(index: usize, n: usize) -> i32 {
    if index >> (2 * n) & 1 == 0 {
        0
    } else if index >> (2 * n + 1) & 1 != 0 {
        -1
    } else {
        1
    }
}

const fn sign_table() -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let v = contribution(i, 0) + contribution(i, 1);
        let h = contribution(i, 2) + contribution(i, 3);
        let v = if v > 1 {
            1
        } else if v < -1 {
            -1
        } else {
            v
        };
        let h = if h > 1 {
            1
        } else if h < -1 {
            -1
        } else {
            h
        };
        let (h, v, flip) = if h < 0 || (h == 0 && v < 0) {
            (-h, -v, 1)
        } else {
            (h, v, 0)
        };
        let ctx = match (h, v) {
            (1, 1) => 4,
            (1, 0) => 3,
            (1, -1) => 2,
            (0, 1) => 1,
            _ => 0,
        };
        t[i] = ctx | flip << 3;
        i += 1;
    }
    t
}

/// The probability estimation table (T.800 Table C.2), indexed by a context
/// state that holds its most probable symbol in bit 0. Each entry is one
/// word, so that a decision loads it once: Qe shifted to the top of the
/// code register in its top 16 bits ([`QE`]), the state after a least
/// probable symbol in bits 8 to 15 and after a most probable one in bits 0
/// to 7, the switch of the most probable symbol built in. Indexed by any
/// byte, so that no lookup needs a bounds check; states past the 94 that
/// exist are never reached.
pub(crate) static TABLE: [u64; 256] = state_table();

/// Qe's bits in an entry of [`TABLE`].
pub(crate) const QE: u64 = 0xFFFF << 48;

const fn state_table() -> [u64; 256] {
    use super::mq::STATES;
    let mut t = [0u64; 256];
    let mut i = 0;
    while i < 94 {
        let (qe, nmps, nlps, switch) = STATES[i >> 1];
        let mps = (i & 1) as u8;
        let nmps = nmps << 1 | mps;
        let nlps = nlps << 1 | (mps ^ switch as u8);
        t[i] = (qe as u64) << 48 | (nlps as u64) << 8 | nmps as u64;
        i += 1;
    }
    t
}

/// The initial context states (T.800 Table D.7), most probable symbol 0.
pub(crate) const INITIAL: [u8; 19] = {
    let mut c = [0u8; 19];
    c[0] = 4 << 1;
    c[CTX_RUN] = 3 << 1;
    c[CTX_UNIFORM] = 46 << 1;
    c
};

/// The MQ decoder's registers (T.800 C.3): the code register `C` in the top
/// 16 bits of a 64-bit word, with up to 47 bits of the codeword read ahead
/// below it and a 1 bit, the sentinel, just below those, and the interval
/// `A` at the same scale. The sentinel's place says how many bits lie ahead,
/// so no register counts them: fewer than 16 once the low 32 bits are
/// clear. They are a local of each pass, kept in registers.
#[derive(Clone, Copy)]
struct Reg {
    a: u64,
    c: u64,
}

/// The MQ decoder's input: the codeword and how far it has been read.
struct Mq<'a> {
    data: &'a [u8],
    pos: usize,
    /// Whether a marker has been reached, after which 1 bits are fed.
    marker: bool,
}

impl<'a> Mq<'a> {
    /// Starts decoding `data`, which ends with 0xFF 0xFF (INITDEC), giving
    /// the input and the registers.
    fn new(data: &'a [u8]) -> (Self, Reg) {
        debug_assert!(data.ends_with(&[0xFF, 0xFF]));
        let mut mq = Self {
            data,
            pos: 1,
            marker: false,
        };
        // The first byte is shifted in by 7 before the second is read, so
        // that the second, as BYTEIN reads it during INITDEC, carries into
        // the first.
        let c = mq.refill((u64::from(data[0]) << 48 | 1 << 47) << 7);
        (mq, Reg { a: 1 << 63, c })
    }

    /// Reads bytes into `c` until at least 40 bits lie ahead (BYTEIN), moving
    /// its sentinel below them. After 0xFF a byte above 0x8F is a marker,
    /// never consumed; from it on 1 bits are fed, so that the codeword's
    /// closing 0xFF 0xFF is never read past.
    ///
    /// Any other byte after 0xFF holds 7 bits under a stuff bit, which
    /// carries into the 0xFF. C.3.4 adds such a byte to the code register
    /// only once every bit before it has been shifted into `C` and another
    /// shift needs it, and a carry that `C` saw sooner could decide a
    /// decision otherwise. So a byte whose stuff bit is set waits: the
    /// read-ahead stops before it, leaving the sentinel to rise into `C` as
    /// the bits run out, and the byte is added once it has, at the place it
    /// would have reached, with no decision between.
    #[inline(never)]
    fn refill(&mut self, c: u64) -> u64 {
        // Negative where the shifts have run past the bits read ahead.
        let mut bits = 47 - c.trailing_zeros() as i32;
        let mut c = c & (c - 1);
        while bits < 40 {
            if self.marker {
                c += 0xFF << (40 - bits);
                bits += 8;
                continue;
            }
            let next = self.data[self.pos];
            if self.data[self.pos - 1] == 0xFF {
                if next > 0x8F {
                    self.marker = true;
                    continue;
                }
                if next & 0x80 != 0 && bits >= 0 {
                    break;
                }
                c += u64::from(next) << (41 - bits);
                bits += 7;
            } else {
                c += u64::from(next) << (40 - bits);
                bits += 8;
            }
            self.pos += 1;
        }
        c | 1 << (47 - bits)
    }

    /// Decodes one decision in the context whose state is `cx` (DECODE),
    /// without a branch on the symbol or on renormalisation: half or more
    /// of a high-rate block's decisions renormalise, and their outcome is
    /// close to a coin's toss.
    #[inline(always)]
    fn decode(&mut self, r: &mut Reg, cx: &mut u8) -> u32 {
        let state = *cx;
        let e = TABLE[usize::from(state)];
        let qe = e & QE;
        let a = r.a - qe;
        // The lower sub-interval leaves C and takes Qe as the interval; the
        // upper takes Qe from C. Where the sub-interval taken is the smaller,
        // the symbols are exchanged.
        let lower = r.c < qe;
        let c = if lower { r.c } else { r.c - qe };
        let a = if lower { qe } else { a };
        let lps = lower == (r.a - qe >= qe);
        let n = a.leading_zeros();
        let mps = if n != 0 { e as u8 } else { state };
        *cx = if lps { (e >> 8) as u8 } else { mps };
        r.a = a << n;
        r.c = c << n;
        if r.c as u32 == 0 {
            r.c = self.refill(r.c);
        }
        u32::from(state & 1) ^ u32::from(lps)
    }
}

/// A codeword segment of a [`Job`]: its bytes, which `data[start..end]`
/// holds with 0xFF 0xFF after them, and the coding passes they hold.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Segment {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) passes: u32,
}

/// One code-block for [`Fast::decode`]: a block of `width` by `height`
/// samples and `planes` bit-planes, its codeword segments in `data`.
#[derive(Clone, Copy)]
pub(crate) struct Job<'d> {
    pub(crate) data: &'d [u8],
    pub(crate) segments: &'d [Segment],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) orient: Orient,
    pub(crate) planes: u32,
    /// Whether the block takes selective arithmetic coding bypass.
    pub(crate) bypass: bool,
}

/// A code-block decoder for the common case, holding its buffers between
/// blocks.
#[derive(Debug, Default)]
pub(crate) struct Fast {
    words: Vec<u32>,
    /// Magnitudes and signs, row after row.
    mags: Vec<u32>,
    width: usize,
    height: usize,
}

/// The context words a block of `w` by `h` samples takes: its stripes and
/// one of padding above and below, each a padding column either side, and
/// room past the last to read a stripe's words 16 at a time.
pub(crate) fn words(w: usize, h: usize) -> usize {
    (h.div_ceil(4) + 2) * (w + 2) + 64
}

impl Fast {
    /// The bytes its magnitudes and context words hold.
    #[cfg(test)]
    pub(super) fn buffers_held(&self) -> u64 {
        ((self.mags.capacity() + self.words.capacity()) * 4) as u64
    }

    /// Makes room for `mags` magnitudes and `words` context words, letting
    /// a buffer with less go before taking the larger.
    pub(crate) fn reserve(&mut self, mags: usize, words: usize) -> Result<(), Error> {
        if self.mags.capacity() < mags {
            self.mags = Vec::new();
            self.mags
                .try_reserve_exact(mags)
                .map_err(|_| Error::OutOfMemory)?;
        }
        if self.words.capacity() < words {
            self.words = Vec::new();
            self.words
                .try_reserve_exact(words)
                .map_err(|_| Error::OutOfMemory)?;
        }
        Ok(())
    }

    /// Decodes `job`, whose samples are then read with [`row`](Self::row).
    ///
    /// The passes are compiled once for each instruction set level and run
    /// at `level`, which gives them the vectors they find columns with work
    /// with and, at AVX2 and above, the bit instructions that come with
    /// them (`lzcnt`, and BMI2's shifts that take any register).
    pub(crate) fn decode(&mut self, level: Level, job: &Job<'_>) -> Faults {
        let &Job {
            data,
            segments,
            width,
            height,
            orient,
            planes,
            bypass,
        } = job;
        let passes = segments
            .iter()
            .fold(0u32, |n, seg| n.saturating_add(seg.passes));
        debug_assert!(width <= MAX_SIDE && height <= MAX_SIDE && planes <= MAX_PLANES);
        let (w, h) = (width as usize, height as usize);
        grow(&mut self.mags, w * h);
        self.mags[..w * h].fill(0);
        self.width = w;
        self.height = h;
        let mut faults = Faults::default();
        if planes == 0 || passes == 0 || w == 0 || h == 0 {
            return faults;
        }
        let max_passes = 3 * planes - 2;
        if passes > max_passes {
            faults.too_many_passes = true;
        }
        let stripes = h.div_ceil(4);
        let stride = w + 2;
        self.words.clear();
        // Past the last stripe, room to read a stripe's words 16 at a time.
        grow(&mut self.words, words(w, h));
        // The rows of a last stripe that lie outside the block.
        let short = h % 4;
        let outside = if short == 0 {
            0
        } else {
            VISITED_ALL & !(visited(short as u32) - 1)
        };
        if outside != 0 {
            let row = stripes * stride + 1;
            self.words[row..row + w].fill(outside);
        }
        let zc = match orient {
            Orient::Ll | Orient::Lh => &ZC[0],
            Orient::Hl => &ZC[1],
            Orient::Hh => &ZC[2],
        };
        let mut b = Block {
            words: &mut self.words,
            mags: &mut self.mags[..w * h],
            w,
            stride,
            stripes,
            outside,
            zc,
            mag: 0,
        };
        let begun =
            dispatch!(level, simd => b.passes(simd, data, segments, planes, max_passes, bypass));
        // As the generic decoder does, each segment begun is searched for a
        // marker.
        faults.marker = segments[..begun]
            .iter()
            .any(|seg| holds_marker(&data[seg.start..seg.end - 2]));
        faults
    }

    /// The last block's row `y`: magnitudes at twice their value, with the
    /// half bit, and the sign in [`NEG`].
    pub(crate) fn row(&self, y: usize) -> &[u32] {
        let w = self.width;
        &self.mags[y * w..(y + 1) * w]
    }
}

/// One pass's place in the plane order: the first is a cleanup, then each
/// plane has a significance propagation, a refinement and a cleanup.
#[derive(Clone, Copy)]
enum Kind {
    Significance,
    Refinement,
    Cleanup,
}

/// Pass `k`'s kind and plane, for a block of `planes` bit-planes.
#[inline(always)]
fn pass(k: u32, planes: u32) -> (Kind, u32) {
    let kind = match k % 3 {
        1 => Kind::Significance,
        2 => Kind::Refinement,
        _ => Kind::Cleanup,
    };
    (kind, planes - 1 - k.div_ceil(3))
}

/// Which of 16 columns' words show work for significance propagation: a
/// row neither significant nor visited, with a significant neighbour.
#[inline(always)]
pub(crate) fn propagates<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    let zero = u32x16::splat(simd, 0);
    let row = |r: u32| {
        let free = (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(zero);
        free & (v & u32x16::splat(simd, NEIGHBOURS << (3 * r))).simd_ne(zero)
    };
    row(0) | row(1) | row(2) | row(3)
}

/// Which of 16 columns' words show work for refinement: a row significant
/// before this plane.
#[inline(always)]
pub(crate) fn refines<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    let row = |r: u32| {
        (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(u32x16::splat(simd, sig(r)))
    };
    row(0) | row(1) | row(2) | row(3)
}

/// Which of 16 columns' words show work for cleanup: a row neither
/// significant nor visited.
#[inline(always)]
pub(crate) fn cleans<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    let zero = u32x16::splat(simd, 0);
    let row = |r: u32| (v & u32x16::splat(simd, sig(r) | visited(r))).simd_eq(zero);
    row(0) | row(1) | row(2) | row(3)
}

/// One block's state while its passes are decoded.
struct Block<'b> {
    words: &'b mut [u32],
    mags: &'b mut [u32],
    w: usize,
    stride: usize,
    stripes: usize,
    /// The visited bits of a last stripe's rows outside the block.
    outside: u32,
    zc: &'static [u8; 512],
    /// The magnitude a sample becoming significant in this plane takes.
    mag: u32,
}

impl Block<'_> {
    /// Decodes the passes of `segments` in `data`, the first at plane
    /// `planes - 1`, giving how many segments it began. As the generic
    /// decoder does, it stops at pass `limit`, and at a pass its segment's
    /// coder does not code, a segment's first pass saying whether it is raw.
    #[inline(always)]
    fn passes<S: Simd>(
        &mut self,
        simd: S,
        data: &[u8],
        segments: &[Segment],
        planes: u32,
        limit: u32,
        bypass: bool,
    ) -> usize {
        let raw = |k: u32| bypass && k >= 10 && !k.is_multiple_of(3);
        let mut cx = INITIAL;
        let mut k = 0u32;
        for (n, seg) in segments.iter().enumerate() {
            let bytes = &data[seg.start..seg.end];
            let end = k.saturating_add(seg.passes);
            if raw(k) {
                let mut bits = Raw::new(bytes);
                while k < end {
                    if k >= limit || !raw(k) {
                        return n + 1;
                    }
                    self.raw_pass(simd, k, planes, &mut bits);
                    k += 1;
                }
            } else {
                let (mut mq, mut d) = Mq::new(bytes);
                while k < end {
                    if k >= limit || raw(k) {
                        return n + 1;
                    }
                    self.pass(simd, k, planes, &mut mq, &mut d, &mut cx);
                    k += 1;
                }
            }
        }
        segments.len()
    }

    /// Decodes pass `k` of a block of `planes` bit-planes, a significance
    /// propagation or refinement pass of raw bits.
    #[inline(always)]
    fn raw_pass<S: Simd>(&mut self, simd: S, k: u32, planes: u32, bits: &mut Raw<'_>) {
        let (kind, plane) = pass(k, planes);
        let all = u64::MAX >> (64 - self.w);
        match kind {
            Kind::Significance => {
                self.mag = 3 << plane;
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    let mut rest = self.columns(simd, row, propagates) & all;
                    while rest != 0 {
                        let x = rest.trailing_zeros() as usize;
                        rest &= rest - 1;
                        let changed = self.significance_raw(bits, s, row + x, x);
                        rest |= u64::from(changed) << x << 1 & all;
                    }
                }
            }
            Kind::Refinement => {
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    let mut rest = self.columns(simd, row, refines) & all;
                    while rest != 0 {
                        let x = rest.trailing_zeros() as usize;
                        rest &= rest - 1;
                        self.refinement_raw(bits, plane, s, row + x, x);
                    }
                }
            }
            // A cleanup pass is always arithmetic coded.
            Kind::Cleanup => debug_assert!(false, "pass {k} is a cleanup"),
        }
    }

    /// Decodes pass `k` of a block of `planes` bit-planes. Each stripe's
    /// columns with work in the pass are found together from their words,
    /// and only those are visited.
    #[inline(always)]
    fn pass<S: Simd>(
        &mut self,
        simd: S,
        k: u32,
        planes: u32,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [u8; 19],
    ) {
        let (kind, plane) = pass(k, planes);
        let mut d = *reg;
        // The block's columns.
        let all = u64::MAX >> (64 - self.w);
        match kind {
            Kind::Significance => {
                self.mag = 3 << plane;
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    let mut rest = self.columns(simd, row, propagates) & all;
                    while rest != 0 {
                        let x = rest.trailing_zeros() as usize;
                        rest &= rest - 1;
                        let changed = self.significance(mq, &mut d, cx, s, row + x, x);
                        // A sample made significant may give the next column
                        // work.
                        rest |= u64::from(changed) << x << 1 & all;
                    }
                }
            }
            Kind::Refinement => {
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    let mut rest = self.columns(simd, row, refines) & all;
                    while rest != 0 {
                        let x = rest.trailing_zeros() as usize;
                        rest &= rest - 1;
                        self.refinement(mq, &mut d, cx, plane, s, row + x, x);
                    }
                }
            }
            Kind::Cleanup => {
                self.mag = 3 << plane;
                for s in 0..self.stripes {
                    let row = (s + 1) * self.stride + 1;
                    let mut rest = self.columns(simd, row, cleans) & all;
                    while rest != 0 {
                        let x = rest.trailing_zeros() as usize;
                        rest &= rest - 1;
                        self.cleanup(mq, &mut d, cx, s, row + x, x);
                    }
                    // No column reads another's visited bits, so they are
                    // cleared for the next plane once the stripe is done.
                    let keep = self.keep(s);
                    for f in &mut self.words[row..row + self.w] {
                        *f &= keep;
                    }
                }
            }
        }
        *reg = d;
    }

    /// The columns of the stripe whose first word is `row`, a bit each, that
    /// `work` finds work in, from their words 16 at a time; bits past the
    /// block's width are meaningless.
    #[inline(always)]
    fn columns<S: Simd>(
        &self,
        simd: S,
        row: usize,
        work: impl Fn(S, u32x16<S>) -> mask32x16<S>,
    ) -> u64 {
        let mut found = 0;
        let mut x = 0;
        while x < self.w {
            let v = u32x16::from_slice(simd, &self.words[row + x..row + x + 16]);
            found |= work(simd, v).to_bitmask() << x;
            x += 16;
        }
        found
    }

    /// The bits a cleanup leaves in stripe `s`'s words: all but the visited
    /// ones, which a last stripe keeps for its rows outside the block.
    #[inline(always)]
    fn keep(&self, s: usize) -> u32 {
        if s + 1 == self.stripes {
            !VISITED_ALL | self.outside
        } else {
            !VISITED_ALL
        }
    }

    /// Marks row `R` of the column at word `i` significant with sign `neg`,
    /// telling the neighbouring columns and stripes; the column's own word
    /// is `f`, held by the caller.
    #[inline(always)]
    fn set_significant<const R: u32>(&mut self, f: &mut u32, i: usize, neg: u32) {
        let (s, r) = (self.stride, R as i32);
        *f |= sig(R) | neg << sign_shift(r);
        // The sample is the east neighbour of the column before and the
        // west neighbour of the column after.
        self.words[i - 1] |= 1 << window_shift(r, 1);
        self.words[i + 1] |= 1 << window_shift(r, -1);
        // A first row is the row below the stripe above; a last row, the
        // row above the stripe below.
        if R == 0 {
            self.words[i - s - 1] |= 1 << window_shift(4, 1);
            self.words[i - s] |= 1 << window_shift(4, 0) | neg << sign_shift(4);
            self.words[i - s + 1] |= 1 << window_shift(4, -1);
        } else if R == 3 {
            self.words[i + s - 1] |= 1 << window_shift(-1, 1);
            self.words[i + s] |= 1 << window_shift(-1, 0) | neg << sign_shift(-1);
            self.words[i + s + 1] |= 1 << window_shift(-1, -1);
        }
    }

    /// Decodes row `R`'s sign, from the neighbours in `f` and the columns
    /// on either side.
    #[inline(always)]
    fn sign<const R: u32>(
        &self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        f: u32,
        i: usize,
    ) -> u32 {
        let west = self.words[i - 1];
        let east = self.words[i + 1];
        let r = R as i32;
        let bit = |word: u32, shift: u32| word >> shift & 1;
        // The north, south, west and east neighbours' significance and
        // sign, as [`SC`] is indexed.
        let index = bit(f, window_shift(r - 1, 0))
            | bit(f, sign_shift(r - 1)) << 1
            | bit(f, window_shift(r + 1, 0)) << 2
            | bit(f, sign_shift(r + 1)) << 3
            | bit(f, window_shift(r, -1)) << 4
            | bit(west, sign_shift(r)) << 5
            | bit(f, window_shift(r, 1)) << 6
            | bit(east, sign_shift(r)) << 7;
        let t = u32::from(SC[index as usize]);
        mq.decode(d, &mut cx[CTX_SIGN + (t & 7) as usize]) ^ (t >> 3)
    }

    /// Zero coding of row `R` and, where it becomes significant, its sign;
    /// the row's sample is `m`.
    #[inline(always)]
    fn zero_code<const R: u32>(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        f: &mut u32,
        i: usize,
        m: usize,
    ) {
        let ctx = self.zc[(*f >> (3 * R) & 0x1FF) as usize];
        if mq.decode(d, &mut cx[usize::from(ctx)]) != 0 {
            let neg = self.sign::<R>(mq, d, cx, *f, i);
            self.mags[m] = self.mag | neg << 31;
            self.set_significant::<R>(f, i, neg);
        }
    }

    /// Significance propagation of the column at word `i`, column `x` of
    /// stripe `s`, giving whether a sample became significant.
    #[inline(always)]
    fn significance(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        s: usize,
        i: usize,
        x: usize,
    ) -> bool {
        let was = self.words[i];
        let mut f = was;
        let m = 4 * s * self.w + x;
        self.significance_row::<0>(mq, d, cx, &mut f, i, m);
        self.significance_row::<1>(mq, d, cx, &mut f, i, m);
        self.significance_row::<2>(mq, d, cx, &mut f, i, m);
        self.significance_row::<3>(mq, d, cx, &mut f, i, m);
        self.words[i] = f;
        (f ^ was) & SIG_ANY != 0
    }

    /// Significance propagation of row `R`, the column's top sample being
    /// `m`.
    #[inline(always)]
    fn significance_row<const R: u32>(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        f: &mut u32,
        i: usize,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == 0 && *f >> (3 * R) & NEIGHBOURS != 0 {
            let m = m + R as usize * self.w;
            self.zero_code::<R>(mq, d, cx, f, i, m);
            *f |= visited(R);
        }
    }

    /// Significance propagation of raw bits in the column at word `i`, column
    /// `x` of stripe `s`, giving whether a sample became significant.
    #[inline(always)]
    fn significance_raw(&mut self, bits: &mut Raw<'_>, s: usize, i: usize, x: usize) -> bool {
        let was = self.words[i];
        let mut f = was;
        let m = 4 * s * self.w + x;
        self.significance_raw_row::<0>(bits, &mut f, i, m);
        self.significance_raw_row::<1>(bits, &mut f, i, m);
        self.significance_raw_row::<2>(bits, &mut f, i, m);
        self.significance_raw_row::<3>(bits, &mut f, i, m);
        self.words[i] = f;
        (f ^ was) & SIG_ANY != 0
    }

    /// Significance propagation of raw bits in row `R`, the column's top
    /// sample being `m`: a bit for whether it becomes significant, and one
    /// for its sign where it does.
    #[inline(always)]
    fn significance_raw_row<const R: u32>(
        &mut self,
        bits: &mut Raw<'_>,
        f: &mut u32,
        i: usize,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == 0 && *f >> (3 * R) & NEIGHBOURS != 0 {
            if bits.bit() != 0 {
                let neg = bits.bit();
                self.mags[m + R as usize * self.w] = self.mag | neg << 31;
                self.set_significant::<R>(f, i, neg);
            }
            *f |= visited(R);
        }
    }

    /// Magnitude refinement of raw bits in the column at word `i`, column `x`
    /// of stripe `s`, in plane `plane`.
    #[inline(always)]
    fn refinement_raw(&mut self, bits: &mut Raw<'_>, plane: u32, s: usize, i: usize, x: usize) {
        let mut f = self.words[i];
        let m = 4 * s * self.w + x;
        self.refinement_raw_row::<0>(bits, plane, &mut f, m);
        self.refinement_raw_row::<1>(bits, plane, &mut f, m);
        self.refinement_raw_row::<2>(bits, plane, &mut f, m);
        self.refinement_raw_row::<3>(bits, plane, &mut f, m);
        self.words[i] = f;
    }

    /// Magnitude refinement of a raw bit in row `R`, the column's top sample
    /// being `m`.
    #[inline(always)]
    fn refinement_raw_row<const R: u32>(
        &mut self,
        bits: &mut Raw<'_>,
        plane: u32,
        f: &mut u32,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == sig(R) {
            let bit = bits.bit();
            let m = m + R as usize * self.w;
            self.mags[m] = self.mags[m].wrapping_add(bit << (plane + 1)) - (1 << plane);
            *f |= refined(R);
        }
    }

    /// Magnitude refinement of the column at word `i`, column `x` of stripe
    /// `s`, in plane `plane`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn refinement(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        plane: u32,
        s: usize,
        i: usize,
        x: usize,
    ) {
        let mut f = self.words[i];
        let m = 4 * s * self.w + x;
        self.refinement_row::<0>(mq, d, cx, plane, &mut f, m);
        self.refinement_row::<1>(mq, d, cx, plane, &mut f, m);
        self.refinement_row::<2>(mq, d, cx, plane, &mut f, m);
        self.refinement_row::<3>(mq, d, cx, plane, &mut f, m);
        self.words[i] = f;
    }

    /// Magnitude refinement of row `R`, the column's top sample being `m`.
    #[inline(always)]
    fn refinement_row<const R: u32>(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        plane: u32,
        f: &mut u32,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == sig(R) {
            let ctx = if *f & refined(R) != 0 {
                16
            } else if *f >> (3 * R) & NEIGHBOURS != 0 {
                15
            } else {
                14
            };
            let bit = mq.decode(d, &mut cx[ctx]);
            let m = m + R as usize * self.w;
            self.mags[m] = self.mags[m].wrapping_add(bit << (plane + 1)) - (1 << plane);
            *f |= refined(R);
        }
    }

    /// Cleanup of the column at word `i`, column `x` of stripe `s`.
    #[inline(always)]
    fn cleanup(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        s: usize,
        i: usize,
        x: usize,
    ) {
        let mut f = self.words[i];
        let m = 4 * s * self.w + x;
        if f == 0 {
            // Run-length mode: four rows with nothing significant around
            // them.
            if mq.decode(d, &mut cx[CTX_RUN]) == 0 {
                return;
            }
            let u = &mut cx[CTX_UNIFORM];
            let r = mq.decode(d, u) << 1;
            let r = r | mq.decode(d, u);
            // Every neighbour is insignificant: the first sign context, no
            // flip.
            let neg = mq.decode(d, &mut cx[CTX_SIGN]);
            self.mags[m + r as usize * self.w] = self.mag | neg << 31;
            match r {
                0 => self.set_significant::<0>(&mut f, i, neg),
                1 => self.set_significant::<1>(&mut f, i, neg),
                2 => self.set_significant::<2>(&mut f, i, neg),
                _ => self.set_significant::<3>(&mut f, i, neg),
            }
            // The rows after the first significant one are coded as in any
            // column.
            if r < 1 {
                self.cleanup_row::<1>(mq, d, cx, &mut f, i, m);
            }
            if r < 2 {
                self.cleanup_row::<2>(mq, d, cx, &mut f, i, m);
            }
            if r < 3 {
                self.cleanup_row::<3>(mq, d, cx, &mut f, i, m);
            }
        } else {
            self.cleanup_row::<0>(mq, d, cx, &mut f, i, m);
            self.cleanup_row::<1>(mq, d, cx, &mut f, i, m);
            self.cleanup_row::<2>(mq, d, cx, &mut f, i, m);
            self.cleanup_row::<3>(mq, d, cx, &mut f, i, m);
        }
        self.words[i] = f;
    }

    /// Cleanup of row `R`, the column's top sample being `m`.
    #[inline(always)]
    fn cleanup_row<const R: u32>(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        f: &mut u32,
        i: usize,
        m: usize,
    ) {
        if *f & (sig(R) | visited(R)) == 0 {
            let m = m + R as usize * self.w;
            self.zero_code::<R>(mq, d, cx, f, i, m);
        }
    }
}

#[cfg(test)]
mod tests;
