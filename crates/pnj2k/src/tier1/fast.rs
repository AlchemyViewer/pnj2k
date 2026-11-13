//! Specialised code-block decoder for blocks up to 64x64 samples and
//! [`MAX_PLANES`] bit-planes. Supports predictable termination and selective
//! arithmetic coding bypass, with no other style flags. Without bypass,
//! the block must have one codeword segment. Coefficients match the generic
//! decoder.
//!
//! One context word covers each stripe column's 3x6 neighbourhood. It
//! includes the stripe's four rows and one row above and below, with a
//! neighbouring column on either side. Row `r`'s nine-bit window starts at
//! bit `3r`. The word also holds six signs. Zero and sign contexts come
//! from lookup tables. Padding columns and stripes avoid coordinate checks.
//!
//! Which samples a pass codes comes from three maps, a bit for each sample:
//! the significant ones, those the plane's significance propagation coded,
//! and those refined before. A map word holds 16 columns of a stripe in
//! the order a pass visits their samples, from the top bit down: column
//! `x`'s row `r`, the word's sample `4x + r`, at bit `63 - (4x + r)`. The
//! samples a pass codes in those columns are the set bits of one word,
//! taken from the highest, with no test of the samples between.
//!
//! The order runs from the top bit so that the next sample is a count of
//! leading zeros. From the bottom it would be a count of trailing zeros,
//! and on some CPUs (a Zen 5 is one) `tzcnt` waits for whatever last wrote
//! the register it writes, as `lzcnt` does not: where the compiler gave
//! that count a register a decision had just written, a sample's lookups
//! could not start until the decision before it was made, and the pass ran
//! a tenth slower. Which register it gave turned on the code around, and
//! nothing in the source could say (see `docs/performance.md`).
//!
//! Significance propagation codes insignificant samples with a significant
//! neighbour, found by spreading the significant samples' bits to the eight
//! places around each. A sample made significant adds the ones it reaches
//! that the pass has yet to come to. Refinement codes the samples
//! significant before the plane. Cleanup codes the rest, a column at a
//! time and each row with a fixed shift, since a column it visits has most
//! of its rows to code.
//!
//! The MQ registers are local to each pass. The code register reads up to
//! six bytes ahead. Table lookups and arithmetic select the sub-interval,
//! exchange, renormalisation shift and next state without branching.
//! Refilling input still branches. In high-rate blocks, at least half the
//! decisions renormalise and symbols approach equal probability, making
//! the common-path shortcut hard to predict. See Taubman and Marcellin,
//! section 17.1.1.
//!
//! A context holds its state's Qe beside the state, so that a decision
//! starts from the context alone and the lookup of the states that may
//! follow runs beside it. Each choice a decision makes is marked as one no
//! branch predicts: the compiler otherwise makes branches of some of
//! them, and of different ones as the code around them changes.
//!
//! A decision in the context the one before it used would read what that
//! one has only just stored. Refinement, whose three contexts mostly
//! repeat, reads its next sample's context before it stores this one's,
//! and hands this one's on in a register where they are the same context.
//!
//! A cleanup pass takes a run of columns with nothing significant in or
//! around them together. Each codes one run-length decision, and while
//! those are certain to be the more probable symbol with no
//! renormalisation, each takes Qe from the registers and changes nothing
//! else, so as many as are certain take that many times Qe at once. In
//! low-rate blocks they are most of a cleanup pass's decisions.
//!
//! Passes compile for the decoder's selected instruction set, AVX2 at
//! most ([`super::passes_level`]). Vectors find a stripe's empty columns.
//! AVX2 also brings `lzcnt` and BMI2 shifts.
//!
//! With bypass, the first ten passes use MQ coding. From zero-based pass
//! index 10, each significance propagation and refinement pair forms a
//! raw segment, and each cleanup pass forms an MQ segment. The MQ decoder
//! restarts for each MQ segment but retains its contexts. Raw passes take
//! the same samples and read sign bits without prediction.
//! See T.800 D.6 and Table D.9.
//!
//! Magnitudes are stored doubled, with the half bit from the last decoded
//! plane and the sign in the top bit, as in the generic decoder. Only the
//! block's own area is cleared before decoding.

use std::hint::select_unpredictable;

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, mask32x16, u32x16};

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

/// The bit of a column's word holding the significance of its own sample
/// in row `r` of the stripe.
#[inline(always)]
pub(crate) const fn sig(r: u32) -> u32 {
    1 << window_shift(r as i32, 0)
}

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

/// [`SC`] indexed as a row's neighbours lie in its window, from bit 0: the
/// north neighbour's sign and significance, the west's, the east's and the
/// south's.
static SC_WINDOW: [u8; 256] = {
    // A neighbour's sign and significance at bit `at` of `i`, as the
    // significance and sign `SC` takes.
    const fn pair(i: usize, at: usize) -> usize {
        (i >> (at + 1) & 1) | (i >> at & 1) << 1
    }
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = SC[pair(i, 0) | pair(i, 6) << 2 | pair(i, 2) << 4 | pair(i, 4) << 6];
        i += 1;
    }
    t
};

/// Packed probability estimation table from T.800 Table C.2.
/// The index combines a probability state with its most probable symbol
/// in bit 0. Each entry stores Qe in bits 48 to 63, the next state after
/// an LPS in bits 8 to 15, and the next state after an MPS in bits 0 to 7.
/// Next states include any MPS switch. [`QE`] selects the Qe field.
///
/// All byte values are valid indices, avoiding a bounds check. Only the
/// 94 combinations of probability state and MPS are reachable.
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

/// A context as the passes hold it: its state, an index of [`TABLE`], in
/// the low byte, and that state's Qe beside it where [`QE`] has it.
///
/// A decision needs Qe before anything else, and the context's next state
/// only once it is made. With Qe held here the decision starts from the
/// context itself, and the lookup of what follows it ([`NEXT`]) runs beside
/// the decision, not ahead of it: a decision in the context the one before
/// it used waits on one lookup the less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cx(u64);

impl Cx {
    /// The context in state `state`.
    pub(crate) const fn of(state: u8) -> Self {
        Self(TABLE[state as usize] & QE | state as u64)
    }

    /// The context's state.
    pub(crate) const fn state(self) -> u8 {
        self.0 as u8
    }

    /// The state's Qe.
    pub(crate) const fn qe(self) -> u32 {
        (self.0 >> 48) as u32
    }

    /// The state's more probable symbol.
    pub(crate) const fn mps(self) -> u32 {
        self.0 as u32 & 1
    }

    /// The context a more probable symbol that renormalises leaves, and
    /// the one a less probable symbol leaves.
    #[inline(always)]
    pub(crate) fn next(self) -> &'static [Self; 2] {
        &NEXT[usize::from(self.state())]
    }
}

/// For each state, the context a more probable symbol that renormalises
/// leaves, and the one a less probable symbol leaves.
static NEXT: [[Cx; 2]; 256] = {
    let mut t = [[Cx(0); 2]; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = [Cx::of(TABLE[i] as u8), Cx::of((TABLE[i] >> 8) as u8)];
        i += 1;
    }
    t
};

/// The contexts as a block's first pass finds them ([`INITIAL`]).
pub(crate) const INITIAL_CX: [Cx; 19] = {
    let mut c = [Cx(0); 19];
    let mut i = 0;
    while i < 19 {
        c[i] = Cx::of(INITIAL[i]);
        i += 1;
    }
    c
};

/// MQ registers for T.800 C.3. The top 16 bits of a 64-bit word hold `C`.
/// Up to 47 read-ahead bits follow, with a 1-bit sentinel below them.
/// `A` uses the same scale. The sentinel position tracks the read-ahead
/// count without a separate register. Fewer than 16 bits remain when the
/// low 32 bits are zero. Each pass keeps these registers in local variables.
#[derive(Clone, Copy)]
struct Reg {
    a: u64,
    c: u64,
}

impl Reg {
    /// Takes up to `n` decisions in the context `cx` together, giving how
    /// many it took.
    ///
    /// It takes those certain to be the state's more probable symbol with
    /// no renormalisation. Such a decision takes the upper sub-interval,
    /// Qe from `A` and from `C` (DECODE, C.3.2), leaving the state as it is
    /// and shifting nothing in. The next decision is one where `C` is at
    /// least Qe before it and `A` at least 0x8000 after it; so the next `k`
    /// are, where `C` is at least `k` times Qe and `A` that much above
    /// 0x8000.
    #[inline(always)]
    fn skip(&mut self, cx: Cx, n: u32) -> u32 {
        let qe = (cx.0 >> 48) as u32;
        let above = ((self.a >> 48) as u32).saturating_sub(0x8000);
        let room = ((self.c >> 48) as u32).min(above);
        // No state has a Qe of 0; an index past the states takes nothing.
        let k = room.checked_div(qe).unwrap_or(0).min(n);
        let taken = u64::from(k * qe) << 48;
        self.a -= taken;
        self.c -= taken;
        k
    }

    /// Takes the run-length decisions of up to `run` empty columns
    /// together, the run-length context being `cx`, giving how many columns
    /// it took: none of a run of one, or where 1 is the context's more
    /// probable symbol.
    #[inline(always)]
    fn run(&mut self, cx: Cx, run: u32) -> usize {
        if run > 1 && cx.0 & 1 == 0 {
            self.skip(cx, run) as usize
        } else {
            0
        }
    }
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
        debug_assert!(
            data.ends_with(&[0xFF, 0xFF]),
            "a codeword segment of {} bytes without the 0xFF 0xFF that ends it",
            data.len()
        );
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
                // The stuff bit carries into the bits above it. Where the
                // register is at or past the interval those are all ones,
                // and the carry runs out of the register, as it does out
                // of the generic decoder's (`mq.rs`): the sum wraps.
                c = c.wrapping_add(u64::from(next) << (41 - bits));
                bits += 7;
            } else {
                c += u64::from(next) << (40 - bits);
                bits += 8;
            }
            self.pos += 1;
        }
        c | 1 << (47 - bits)
    }

    /// The bytes from the codeword's first that hold no marker: each byte
    /// read has been looked at with the one before it, and the one to read
    /// next has not, or is a marker's second.
    fn examined(&self) -> usize {
        self.pos - 1
    }

    /// Decodes one decision in the context `cx` (DECODE), without a branch
    /// on the symbol or on renormalisation: half or more of a high-rate
    /// block's decisions renormalise, and their outcome is close to a
    /// coin's toss.
    #[inline(always)]
    fn decode(&mut self, r: &mut Reg, cx: &mut Cx) -> u32 {
        let was = *cx;
        let qe = was.0 & QE;
        let next = &NEXT[usize::from(was.state())];
        let a = r.a - qe;
        // The lower sub-interval leaves C and takes Qe as the interval; the
        // upper takes Qe from C. Where the sub-interval taken is the smaller,
        // the symbols are exchanged.
        // Each choice below is marked as one no branch would predict, so
        // that the compiler makes it a conditional move: left to itself it
        // makes some of them branches, and which ones changes with the code
        // around and the target it compiles for.
        let lower = r.c < qe;
        let c = select_unpredictable(lower, r.c, r.c.wrapping_sub(qe));
        let a = select_unpredictable(lower, qe, a);
        let lps = lower == (r.a - qe >= qe);
        let n = a.leading_zeros();
        // Both of the contexts that may follow are read whatever the
        // decision, and one of the three chosen.
        let mps = select_unpredictable(n != 0, next[0], was);
        *cx = select_unpredictable(lps, next[1], mps);
        r.a = a << n;
        r.c = c << n;
        if r.c as u32 == 0 {
            r.c = self.refill(r.c);
        }
        (was.0 as u32 & 1) ^ u32::from(lps)
    }

    /// Decodes one decision in a context the caller holds, `was`, giving the
    /// decision and the context after it.
    #[inline(always)]
    fn decide(&mut self, r: &mut Reg, was: Cx) -> (u32, Cx) {
        let mut cx = was;
        let bit = self.decode(r, &mut cx);
        (bit, cx)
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
    pub(super) fn buffers_held(&self) -> u64 {
        ((self.mags.capacity() + self.words.capacity()) * 4) as u64
    }

    /// Makes room for `mags` magnitudes and `words` context words, letting
    /// a buffer with less go before taking the larger.
    pub(crate) fn reserve(&mut self, mags: usize, words: usize) -> Result<(), Error> {
        if self.mags.capacity() < mags {
            self.mags = Vec::new();
            self.mags.try_reserve_exact(mags)?;
        }
        if self.words.capacity() < words {
            self.words = Vec::new();
            self.words.try_reserve_exact(words)?;
        }
        Ok(())
    }

    /// Decodes `job`, whose samples are then read with [`row`](Self::row)
    /// or [`rows`](Self::rows).
    ///
    /// The passes are compiled once for each instruction set level and run
    /// at `level`, which gives them the vectors they find empty columns
    /// with and, at AVX2, the bit instructions that come with them
    /// (`lzcnt`, `tzcnt`, and BMI2's shifts that take any register).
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
        debug_assert!(
            width <= MAX_SIDE && height <= MAX_SIDE && planes <= MAX_PLANES,
            "a block of {width}x{height} and {planes} planes, which this decoder does not take"
        );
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
        // The rows of a last stripe that lie inside the block.
        let short = h % 4;
        if short != 0 {
            let row = stripes * stride + 1;
            self.words[row..row + w].fill(PARTIAL);
        }
        // Those rows in one column of a group, and in each.
        let rows = if short == 0 {
            0xF
        } else {
            0xF & !(0xF >> short)
        };
        let last = BOTTOM * rows;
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
            last,
            zc,
            mag: 0,
            sig: [0; MAP],
            coded: [0; MAP],
            refined: [0; MAP],
        };
        faults.marker =
            dispatch!(level, simd => b.passes(simd, data, segments, planes, max_passes, bypass));
        faults
    }

    /// The last block's row `y`: magnitudes at twice their value, with the
    /// half bit, and the sign in [`NEG`].
    pub(crate) fn row(&self, y: usize) -> &[u32] {
        let w = self.width;
        &self.mags[y * w..(y + 1) * w]
    }

    /// The last block's rows, one after another, each as
    /// [`row`](Self::row) gives it.
    pub(crate) fn rows(&self) -> &[u32] {
        &self.mags[..self.width * self.height]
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

/// Columns a pass takes together: a bit for each of their samples in one
/// word of a map, in the order a pass visits them from the top bit down.
/// Column `x`'s row `r` is the word's sample `4x + r`.
pub(crate) const GROUP: usize = 16;

/// A stripe's groups in a map, with one of padding before and after.
pub(crate) const PITCH: usize = MAX_SIDE as usize / GROUP + 2;

/// A map's words: the stripes of the tallest block, with one of padding
/// above and below.
pub(crate) const MAP: usize = (MAX_SIDE as usize / 4 + 2) * PITCH;

/// A group's first sample in a word of a map.
const FIRST: u64 = 1 << 63;

/// A group's first column in a word of a map.
const COLUMN: u64 = 0xF << 60;

/// The first row of each column of a group, and the last.
const TOP: u64 = 0x8888_8888_8888_8888;
const BOTTOM: u64 = 0x1111_1111_1111_1111;

/// The bit of a group's sample `p` in a word of a map.
#[inline(always)]
pub(crate) const fn sample(p: u32) -> u64 {
    FIRST >> p
}

/// Marks the words of a last stripe of fewer than four rows, none of whose
/// columns is then empty: such a column is never coded in run-length mode.
const PARTIAL: u32 = 1 << 31;

/// The samples a sample of row `r` of a group's first column gives a
/// significant neighbour by becoming significant, of those the pass has yet
/// to reach in its group: the one below it, and the next column's beside
/// it. Shifted right by four for each column, they are those of a sample of
/// that column, the next column's falling off the word after the last.
pub(crate) const GAINS: [u64; 4] = [0x4C << 56, 0x2E << 56, 0x17 << 56, 0x03 << 56];

/// The map word of the group from column `x0` of stripe `s`.
#[inline(always)]
pub(crate) const fn group(s: usize, x0: usize) -> usize {
    (s + 1) * PITCH + x0 / GROUP + 1
}

/// The samples of the group at word `k` of the map of significant samples
/// `sig` that are significant or have a significant sample above or below
/// them, the stripes above and below included.
#[inline(always)]
fn upright(sig: &[u64; MAP], k: usize) -> u64 {
    let own = sig[k];
    // A sample tells the one after it in its column and the one before it,
    // and a stripe's last row tells the first row of the stripe below, as
    // its first row tells the last of the stripe above.
    own | (own >> 1 & !TOP)
        | (own << 1 & !BOTTOM)
        | (sig[k - PITCH] << 3 & TOP)
        | (sig[k + PITCH] >> 3 & BOTTOM)
}

/// The samples of the group at word `k` of the map of significant samples
/// `sig` that are significant or have a significant sample among the eight
/// around them.
#[inline(always)]
pub(crate) fn around(sig: &[u64; MAP], k: usize) -> u64 {
    let own = upright(sig, k);
    // The last column of the group before, and the first of the group
    // after.
    let west = upright(sig, k - 1) << 60;
    let east = upright(sig, k + 1) >> 60;
    own | (own >> 4 | west) | (own << 4 | east)
}

/// The entry of [`SC`] for row `r` of a column whose word is `f`, the
/// columns on either side having `west` and `east`: its sign context and
/// the predicted sign's flip.
#[inline(always)]
pub(crate) fn sign_entry(f: u32, west: u32, east: u32, r: u32) -> u32 {
    // The row's window from bit 0, whose odd bits are the north, west, east
    // and south neighbours' significance, and the signs of the rows above,
    // at and below it from bit 0.
    let g = f >> (3 * r);
    let h = f >> sign_shift(r as i32 - 1);
    let own = sign_shift(r as i32);
    let index =
        (g & 0xAA) | (h & 1) | (west >> own & 1) << 2 | (east >> own & 1) << 4 | (h & 4) << 4;
    u32::from(SC_WINDOW[index as usize])
}

/// Which of 16 columns' words are empty: nothing significant in the column
/// or around it, and the stripe whole, so that cleanup codes the column in
/// run-length mode.
#[inline(always)]
pub(crate) fn empties<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    v.simd_eq(u32x16::splat(simd, 0))
}

/// One block's state while its passes are decoded.
struct Block<'b> {
    words: &'b mut [u32],
    mags: &'b mut [u32],
    w: usize,
    stride: usize,
    stripes: usize,
    /// The rows of a last stripe that lie inside the block, in each column
    /// of a group.
    last: u64,
    zc: &'static [u8; 512],
    /// The magnitude a sample becoming significant in this plane takes.
    mag: u32,
    /// The significant samples.
    sig: [u64; MAP],
    /// The samples the plane's significance propagation coded.
    coded: [u64; MAP],
    /// The samples a refinement pass has coded.
    refined: [u64; MAP],
}

/// What decides a significance propagation pass's samples: the arithmetic
/// decoder, in the context each is given, or raw bits, which take no
/// context.
trait Decisions {
    /// Whether a sample becomes significant, its zero coding context `ctx`.
    fn significant(&mut self, ctx: u8) -> u32;
    /// A sample's sign, from its entry `t` of [`SC`].
    fn negative(&mut self, t: u32) -> u32;
}

/// The arithmetic decoder with its registers, which the pass keeps in
/// locals, and the contexts' states.
struct Arithmetic<'a, 'd> {
    mq: &'a mut Mq<'d>,
    d: &'a mut Reg,
    cx: &'a mut [Cx; 19],
}

impl Decisions for Arithmetic<'_, '_> {
    #[inline(always)]
    fn significant(&mut self, ctx: u8) -> u32 {
        self.mq.decode(self.d, &mut self.cx[usize::from(ctx)])
    }

    #[inline(always)]
    fn negative(&mut self, t: u32) -> u32 {
        self.mq
            .decode(self.d, &mut self.cx[CTX_SIGN + (t & 7) as usize])
            ^ (t >> 3)
    }
}

impl Decisions for Raw<'_> {
    #[inline(always)]
    fn significant(&mut self, _: u8) -> u32 {
        self.bit()
    }

    /// A raw sign is the bit itself, with no prediction.
    #[inline(always)]
    fn negative(&mut self, _: u32) -> u32 {
        self.bit()
    }
}

impl Block<'_> {
    /// Decodes the passes of `segments` in `data`, the first at plane
    /// `planes - 1`, giving whether a segment it began holds a marker. As
    /// the generic decoder does, it stops at pass `limit`, and at a pass
    /// its segment's coder does not code, a segment's first pass saying
    /// whether it is raw; and each segment begun is searched for a marker.
    ///
    /// The arithmetic decoder has looked at every byte it read with the
    /// byte before it, and reads none past a marker ([`Mq::refill`]), so
    /// the search of its segment starts at the last byte it read: a few
    /// bytes, where the passes took the segment to its end.
    #[inline(always)]
    fn passes<S: Simd>(
        &mut self,
        simd: S,
        data: &[u8],
        segments: &[Segment],
        planes: u32,
        limit: u32,
        bypass: bool,
    ) -> bool {
        let raw = |k: u32| bypass && k >= 10 && !k.is_multiple_of(3);
        let mut cx = INITIAL_CX;
        let mut k = 0u32;
        let mut marker = false;
        for seg in segments {
            let bytes = &data[seg.start..seg.end];
            // The segment's own bytes: the 0xFF 0xFF after them are no
            // marker of its.
            let own = &bytes[..bytes.len() - 2];
            let end = k.saturating_add(seg.passes);
            let mut stopped = false;
            if raw(k) {
                let mut bits = Raw::new(bytes);
                while k < end {
                    if k >= limit || !raw(k) {
                        stopped = true;
                        break;
                    }
                    self.raw_pass(k, planes, &mut bits);
                    k += 1;
                }
                marker |= holds_marker(own);
            } else {
                let (mut mq, mut d) = Mq::new(bytes);
                while k < end {
                    if k >= limit || raw(k) {
                        stopped = true;
                        break;
                    }
                    self.pass(simd, k, planes, &mut mq, &mut d, &mut cx);
                    k += 1;
                }
                let unread = holds_marker(&own[mq.examined().min(own.len())..]);
                debug_assert_eq!(
                    unread,
                    holds_marker(own),
                    "a marker before byte {} of a segment the arithmetic decoder read",
                    mq.examined()
                );
                marker |= unread;
            }
            if stopped {
                break;
            }
        }
        marker
    }

    /// Decodes pass `k` of a block of `planes` bit-planes, a significance
    /// propagation or refinement pass of raw bits.
    #[inline(always)]
    fn raw_pass(&mut self, k: u32, planes: u32, bits: &mut Raw<'_>) {
        let (kind, plane) = pass(k, planes);
        match kind {
            Kind::Significance => {
                self.mag = 3 << plane;
                for s in 0..self.stripes {
                    for x in (0..self.w).step_by(GROUP) {
                        self.significance(bits, s, x);
                    }
                }
            }
            Kind::Refinement => {
                for s in 0..self.stripes {
                    for x in (0..self.w).step_by(GROUP) {
                        self.raw_refinement(bits, plane, s, x);
                    }
                }
            }
            // A cleanup pass is always arithmetic coded.
            Kind::Cleanup => debug_assert!(false, "pass {k} is a cleanup"),
        }
    }

    /// Decodes pass `k` of a block of `planes` bit-planes, a stripe after
    /// another and each 16 columns at a time.
    ///
    /// Each kind of pass is a function of its own, compiled for the
    /// instruction set: the optimiser keeps a loop's registers better in a
    /// function that holds one kind than in one that holds all three.
    #[inline(always)]
    fn pass<S: Simd>(
        &mut self,
        simd: S,
        k: u32,
        planes: u32,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        let (kind, plane) = pass(k, planes);
        match kind {
            Kind::Significance => {
                self.mag = 3 << plane;
                self.significance_pass(simd, mq, reg, cx);
            }
            Kind::Refinement => self.refinement_pass(simd, plane, mq, reg, cx),
            Kind::Cleanup => {
                self.mag = 3 << plane;
                self.cleanup_pass(simd, mq, reg, cx);
            }
        }
    }

    /// A significance propagation pass of the arithmetic decoder.
    #[inline(never)]
    fn significance_pass<S: Simd>(
        &mut self,
        simd: S,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let mut d = *reg;
                let mut by = Arithmetic { mq, d: &mut d, cx };
                for s in 0..self.stripes {
                    for x in (0..self.w).step_by(GROUP) {
                        self.significance(&mut by, s, x);
                    }
                }
                *reg = d;
            },
        );
    }

    /// A magnitude refinement pass of the arithmetic decoder, in plane
    /// `plane`.
    #[inline(never)]
    fn refinement_pass<S: Simd>(
        &mut self,
        simd: S,
        plane: u32,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let mut d = *reg;
                for s in 0..self.stripes {
                    for x in (0..self.w).step_by(GROUP) {
                        self.refinement(mq, &mut d, cx, plane, s, x);
                    }
                }
                *reg = d;
            },
        );
    }

    /// A cleanup pass.
    #[inline(never)]
    fn cleanup_pass<S: Simd>(
        &mut self,
        simd: S,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        simd.vectorize(
            #[inline(always)]
            || {
                let mut d = *reg;
                // The block's columns.
                let all = u64::MAX >> (64 - self.w);
                for s in 0..self.stripes {
                    // The columns empty as the stripe starts. Decoding a
                    // column changes, of the columns after it in its
                    // stripe, only the next, so a run of them ahead of the
                    // column being decoded is as it was.
                    let empty = self.empty(simd, s) & all;
                    // The first column no run has taken: a run from the
                    // stripe's first column is taken before any group is
                    // looked at, and a group it took whole is passed by.
                    let mut from = d.run(cx[CTX_RUN], empty.trailing_ones());
                    for x in (0..self.w).step_by(GROUP) {
                        if from < x + GROUP {
                            from = self.cleanup(mq, &mut d, cx, s, x, empty, from);
                        }
                    }
                }
                *reg = d;
            },
        );
    }

    /// The columns of stripe `s` whose words are empty, from its words 16
    /// at a time: a bit each from the bottom bit up, as a vector's mask has
    /// them and not as a map has its samples. Bits past the block's width
    /// are meaningless.
    ///
    /// A run of them is counted from the bottom, by the count of trailing
    /// zeros the maps are kept clear of (see the module's documentation).
    /// Here it costs nothing to wait: the length of a run goes only into a
    /// decision, which waits for the registers the decision before it
    /// leaves.
    #[inline(always)]
    fn empty<S: Simd>(&self, simd: S, s: usize) -> u64 {
        let row = (s + 1) * self.stride + 1;
        let mut found = 0;
        for x in (0..self.w).step_by(GROUP) {
            let v = u32x16::from_slice(simd, &self.words[row + x..row + x + GROUP]);
            found |= empties(simd, v).to_bitmask() << x;
        }
        found
    }

    /// The samples inside the block of the group from column `x0` of stripe
    /// `s`.
    #[inline(always)]
    fn inside(&self, s: usize, x0: usize) -> u64 {
        let columns = u64::MAX << (64 - 4 * (self.w - x0).min(GROUP));
        if s + 1 == self.stripes {
            columns & self.last
        } else {
            columns
        }
    }

    /// Marks row `r` of the column at word `i` significant with sign `neg`,
    /// telling the neighbouring columns and stripes; the column's own word
    /// is `f`, held by the caller. There is no branch on the row: a row
    /// inside the stripe gives the stripe below nothing new.
    #[inline(always)]
    fn set_significant(&mut self, f: &mut u32, i: usize, r: u32, neg: u32) {
        let row = r as i32;
        *f |= sig(r) | neg << sign_shift(row);
        // The sample is the east neighbour of the column before and the
        // west neighbour of the column after.
        self.words[i - 1] |= 1 << window_shift(row, 1);
        self.words[i + 1] |= 1 << window_shift(row, -1);
        // A first row is the row below the stripe above; a last row, the
        // row above the stripe below.
        let edge = u32::from(r == 0 || r == 3);
        let first = r == 0;
        let j = select_unpredictable(first, i - self.stride, i + self.stride);
        let low = select_unpredictable(first, window_shift(4, -1), window_shift(-1, -1));
        let sign = select_unpredictable(first, sign_shift(4), sign_shift(-1));
        let far = &mut self.words[j - 1..j + 2];
        far[0] |= edge << (low + 2);
        far[1] |= edge << (low + 1) | (neg & edge) << sign;
        far[2] |= edge << low;
    }

    /// The entry of [`SC`] for row `r` of the column at word `i`, whose
    /// word is `f`.
    #[inline(always)]
    fn sign(&self, f: u32, i: usize, r: u32) -> u32 {
        sign_entry(f, self.words[i - 1], self.words[i + 1], r)
    }

    /// Significance propagation of the 16 columns from `x0` of stripe `s`.
    ///
    /// The samples to code, insignificant ones with a significant
    /// neighbour, are found together from the map, and taken one after
    /// another with no test of the samples between. One made significant
    /// adds those it gives a significant neighbour that the pass has yet to
    /// reach in the group; the groups and stripes after it find theirs once
    /// it is in the map.
    #[inline(always)]
    fn significance(&mut self, by: &mut impl Decisions, s: usize, x0: usize) {
        let k = group(s, x0);
        let base = (s + 1) * self.stride + 1 + x0;
        let top = 4 * s * self.w + x0;
        let sig = self.sig[k];
        let free = !sig & self.inside(s, x0);
        let mut rest = around(&self.sig, k) & free;
        let mut coded = rest;
        let mut new = 0;
        while rest != 0 {
            let p = rest.leading_zeros();
            rest &= !sample(p);
            let (x, r) = ((p >> 2) as usize, p & 3);
            let i = base + x;
            let mut f = self.words[i];
            let ctx = self.zc[(f >> (3 * r) & 0x1FF) as usize];
            if by.significant(ctx) != 0 {
                let neg = by.negative(self.sign(f, i, r));
                self.mags[top + x + r as usize * self.w] = self.mag | neg << 31;
                self.set_significant(&mut f, i, r, neg);
                self.words[i] = f;
                new |= sample(p);
                // A sample ahead of the pass is as free as it was when the
                // group began.
                let gained = GAINS[r as usize] >> (p & !3) & free;
                rest |= gained;
                coded |= gained;
            }
        }
        self.sig[k] = sig | new;
        self.coded[k] = coded;
    }

    /// Magnitude refinement of the 16 columns from `x0` of stripe `s`, in
    /// plane `plane`: the samples significant before the plane, found
    /// together from the maps and taken one after another.
    ///
    /// A sample's context is read before the decision ahead of it stores
    /// its own, and where the two are one context the decision hands it
    /// on: most refinements are in the context the one before them used,
    /// and would otherwise wait to read what that one has just stored.
    #[inline(always)]
    fn refinement(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        plane: u32,
        s: usize,
        x0: usize,
    ) {
        let k = group(s, x0);
        let base = (s + 1) * self.stride + 1 + x0;
        let top = 4 * s * self.w + x0;
        let mut rest = self.sig[k] & !self.coded[k];
        let again = self.refined[k];
        self.refined[k] = again | rest;
        if rest == 0 {
            return;
        }
        let words = &*self.words;
        // The refinement context of the group's sample `p`: 14 for a first
        // refinement with no significant neighbour, 15 with one, and 16 for
        // a later refinement.
        let context = |p: u32| {
            let f = words[base + (p >> 2) as usize];
            let first = 14 + usize::from(f >> (3 * (p & 3)) & NEIGHBOURS != 0);
            if again & sample(p) != 0 { 16 } else { first }
        };
        let mut p = rest.leading_zeros();
        rest &= !sample(p);
        let mut ctx = context(p);
        let mut was = cx[ctx];
        loop {
            // The sample after this one, 64 where this is the last: the
            // group's first is then read in its place, and not used.
            let after = rest.leading_zeros();
            let read = after & 63;
            rest &= !sample(read);
            let next = context(read);
            let stored = cx[next];
            let (bit, now) = mq.decide(d, was);
            cx[ctx] = now;
            let m = top + (p >> 2) as usize + (p & 3) as usize * self.w;
            self.mags[m] = self.mags[m].wrapping_add(bit << (plane + 1)) - (1 << plane);
            if after == u64::BITS {
                break;
            }
            was = select_unpredictable(next == ctx, now, stored);
            p = after;
            ctx = next;
        }
    }

    /// [`refinement`](Self::refinement) from raw bits, which take no
    /// context.
    #[inline(always)]
    fn raw_refinement(&mut self, bits: &mut Raw<'_>, plane: u32, s: usize, x0: usize) {
        let k = group(s, x0);
        let top = 4 * s * self.w + x0;
        let mut rest = self.sig[k] & !self.coded[k];
        self.refined[k] |= rest;
        while rest != 0 {
            let p = rest.leading_zeros();
            rest &= !sample(p);
            let m = top + (p >> 2) as usize + (p & 3) as usize * self.w;
            self.mags[m] = self.mags[m].wrapping_add(bits.bit() << (plane + 1)) - (1 << plane);
        }
    }

    /// Cleanup of the 16 columns from `x0` of stripe `s`: the samples
    /// neither significant nor coded by the plane's significance
    /// propagation, found together from the maps and taken a column at a
    /// time.
    ///
    /// A column whose word is empty as the pass reaches it is coded in
    /// run-length mode. `empty` has the stripe's columns that were empty as
    /// it started, and `from` the first column no run has taken, which the
    /// pass gives back as it leaves the group.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the pass's registers, which the caller keeps in locals for the optimiser"
    )]
    fn cleanup(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        s: usize,
        x0: usize,
        empty: u64,
        mut from: usize,
    ) -> usize {
        let k = group(s, x0);
        let base = (s + 1) * self.stride + 1 + x0;
        let top = 4 * s * self.w + x0;
        let mut rest = !(self.sig[k] | self.coded[k]) & self.inside(s, x0);
        if from > x0 {
            rest &= u64::MAX.checked_shr(4 * (from - x0) as u32).unwrap_or(0);
        }
        // The samples made significant.
        let mut new = 0;
        while rest != 0 {
            // The column's first row.
            let p = rest.leading_zeros() & !3;
            let x = (p >> 2) as usize;
            let i = base + x;
            let m = top + x;
            let mut f = self.words[i];
            if f == 0 {
                // Run-length mode: four rows with nothing significant
                // around them. Where 0 is the more probable symbol, as many
                // of the decisions of this column and the run after it as
                // are certain to be it are taken together: no sample of
                // those columns is significant, and nothing but the
                // registers changes.
                let n = d.run(cx[CTX_RUN], (empty >> (x0 + x)).trailing_ones());
                if n != 0 {
                    from = x0 + x + n;
                    rest &= u64::MAX.checked_shr(p + 4 * n as u32).unwrap_or(0);
                    continue;
                }
                rest &= !(COLUMN >> p);
                if mq.decode(d, &mut cx[CTX_RUN]) == 0 {
                    continue;
                }
                let u = &mut cx[CTX_UNIFORM];
                let r = mq.decode(d, u) << 1;
                let r = r | mq.decode(d, u);
                // Every neighbour is insignificant: the first sign context,
                // no flip.
                let neg = mq.decode(d, &mut cx[CTX_SIGN]);
                self.mags[m + r as usize * self.w] = self.mag | neg << 31;
                self.set_significant(&mut f, i, r, neg);
                new |= sample(p + r);
                // The rows after the first significant one are coded as in
                // any column.
                if r < 1 {
                    new |= self.zero_code::<1>(mq, d, cx, &mut f, i, m) >> p;
                }
                if r < 2 {
                    new |= self.zero_code::<2>(mq, d, cx, &mut f, i, m) >> p;
                }
                if r < 3 {
                    new |= self.zero_code::<3>(mq, d, cx, &mut f, i, m) >> p;
                }
            } else {
                // The column's rows to code, as a group's first column.
                let rows = rest << p;
                rest &= !(COLUMN >> p);
                if rows & sample(0) != 0 {
                    new |= self.zero_code::<0>(mq, d, cx, &mut f, i, m) >> p;
                }
                if rows & sample(1) != 0 {
                    new |= self.zero_code::<1>(mq, d, cx, &mut f, i, m) >> p;
                }
                if rows & sample(2) != 0 {
                    new |= self.zero_code::<2>(mq, d, cx, &mut f, i, m) >> p;
                }
                if rows & sample(3) != 0 {
                    new |= self.zero_code::<3>(mq, d, cx, &mut f, i, m) >> p;
                }
            }
            self.words[i] = f;
        }
        self.sig[k] |= new;
        from
    }

    /// Zero coding of row `R` of the column at word `i`, whose word is `f`
    /// and whose top sample is `m`, and where it becomes significant, its
    /// sign: gives the row's bit of a group's first column where it does.
    #[inline(always)]
    fn zero_code<const R: u32>(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        f: &mut u32,
        i: usize,
        m: usize,
    ) -> u64 {
        let ctx = self.zc[(*f >> (3 * R) & 0x1FF) as usize];
        if mq.decode(d, &mut cx[usize::from(ctx)]) == 0 {
            return 0;
        }
        let t = self.sign(*f, i, R);
        let neg = mq.decode(d, &mut cx[CTX_SIGN + (t & 7) as usize]) ^ (t >> 3);
        self.mags[m + R as usize * self.w] = self.mag | neg << 31;
        self.set_significant(f, i, R, neg);
        sample(R)
    }
}

#[cfg(test)]
mod tests;
