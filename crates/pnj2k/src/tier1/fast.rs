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
//! A block of at most [`NARROW`] columns and more than one stripe, other
//! than those the column passes take (below), lays its stripes one after
//! another in a word ([`Narrow`]), in the same order: a stripe a word, a
//! pass of a block eight columns wide would look at a word for every 32
//! samples. Its refinement passes take a word at a time unless they have
//! many samples, the list costing more than a few.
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
//! of its rows to code. It holds a column's word and the words either side
//! in registers while it codes the column ([`Column`]), and takes the
//! column's zero coding contexts from a copy of its word without the signs
//! decoded in it, so that no row's context waits on the sign before it.
//!
//! Where significance spreads through a block, as it does in a dense
//! block's first planes, most samples a significance propagation pass codes
//! become significant, each adding the next to code, and the pass then
//! takes a column at a time as cleanup does, each row with a fixed shift.
//! Elsewhere it finds each sample to code and takes its row as a variable:
//! where the decisions are uncertain, so are the rows they leave to code.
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
//! The samples a refinement pass takes, and the context of each, do not
//! depend on its decisions. Where the instruction set closes the chosen
//! lanes of a vector up, by a compress (AVX-512) or by a shuffle from a
//! table (SSE4.2, AVX2, NEON), the pass first lists them: for a group of
//! 64 samples the place and the context of every one are made in vectors
//! from the maps, and those the pass takes are kept, closed up, with no
//! branch on any sample. Its decisions then run over the list in one loop
//! that holds the decision, its context and its sample and nothing else,
//! where a pass taken a group at a time finds each sample, and mispredicts
//! as each group's samples run out. Elsewhere the pass takes a group at a
//! time, as it does where a block of one group has a few samples to take
//! ([`FEW`]), too few to pay for the list.
//!
//! Where the list's entries mostly take one context, as a dense block's do
//! once refined and its first refinements do where each sample has a
//! significant one around it, they are decoded a run of one context at a
//! time: the run's decisions hand their context on in a register, with no
//! context read or stored between them. Where the context changes often
//! the end of each run would mispredict, and the one loop is kept.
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
//! AVX2 also brings `lzcnt` and BMI2 shifts. A refinement pass's list
//! alone is made at the machine's own level where that is AVX-512, whose
//! compress it is made with.
//!
//! With bypass, the first ten passes use MQ coding. From zero-based pass
//! index 10, each significance propagation and refinement pair forms a
//! raw segment, and each cleanup pass forms an MQ segment. The MQ decoder
//! restarts for each MQ segment but retains its contexts. Raw passes take
//! the same samples and read sign bits without prediction.
//! See T.800 D.6 and Table D.9.
//!
//! A block of one sample, of which a small texture's lowest resolutions
//! have many, is decoded with no maps or context words at all ([`lone`]):
//! with no neighbour in the block, each of its decisions has a context
//! known before it.
//!
//! A block of one, two or four columns without bypass, of which the high
//! resolutions of a narrow texture have many, is decoded with a word for
//! each of its columns ([`column`](mod@column)): a group of 16 columns,
//! with its maps and its stripes' context words set up and worked through
//! each pass, costs more than such a block's few decisions.
//!
//! Magnitudes are stored doubled, with the half bit from the last decoded
//! plane and the sign in the top bit, as in the generic decoder. Only the
//! block's own area is cleared before decoding.

mod column;

use std::cell::Cell;
use std::hint::select_unpredictable;
use std::num::NonZeroU64;

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, mask32x16, u8x16, u8x32, u16x8, u16x16, u32x16, u64x4};

use super::mq::Raw;
use super::{
    CTX_MAG, CTX_RUN, CTX_SIGN, CTX_UNIFORM, Faults, Kind, ZERO_CODING, grow, holds_marker, mixed,
    pass, passes_level, raw_pass,
};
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

/// A zero coding context, one of the first nine of the decoder's.
///
/// The passes take a sample's context from [`ZERO`] and a context's state
/// by it. Read as a byte, it could be any of 256, and every decision would
/// first check that it lies among the 19 states; read as this type, the
/// compiler knows it is under nine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Zero {
    C0,
    C1,
    C2,
    C3,
    C4,
    C5,
    C6,
    C7,
    C8,
}

impl Zero {
    /// The context's index among the decoder's.
    #[inline(always)]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

/// [`ZC`] as [`Zero`] contexts.
pub(crate) static ZERO: [[Zero; 512]; 3] = {
    const ALL: [Zero; 9] = [
        Zero::C0,
        Zero::C1,
        Zero::C2,
        Zero::C3,
        Zero::C4,
        Zero::C5,
        Zero::C6,
        Zero::C7,
        Zero::C8,
    ];
    let mut t = [[Zero::C0; 512]; 3];
    let mut o = 0;
    while o < 3 {
        let mut i = 0;
        while i < 512 {
            t[o][i] = ALL[ZC[o][i] as usize];
            i += 1;
        }
        o += 1;
    }
    t
};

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
    /// The bytes of 1 bits fed since.
    fed: u32,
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
            fed: 0,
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
                self.fed += 1;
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

    /// Whether every bit the decisions so far can have read is one of the
    /// codeword's own, before the 0xFF 0xFF that ends it, with the
    /// registers at `r`: none of the 1 bits fed past it, the first 0xFF
    /// where it was read as a byte and those after the marker the two
    /// make, has been shifted into `C`. The bits fed are the last read, so
    /// they lie among the bits `r` reads ahead, below its sentinel, or
    /// some are in `C`. A decision reads `C` alone, so that every decision
    /// before is one the codeword decides, whatever follows it.
    ///
    /// The generic decoder asks the same of its code register
    /// ([`super::mq::Mq::exact`]), and as both shift the same bits into
    /// `C` at the same decisions, the two agree pass for pass.
    fn exact(&self, r: &Reg) -> bool {
        let own = self.data.len() - 2;
        let fed = 8 * (self.pos.saturating_sub(own) as i64 + i64::from(self.fed));
        fed == 0 || fed <= 47 - i64::from(r.c.trailing_zeros())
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
    /// The block's first pass, counted from its first, that the end of
    /// the data may have cut short, or `u32::MAX` where none: from it, the
    /// segment's bytes are those the data holds of its last contribution
    /// ([`crate::tile::Contribution::cut`]), and each pass is kept only
    /// where every bit its decisions read is one of them ([`Mq::exact`]).
    /// The first that may have read past them is undone, and ends the
    /// block's decode.
    pub(crate) watch: u32,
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
    /// The samples of a refinement pass ([`Block::listed`]).
    list: Vec<u16>,
    /// The magnitudes and signs before a watched pass ([`Segment::watch`]),
    /// which put back undo it.
    back: Vec<u32>,
    width: usize,
    height: usize,
}

/// The context words a block of `w` by `h` samples takes: its stripes and
/// one of padding above and below, each a padding column either side, and
/// room past the last to read a stripe's words 16 at a time.
pub(crate) fn words(w: usize, h: usize) -> usize {
    (h.div_ceil(4) + 2) * (w + 2) + 64
}

/// The quads of two by two samples a block of `w` by `h` samples has, a
/// word for each of which an HT code-block takes ([`Fast::lend`]).
pub(crate) fn quads(w: usize, h: usize) -> usize {
    w.div_ceil(2) * h.div_ceil(2)
}

/// The entries of a refinement pass's list that a group's samples are
/// written into, which is as many as a group has samples: the list has so
/// many from where a group's begin, checked once for the group, and each
/// of the group's vectors is stored whole inside them.
const ROOM: usize = 64;

/// The entries the list of a refinement pass takes for a block of `w` by
/// `h` samples: one that is read and not used, one for each sample, and a
/// group's room ([`ROOM`]) from the last.
pub(crate) fn entries(w: usize, h: usize) -> usize {
    1 + w * h + ROOM
}

impl Fast {
    /// The bytes its magnitudes, context words and list hold.
    pub(super) fn buffers_held(&self) -> u64 {
        ((self.mags.capacity() + self.words.capacity() + self.back.capacity()) * 4
            + self.list.capacity() * 2) as u64
    }

    /// Makes room for `mags` magnitudes, `words` context words, a list of
    /// `list` entries and `back` magnitudes to undo a watched pass with,
    /// letting a buffer with less go before taking the larger.
    pub(crate) fn reserve(
        &mut self,
        mags: usize,
        words: usize,
        list: usize,
        back: usize,
    ) -> Result<(), Error> {
        if self.back.capacity() < back {
            self.back = Vec::new();
            self.back.try_reserve_exact(back)?;
        }
        if self.mags.capacity() < mags {
            self.mags = Vec::new();
            self.mags.try_reserve_exact(mags)?;
        }
        if self.words.capacity() < words {
            self.words = Vec::new();
            self.words.try_reserve_exact(words)?;
        }
        if self.list.capacity() < list {
            self.list = Vec::new();
            self.list.try_reserve_exact(list)?;
        }
        Ok(())
    }

    /// The rows of a block of `w` by `h` samples for another decoder to
    /// write, which [`row`](Self::row) and [`rows`](Self::rows) then give,
    /// and with them a word for each of its quads of two by two samples.
    /// Neither is cleared.
    pub(super) fn lend(&mut self, w: usize, h: usize) -> (&mut [u32], &mut [u32]) {
        grow(&mut self.mags, w * h);
        grow(&mut self.words, quads(w, h));
        self.width = w;
        self.height = h;
        (&mut self.mags[..w * h], &mut self.words)
    }

    /// Decodes `job`, whose samples are then read with [`row`](Self::row)
    /// or [`rows`](Self::rows), on a machine whose best instruction set
    /// level is `level`.
    ///
    /// The passes are compiled once for each instruction set level and run
    /// at [`passes_level`], which gives them the vectors they find empty
    /// columns with and, at AVX2, the bit instructions that come with them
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
        grow(&mut self.list, entries(w, h));
        let watched = segments.iter().any(|s| s.watch != u32::MAX);
        if watched {
            grow(&mut self.back, w * h);
        }
        let back = &mut self.back[..if watched { w * h } else { 0 }];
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
        let zc = match orient {
            Orient::Ll | Orient::Lh => &ZERO[0],
            Orient::Hl => &ZERO[1],
            Orient::Hh => &ZERO[2],
        };
        if w == 1 && h == 1 {
            let (m, marker) = dispatch!(
                passes_level(level),
                _ => lone(zc, data, segments, planes, max_passes, bypass)
            );
            self.mags[0] = m;
            faults.marker = marker;
            return faults;
        }
        if matches!(w, 1 | 2 | 4) && !bypass {
            // These passes keep their words on the stack. The buffer of
            // context words grows as the group path grows it all the same,
            // so that what the decoder holds is what it would hold.
            grow(&mut self.words, words(w, h));
            let by_column = match orient {
                Orient::Ll | Orient::Lh => &column::ZC[0],
                Orient::Hl => &column::ZC[1],
                Orient::Hh => &column::ZC[2],
            };
            let mags = &mut self.mags[..w * h];
            faults.marker = dispatch!(
                passes_level(level),
                _ => match w {
                    1 => column::one(by_column, mags, back, h, data, segments, planes, max_passes),
                    2 => column::few::<2>(zc, mags, back, h, data, segments, planes, max_passes),
                    _ => column::few::<4>(zc, mags, back, h, data, segments, planes, max_passes),
                }
            );
            return faults;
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
        let mut b = Block {
            words: &mut self.words,
            mags: &mut self.mags[..w * h],
            back,
            list: &mut self.list,
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            best: level,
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
        // A narrow block's passes are compiled apart from any other's, so
        // that those of every other block are compiled as they were, with
        // none of the narrow ones' code among them.
        let narrow = Narrow::of(w, stripes, rows);
        faults.marker = if narrow.n != 0 {
            dispatch!(
                passes_level(level),
                simd => b.passes::<_, true>(simd, narrow, data, segments, planes, max_passes, bypass)
            )
        } else {
            dispatch!(
                passes_level(level),
                simd => b.passes::<_, false>(simd, narrow, data, segments, planes, max_passes, bypass)
            )
        };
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

    /// [`rows`](Self::rows), to change.
    pub(crate) fn rows_mut(&mut self) -> &mut [u32] {
        &mut self.mags[..self.width * self.height]
    }
}

/// Decodes the passes of a block of one sample as [`Block::passes`]
/// decodes any block's, giving the sample's magnitude, with its sign, and
/// whether a segment it began holds a marker. `zc` is the subband's zero
/// coding contexts.
///
/// The lowest resolutions of a small texture have many such blocks, each
/// of a few decisions over many passes, and the maps and context words a
/// [`Block`] sets up and works each pass through cost more than those
/// decisions: a lone sample needs none of them. No sample around it lies
/// in the block, so none is ever significant. Significance propagation
/// codes nothing. Cleanup codes the sample until it is significant, in the
/// zero coding context of no significant neighbour and its sign in the
/// first sign context, unflipped, never in run-length mode, which takes
/// four rows. Refinement codes it in its first context and, once it has
/// been refined, its third.
#[inline(always)]
fn lone(
    zc: &[Zero; 512],
    data: &[u8],
    segments: &[Segment],
    planes: u32,
    limit: u32,
    bypass: bool,
) -> (u32, bool) {
    let raw = |k: u32| raw_pass(bypass, k);
    let alone = zc[0].index();
    let sign = u32::from(SC[0]);
    let mut cx = INITIAL_CX;
    let mut k = 0u32;
    let mut marker = false;
    // The sample's magnitude and sign, as a block's are held: not zero once
    // it is significant.
    let mut m = 0u32;
    let mut refined = false;
    for seg in segments {
        let bytes = &data[seg.start..seg.end];
        let own = &bytes[..bytes.len() - 2];
        let end = k.saturating_add(seg.passes);
        let mut stopped = false;
        if raw(k) {
            let mut bits = Raw::new(bytes);
            while k < end {
                if k >= limit || !raw(k) {
                    debug_assert!(k >= limit, "{}", mixed(k));
                    stopped = true;
                    break;
                }
                let (kind, plane) = pass(k, planes);
                if matches!(kind, Kind::Refinement) && m != 0 {
                    m = m.wrapping_add(bits.bit() << (plane + 1)) - (1 << plane);
                    refined = true;
                }
                k += 1;
            }
            marker |= holds_marker(own);
        } else {
            let (mut mq, mut d) = Mq::new(bytes);
            while k < end {
                if k >= limit || raw(k) {
                    debug_assert!(k >= limit, "{}", mixed(k));
                    stopped = true;
                    break;
                }
                let (watched, was) = (k >= seg.watch, (m, refined));
                let (kind, plane) = pass(k, planes);
                match kind {
                    Kind::Significance => {}
                    Kind::Refinement => {
                        if m != 0 {
                            let ctx = if refined { CTX_MAG + 2 } else { CTX_MAG };
                            let bit = mq.decode(&mut d, &mut cx[ctx]);
                            m = m.wrapping_add(bit << (plane + 1)) - (1 << plane);
                            refined = true;
                        }
                    }
                    Kind::Cleanup => {
                        if m == 0 && mq.decode(&mut d, &mut cx[alone]) != 0 {
                            let neg = mq.decode(&mut d, &mut cx[CTX_SIGN + (sign & 7) as usize])
                                ^ (sign >> 3);
                            m = 3 << plane | neg << 31;
                        }
                    }
                }
                k += 1;
                if watched && !mq.exact(&d) {
                    (m, refined) = was;
                    stopped = true;
                    break;
                }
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
    (m, marker)
}

/// Columns a pass takes together: a bit for each of their samples in one
/// word of a map, in the order a pass visits them from the top bit down.
/// Column `x`'s row `r` is the word's sample `4x + r`.
pub(crate) const GROUP: usize = 16;

/// The most groups a block runs its passes in place in
/// ([`Block::pass_here`]): a pass of a block of a few groups, as the low
/// resolutions of a small texture or of a prefix have, makes few
/// decisions, and a call to it and the list its refinement makes at the
/// machine's best cost as much as they do. 16 by 16 samples and smaller.
const IN_PLACE: usize = 4;

/// The most samples a refinement pass of a block of one group takes a
/// sample at a time rather than from a list: making the list costs more
/// than so few decisions.
const FEW: u32 = 4;

/// The samples a significance propagation pass codes before what they
/// became decides how it takes its groups ([`Coded::spreads`]).
const SPREAD_FROM: u32 = 16;

/// The samples a significance propagation pass has coded, and how many of
/// them it made significant.
#[derive(Clone, Copy, Default)]
struct Coded {
    coded: u32,
    made: u32,
}

impl Coded {
    /// Whether a pass that has coded these takes its next group a column
    /// at a time ([`Block::spread`]): once it has coded [`SPREAD_FROM`],
    /// while three in four of them have become significant.
    ///
    /// Where they mostly do, as in a dense block's first planes, where
    /// significance spreads from a few samples through most of the block,
    /// each decision is all but certain, and the rows a column has to code
    /// follow from it: a column's four rows in turn, each with a fixed
    /// shift as cleanup takes them, cost fewer instructions than finding
    /// each sample and taking its row as a variable. Where the decisions
    /// are uncertain the rows to code turn on them, and the branch on each
    /// row mispredicts with the decision before it: there the pass takes a
    /// sample at a time.
    #[inline(always)]
    fn spreads(self) -> bool {
        self.coded >= SPREAD_FROM && 4 * self.made >= 3 * self.coded
    }
}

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

/// The widest block whose stripes share a map's words ([`Narrow`]).
pub(crate) const NARROW: usize = 8;

/// The most samples a refinement pass of a narrow block ([`Narrow`]) takes
/// a word at a time rather than from a list: a list of a word of a few
/// samples costs more than taking them in turn, and one of many, as the
/// later planes of a block of four or eight columns have, less.
const NARROW_LIST: u32 = 40;

/// How the stripes of a narrow block, of at most [`NARROW`] columns, lie
/// in a map's words: a word holds as many stripes, one after another, as
/// fit in its 16 columns, each stripe taking the columns of its width
/// rounded up to a power of two (`1 << l`).
///
/// A word of a block 16 columns or wider holds a stripe's 16 columns, and
/// a pass looks at a word for every 16 columns of every stripe. A block of
/// one or two columns would use one or two of each word's columns, and a
/// pass pay for a word every stripe, for four or eight samples. Laid out
/// one after another, the stripes are still in the order a pass visits
/// their samples, a word's from its top bit down; a pass of a 1 by 64 or
/// a 2 by 32 block looks at one word, and of a 4 by 64 block at four.
///
/// A sample's neighbours above and below in its stripe, and to either side
/// of it, are a bit and a column away in the word, as in a wide block's,
/// with no column beside a stripe's first or last. Those in the stripes
/// above and below its own are a stripe's columns away, less three rows,
/// in its word or the words either side. The maps hold the words from
/// their second, with one of padding before and after. The context words
/// and the magnitudes lie as any block's do.
#[derive(Clone, Copy, Debug, Default)]
struct Narrow {
    /// The base-2 logarithm of the columns a stripe takes.
    l: u32,
    /// The words the block's stripes take, from a map's second; none for a
    /// block laid out a stripe's 16 columns a word.
    n: usize,
    /// From the last row of a stripe's column to the first of the column
    /// below it, in bits of a word: four rows for each of a stripe's
    /// columns, less three.
    cross: u32,
    /// Each stripe's first column, and its last.
    firsts: u64,
    lasts: u64,
    /// The block's samples in each word but the last, and in the last.
    inside: u64,
    last: u64,
}

/// For each width of a stripe in a word, a power of two from one column to
/// [`NARROW`], the first column of each of a word's stripes.
const FIRSTS: [u64; 4] = {
    let mut t = [0; 4];
    let mut l = 0;
    while l < 4 {
        let mut j = 0;
        while j < GROUP {
            t[l] |= COLUMN >> (4 * j);
            j += 1 << l;
        }
        l += 1;
    }
    t
};

/// The stripes a word holds in [`Narrow`]'s layout, of `1 << l` columns
/// each.
const fn stripes_per_word(l: u32) -> usize {
    GROUP >> l
}

/// For each width of a stripe in a word, as [`FIRSTS`], and each sample
/// of a stripe's first (`4x + r`, column `x` and row `r`), the samples it
/// gives a significant neighbour by becoming significant that a pass has
/// yet to come to, the stripe's first sample at the top bit: the one below
/// it in its column, those beside it in the next column of its stripe and,
/// from its last row, the first row's of its column and the columns either
/// side in the stripe below. Shifted right by a stripe's samples for each
/// stripe before, they are those of a sample of that stripe, the next
/// stripe's falling off the word after its last.
const NARROW_GAINS: [[u64; 4 * NARROW]; 4] = {
    let mut t = [[0; 4 * NARROW]; 4];
    let mut l = 0;
    while l < 4 {
        let w = 1u32 << l;
        let mut x = 0;
        while x < w {
            let mut r = 0;
            while r < 4 {
                let mut gains = 0;
                if r < 3 {
                    gains |= sample(4 * x + r + 1);
                }
                if x + 1 < w {
                    let mut below = if r == 0 { 0 } else { r - 1 };
                    while below <= r + 1 && below < 4 {
                        gains |= sample(4 * (x + 1) + below);
                        below += 1;
                    }
                }
                if r == 3 {
                    let mut beside = if x == 0 { 0 } else { x - 1 };
                    while beside <= x + 1 && beside < w {
                        gains |= sample(4 * w + 4 * beside);
                        beside += 1;
                    }
                }
                t[l][(4 * x + r) as usize] = gains;
                r += 1;
            }
            x += 1;
        }
        l += 1;
    }
    t
};

/// For each width of a narrow block ([`Narrow`]), the samples of its
/// columns in each of a word's stripes.
const NARROW_INSIDE: [u64; NARROW + 1] = {
    let mut t = [0; NARROW + 1];
    let mut w = 1;
    while w <= NARROW {
        let span = 4 * w.next_power_of_two();
        let mut at = 0;
        while at < 4 * GROUP {
            t[w] |= (u64::MAX << (64 - 4 * w)) >> at;
            at += span;
        }
        w += 1;
    }
    t
};

/// For each width of a stripe in a word, as [`FIRSTS`], the row each bit
/// of a word stands for among those of the word's stripes, and its column
/// in its stripe, from the lowest bit: bit `b` is sample `63 - b`.
const NARROW_ROWS: [[u16; 64]; 4] = narrow_places(true);
const NARROW_COLUMNS: [[u16; 64]; 4] = narrow_places(false);

const fn narrow_places(rows: bool) -> [[u16; 64]; 4] {
    let mut t = [[0; 64]; 4];
    let mut l = 0;
    while l < 4 {
        let mut b = 0;
        while b < 64 {
            let (j, r) = ((63 - b) >> 2, (63 - b) & 3);
            t[l][b] = if rows {
                (4 * (j >> l) + r) as u16
            } else {
                (j & ((1 << l) - 1)) as u16
            };
            b += 1;
        }
        l += 1;
    }
    t
}

impl Narrow {
    /// The layout of a block `w` columns wide, of `stripes` stripes, whose
    /// last stripe's rows in the block are `rows` in each column (as a
    /// group's first column has them), if it is narrow and of more than
    /// one stripe; and otherwise none, its words left to the layout of 16
    /// columns of a stripe a word.
    fn of(w: usize, stripes: usize, rows: u64) -> Self {
        if w > NARROW || stripes < 2 {
            return Self::default();
        }
        let l = w.next_power_of_two().trailing_zeros();
        let per = stripes_per_word(l);
        let n = stripes.div_ceil(per);
        let span = 4 << l;
        let inside = NARROW_INSIDE[w];
        // The stripes of the last word, its last among them perhaps of
        // fewer than four rows.
        let k = stripes - (n - 1) * per;
        let taken = u64::MAX << (64 - span * k);
        let partial = (u64::MAX >> (span * (k - 1))) & taken & !(BOTTOM * rows);
        Self {
            l,
            n,
            cross: span as u32 - 3,
            firsts: FIRSTS[l as usize],
            lasts: FIRSTS[l as usize] >> (4 * ((1 << l) - 1)),
            inside,
            last: inside & taken & !partial,
        }
    }

    /// The block's samples in word `k` of a map.
    #[inline(always)]
    fn inside(self, k: usize) -> u64 {
        if k == self.n { self.last } else { self.inside }
    }

    /// The samples of word `k` of the map `map` with a significant sample
    /// above or below them, the stripes above and below theirs included.
    #[inline(always)]
    fn vertical(self, map: &[u64; MAP], k: usize) -> u64 {
        let own = map[k];
        let cross = self.cross;
        // A sample tells the one after it in its column and the one before
        // it; a stripe's last row tells the first row of the stripe below,
        // as its first row tells the last row of the stripe above, which
        // may lie in the word before or after.
        (own >> 1 & !TOP)
            | (own << 1 & !BOTTOM)
            | ((own >> cross | map[k - 1] << (64 - cross)) & TOP)
            | ((own << cross | map[k + 1] >> (64 - cross)) & BOTTOM)
    }

    /// The samples of word `k` of the map of significant samples `sig`
    /// that are significant or have a significant sample among the eight
    /// around them.
    #[inline(always)]
    fn around(self, sig: &[u64; MAP], k: usize) -> u64 {
        let column = sig[k] | self.vertical(sig, k);
        column | (column >> 4 & !self.firsts) | (column << 4 & !self.lasts)
    }

    /// The samples of word `k` of the map of significant samples `sig`
    /// with a significant sample among the eight around them, whatever
    /// they are themselves.
    #[inline(always)]
    fn near(self, sig: &[u64; MAP], k: usize) -> u64 {
        let upright = self.vertical(sig, k);
        let column = sig[k] | upright;
        upright | (column >> 4 & !self.firsts) | (column << 4 & !self.lasts)
    }

    /// The samples a sample `q` of a word gives a significant neighbour by
    /// becoming significant that a pass has yet to come to in the word.
    #[inline(always)]
    fn gains(self, q: u32) -> u64 {
        let span = 4 << self.l;
        NARROW_GAINS[self.l as usize][(q & (span - 1)) as usize] >> (q & !(span - 1))
    }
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

/// Four words of a map from word `i`: a stripe's groups, or those a group
/// to either side of them.
#[inline(always)]
fn four<S: Simd>(simd: S, map: &[u64; MAP], i: usize) -> u64x4<S> {
    u64x4::from_slice(simd, &map[i..i + 4])
}

/// The samples of the four groups from word `i` of the map of significant
/// samples `sig`, whose own bits are `own`, that have a significant sample
/// above or below them, the stripes above and below included: [`upright`]
/// of four groups at once, without the samples themselves.
#[inline(always)]
fn beside<S: Simd>(simd: S, sig: &[u64; MAP], i: usize, own: u64x4<S>) -> u64x4<S> {
    let (top, bottom) = (u64x4::splat(simd, TOP), u64x4::splat(simd, BOTTOM));
    ((own >> 1) & !top)
        | ((own << 1) & !bottom)
        | ((four(simd, sig, i - PITCH) << 3) & top)
        | ((four(simd, sig, i + PITCH) >> 3) & bottom)
}

// A stripe is the four groups a vector of map words holds.
const _: () = assert!(MAX_SIDE as usize / GROUP == 4);

/// The bits of an entry of a refinement pass's list that hold its sample's
/// place among the magnitudes; a block has at most 4096.
const PLACE: u16 = 0xFFF;

/// Where an entry of a refinement pass's list holds its sample's context,
/// which is its top two bits: 0 for a first refinement with no significant
/// neighbour, 1 for one with a neighbour and 2 for a later refinement,
/// which are contexts 14, 15 and 16.
const CONTEXT: u32 = 14;

/// An entry's context among the decoder's.
#[inline(always)]
fn context(entry: u16) -> usize {
    14 + usize::from(entry >> CONTEXT)
}

/// The column and the row of the group's sample that each bit of a map
/// word stands for, from the lowest bit: bit `b` is sample `63 - b`.
const COLUMNS: [u16; 64] = {
    let mut columns = [0; 64];
    let mut b = 0;
    while b < 64 {
        columns[b] = (63 - b as u16) >> 2;
        b += 1;
    }
    columns
};
const ROWS: [u16; 64] = {
    let mut rows = [0; 64];
    let mut b = 0;
    while b < 64 {
        rows[b] = (63 - b as u16) & 3;
        b += 1;
    }
    rows
};

/// For each choice of eight 16-bit lanes, the bytes that close the chosen
/// lanes up from the first, in order. The bytes after them are lane 0's.
const CLOSE: [[u8; 16]; 256] = {
    let mut table = [[0; 16]; 256];
    let mut chosen = 0;
    while chosen < 256 {
        let (mut lane, mut to) = (0, 0);
        while lane < 8 {
            if chosen >> lane & 1 != 0 {
                table[chosen][2 * to] = 2 * lane as u8;
                table[chosen][2 * to + 1] = 2 * lane as u8 + 1;
                to += 1;
            }
            lane += 1;
        }
        chosen += 1;
    }
    table
};

/// Eight entries closed up to those the low eight bits of `chosen` name,
/// by a shuffle from [`CLOSE`]; what follows them is not meaningful.
#[inline(always)]
fn close<S: Simd>(simd: S, entries: u16x8<S>, chosen: u64) -> u16x8<S> {
    let control = u8x16::from_slice(simd, &CLOSE[(chosen & 0xFF) as usize]);
    u16x8::from_bytes(simd.swizzle_dyn_u8x16(entries.to_bytes(), control))
}

/// For each 16 samples of a group, from bit 0, 16, 32 or 48 of its map
/// words, the bytes their lanes take of two of the group's maps lying one
/// after the other: a lane's low byte is the byte of the first map that has
/// its sample's bit, and its high byte that of the second. A vector's two
/// halves each take theirs from a copy of the maps.
const HELD: [[u8; 32]; 4] = {
    let mut held = [[0; 32]; 4];
    let mut q = 0;
    while q < 4 {
        let mut lane = 0;
        while lane < 16 {
            let byte = (2 * q + lane / 8) as u8;
            held[q][2 * lane] = byte;
            held[q][2 * lane + 1] = 8 + byte;
            lane += 1;
        }
        q += 1;
    }
    held
};

/// A lane's sample's bit in each of the two bytes [`HELD`] gives it.
const BIT: [u16; 16] = {
    let mut bit = [0; 16];
    let mut lane = 0;
    while lane < 16 {
        bit[lane] = 0x0101 << (lane % 8);
        lane += 1;
    }
    bit
};

/// The factor that takes a lane's bit of its low byte to bit 14, and to bit
/// 7, and its bit of its high byte to bit 15, the product kept to 16 bits.
const LIFT: [u16; 16] = {
    let mut lift = [0; 16];
    let mut lane = 0;
    while lane < 16 {
        lift[lane] = (1 << 14 | 1 << 7) >> (lane % 8);
        lane += 1;
    }
    lift
};

// A context's two bits are those the factor takes the maps' bits to.
const _: () = assert!(CONTEXT == 14);

/// The contexts of the 16 samples from bit `16 * q` of a group's map words,
/// each where an entry holds it ([`CONTEXT`]). `held` is the group's map of
/// the samples with a significant sample around them and no refinement
/// behind them, then its map of those refined before, as bytes, and the
/// two again.
///
/// A lane takes its sample's byte of each map ([`HELD`]) and keeps its
/// sample's bit of each ([`BIT`]), and one multiplication moves the two
/// bits to the top of the lane ([`LIFT`]): the maps' bits reach the lanes
/// without a mask made of either map.
#[inline(always)]
fn contexts16<S: Simd>(simd: S, held: u8x32<S>, q: usize) -> u16x16<S> {
    let own = simd.swizzle_dyn_within_blocks_u8x32(held, u8x32::from_slice(simd, &HELD[q]));
    let bits = u16x16::from_bytes(own) & u16x16::from_slice(simd, &BIT);
    (bits * u16x16::from_slice(simd, &LIFT)) & u16x16::splat(simd, 3 << CONTEXT)
}

/// Whether a refinement pass is decoded from a list of its samples at
/// `level`: where a vector's chosen lanes close up by a compress or by a
/// shuffle that takes its places from a register, which SSE2 lacks.
#[inline(always)]
fn lists(level: Level) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        level.as_sse4_2().is_some()
    }
    #[cfg(target_arch = "aarch64")]
    {
        level.as_neon().is_some()
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = level;
        false
    }
}

/// Where each of the 16 samples from bit `b` of a group's map word lies
/// among the magnitudes from the group's first, in a block `width` samples
/// wide.
#[inline(always)]
fn places16<S: Simd>(simd: S, width: usize, b: usize) -> u16x16<S> {
    u16x16::from_slice(simd, &COLUMNS[b..b + 16])
        + u16x16::from_slice(simd, &ROWS[b..b + 16]) * u16x16::splat(simd, width as u16)
}

/// [`places16`] of the 32 samples from bit `b`.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn places32<S: Simd>(simd: S, width: usize, b: usize) -> fearless_simd::u16x32<S> {
    use fearless_simd::u16x32;
    u16x32::from_slice(simd, &COLUMNS[b..b + 32])
        + u16x32::from_slice(simd, &ROWS[b..b + 32]) * u16x32::splat(simd, width as u16)
}

/// Which of 16 columns' words are empty: nothing significant in the column
/// or around it, and the stripe whole, so that cleanup codes the column in
/// run-length mode.
#[inline(always)]
pub(crate) fn empties<S: Simd>(simd: S, v: u32x16<S>) -> mask32x16<S> {
    v.simd_eq(u32x16::splat(simd, 0))
}

/// A refinement pass's list ([`Block::listed`]): how many entries it has,
/// and how many of them are a later refinement and how many a first with
/// a significant sample around it (contexts 16 and 15).
#[derive(Clone, Copy, Default)]
struct Listed {
    n: usize,
    later: u32,
    near: u32,
}

impl Listed {
    /// Counts a group's samples: those the pass takes (`taken`), those of
    /// them refined before (`again`) and those of the others with a
    /// significant sample around them (`nears`), as [`Block::refining`]
    /// gives them.
    #[inline(always)]
    fn count(&mut self, taken: u64, again: u64, nears: u64) {
        self.later += (taken & again).count_ones();
        self.near += (taken & nears).count_ones();
    }

    /// Whether the entries are decoded a run of one context at a time
    /// ([`Block::refine_runs`]): where the context changes at most at one
    /// entry in eight, for which it is enough that all but one in sixteen
    /// take one context. A change costs that loop a branch it mispredicts,
    /// and [`Block::refine`] none, but each of its decisions costs more.
    #[inline(always)]
    fn in_runs(&self) -> bool {
        let n = self.n as u32;
        let first = n - self.later - self.near;
        let most = self.later.max(self.near).max(first);
        16 * (n - most) <= n
    }
}

/// One block's state while its passes are decoded.
struct Block<'b> {
    words: &'b mut [u32],
    mags: &'b mut [u32],
    /// The magnitudes before a watched pass ([`Segment::watch`]), as many
    /// as `mags` where a segment is watched and none otherwise.
    back: &'b mut [u32],
    /// The samples of a refinement pass ([`Self::listed`]).
    list: &'b mut [u16],
    /// The machine's best instruction set level, which the passes may run
    /// below.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    best: Level,
    w: usize,
    stride: usize,
    stripes: usize,
    /// The rows of a last stripe that lie inside the block, in each column
    /// of a group.
    last: u64,
    zc: &'static [Zero; 512],
    /// The magnitude a sample becoming significant in this plane takes.
    mag: u32,
    /// The significant samples.
    sig: [u64; MAP],
    /// The samples the plane's significance propagation coded.
    coded: [u64; MAP],
    /// The samples a refinement pass has coded.
    refined: [u64; MAP],
}

/// A column's words as cleanup holds them while it codes the column's
/// rows: its own and those of the columns on either side, which a sample
/// made significant marks and a sign context reads, and its own as the
/// zero coding contexts read it.
///
/// Held in memory, each row's marks would be stored to the words either
/// side and read back by the next row's sign context, the compiler storing
/// some of them a byte at a time; a word read where a byte was just stored
/// waits for the store to finish rather than taking its value as it goes.
/// The zero coding contexts read only the significance of the samples
/// around, never a sign, and `window` holds the column's word without the
/// signs decoded in it, so that a row's context waits on no sign decision.
#[derive(Clone, Copy)]
struct Column {
    own: u32,
    /// `own` without the signs of the samples made significant while the
    /// column is coded.
    window: u32,
    west: u32,
    east: u32,
}

/// What a pass's decisions in a group read and write, taken out of the
/// [`Block`] for the group ([`Block::here`]): the context words, the
/// magnitudes, the subband's zero coding contexts, the block's width and
/// stride, and the magnitude a sample made significant takes.
///
/// Read through the block, a slice's pointer and length are read again
/// after every word or magnitude a decision stores, since the compiler
/// cannot tell that the store leaves the block's fields as they were;
/// taken out for the group, they stay in registers. The words are held as
/// cells, so that the rows of a group ([`Rows`]) can be taken from them
/// while the magnitudes are written.
struct Here<'h> {
    words: &'h [Cell<u32>],
    mags: &'h mut [u32],
    zc: &'static [Zero; 512],
    w: usize,
    stride: usize,
    mag: u32,
}

/// The words of a row of [`Rows`]: a group's 16 columns and one either
/// side.
const SPAN: usize = GROUP + 2;

/// The context words a group's samples read and mark: the group's
/// stripe's, from the column before its first to the one after its last,
/// and the same columns' in the stripes above and below.
///
/// A sample's column in the group indexes each row. It comes from a count
/// of leading zeros of a map word that is not zero, so it is under 16 and
/// the index needs no check: the words' bounds are checked once, as the
/// rows are taken for the group, and not at each read and mark of each
/// sample. A narrow block's sample takes rows from its own column.
#[derive(Clone, Copy)]
struct Rows<'r> {
    above: &'r [Cell<u32>; SPAN],
    own: &'r [Cell<u32>; SPAN],
    below: &'r [Cell<u32>; SPAN],
}

impl<'r> Rows<'r> {
    /// The rows from the column at word `i` of `words`, whose stripes lie
    /// `stride` words apart.
    #[inline(always)]
    fn at(words: &'r [Cell<u32>], i: usize, stride: usize) -> Self {
        let row = |at: usize| -> &'r [Cell<u32>; SPAN] {
            words[at - 1..]
                .first_chunk()
                .expect("the words of a block reach a group's past its last column")
        };
        Self {
            above: row(i - stride),
            own: row(i),
            below: row(i + stride),
        }
    }

    /// The word of column `x`.
    #[inline(always)]
    fn word(self, x: usize) -> u32 {
        self.own[x + 1].get()
    }

    /// The words of column `x` and the columns either side of it, as
    /// [`Block::cleanup`] holds them while it codes the column.
    #[inline(always)]
    fn column(self, x: usize, f: u32) -> Column {
        Column {
            own: f,
            window: f,
            west: self.own[x].get(),
            east: self.own[x + 2].get(),
        }
    }

    /// Stores the words of column `x` that [`column`](Self::column) gave,
    /// as they are after it is coded.
    #[inline(always)]
    fn put(self, x: usize, c: Column) {
        self.own[x].set(c.west);
        self.own[x + 1].set(c.own);
        self.own[x + 2].set(c.east);
    }

    /// Marks row `r` of column `x` significant with sign `neg`, telling
    /// the neighbouring columns and stripes; the column's own word is `f`,
    /// held by the caller. There is no branch on the row: a row inside the
    /// stripe gives the stripe below nothing new.
    #[inline(always)]
    fn set_significant(self, f: &mut u32, x: usize, r: u32, neg: u32) {
        let row = r as i32;
        *f |= sig(r) | neg << sign_shift(row);
        // The sample is the east neighbour of the column before and the
        // west neighbour of the column after.
        let (west, east) = (&self.own[x], &self.own[x + 2]);
        west.set(west.get() | 1 << window_shift(row, 1));
        east.set(east.get() | 1 << window_shift(row, -1));
        self.tell_stripes(x, r, neg);
    }

    /// Tells the stripes above and below column `x` that its row `r` has
    /// become significant with sign `neg`: a first row is the row below
    /// the stripe above; a last row, the row above the stripe below.
    #[inline(always)]
    fn tell_stripes(self, x: usize, r: u32, neg: u32) {
        let edge = u32::from(r == 0 || r == 3);
        let first = r == 0;
        let far = select_unpredictable(first, self.above, self.below);
        let low = select_unpredictable(first, window_shift(4, -1), window_shift(-1, -1));
        let sign = select_unpredictable(first, sign_shift(4), sign_shift(-1));
        let (west, own, east) = (&far[x], &far[x + 1], &far[x + 2]);
        west.set(west.get() | edge << (low + 2));
        own.set(own.get() | edge << (low + 1) | (neg & edge) << sign);
        east.set(east.get() | edge << low);
    }

    /// The entry of [`SC`] for row `r` of column `x`, whose word is `f`.
    #[inline(always)]
    fn sign(self, f: u32, x: usize, r: u32) -> u32 {
        sign_entry(f, self.own[x].get(), self.own[x + 2].get(), r)
    }

    /// Marks row `r` of column `x`, whose words are `c`, significant with
    /// sign `neg`, as [`set_significant`](Self::set_significant) does.
    #[inline(always)]
    fn became(self, c: &mut Column, x: usize, r: u32, neg: u32) {
        let row = r as i32;
        c.own |= sig(r) | neg << sign_shift(row);
        c.window |= sig(r);
        c.west |= 1 << window_shift(row, 1);
        c.east |= 1 << window_shift(row, -1);
        // A middle row tells the stripes nothing.
        if r == 0 || r == 3 {
            self.tell_stripes(x, r, neg);
        }
    }
}

impl<'h> Here<'h> {
    /// The rows of the group whose first column is at word `base`.
    #[inline(always)]
    fn rows(&self, base: usize) -> Rows<'h> {
        Rows::at(self.words, base, self.stride)
    }

    /// Significance propagation of row `R` of column `x` of `rows`, whose
    /// word is `f` and whose top sample is `m`: whether it became
    /// significant.
    #[inline(always)]
    fn propagate<const R: u32>(
        &mut self,
        by: &mut impl Decisions,
        rows: Rows<'_>,
        f: &mut u32,
        x: usize,
        m: usize,
    ) -> bool {
        let ctx = self.zc[(*f >> (3 * R) & 0x1FF) as usize];
        if by.significant(ctx) == 0 {
            return false;
        }
        let neg = by.negative(rows.sign(*f, x, R));
        self.mags[m + R as usize * self.w] = self.mag | neg << 31;
        rows.set_significant(f, x, R, neg);
        true
    }

    /// Zero coding of row `R` of column `x` of `rows`, whose words are `c`
    /// and whose top sample is `m`, and where it becomes significant, its
    /// sign: gives the row's bit of a group's first column where it does.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the pass's registers, which the caller keeps in locals for the optimiser"
    )]
    fn zero_code<const R: u32>(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        rows: Rows<'_>,
        c: &mut Column,
        x: usize,
        m: usize,
    ) -> u64 {
        let ctx = self.zc[(c.window >> (3 * R) & 0x1FF) as usize];
        if mq.decode(d, &mut cx[ctx.index()]) == 0 {
            return 0;
        }
        let t = sign_entry(c.own, c.west, c.east, R);
        let neg = mq.decode(d, &mut cx[CTX_SIGN + (t & 7) as usize]) ^ (t >> 3);
        self.mags[m + R as usize * self.w] = self.mag | neg << 31;
        rows.became(c, x, R, neg);
        sample(R)
    }

    /// The context word and the first magnitude of column `j` of a word of
    /// a narrow block's maps whose first column's are `base` and `top`.
    #[inline(always)]
    fn narrow_column(&self, nw: Narrow, base: usize, top: usize, j: u32) -> (usize, usize) {
        let l = nw.l;
        let (s, x) = ((j >> l) as usize, (j & ((1 << l) - 1)) as usize);
        (base + s * self.stride + x, top + 4 * s * self.w + x)
    }
}

/// What decides a significance propagation pass's samples: the arithmetic
/// decoder, in the context each is given, or raw bits, which take no
/// context.
trait Decisions {
    /// Whether a sample becomes significant, its zero coding context `ctx`.
    fn significant(&mut self, ctx: Zero) -> u32;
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
    fn significant(&mut self, ctx: Zero) -> u32 {
        self.mq.decode(self.d, &mut self.cx[ctx.index()])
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
    fn significant(&mut self, _: Zero) -> u32 {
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
    ///
    /// `SHARED` says whether the block is narrow, its stripes sharing the
    /// maps' words as `nw` lays them out ([`Narrow`]).
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "a narrow block's layout, held apart from the block so that a wide block's passes find its maps where they were"
    )]
    fn passes<S: Simd, const SHARED: bool>(
        &mut self,
        simd: S,
        nw: Narrow,
        data: &[u8],
        segments: &[Segment],
        planes: u32,
        limit: u32,
        bypass: bool,
    ) -> bool {
        let raw = |k: u32| raw_pass(bypass, k);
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
                        debug_assert!(k >= limit, "{}", mixed(k));
                        stopped = true;
                        break;
                    }
                    self.raw_pass::<SHARED>(nw, k, planes, &mut bits);
                    k += 1;
                }
                marker |= holds_marker(own);
            } else {
                let (mut mq, mut d) = Mq::new(bytes);
                let small = self.stripes * self.w.div_ceil(GROUP) <= IN_PLACE;
                while k < end {
                    if k >= limit || raw(k) {
                        debug_assert!(k >= limit, "{}", mixed(k));
                        stopped = true;
                        break;
                    }
                    let watched = k >= seg.watch;
                    if watched {
                        self.back.copy_from_slice(self.mags);
                    }
                    if SHARED {
                        self.pass_narrow(simd, nw, k, planes, &mut mq, &mut d, &mut cx);
                    } else if small {
                        self.pass_here(simd, k, planes, &mut mq, &mut d, &mut cx);
                    } else {
                        self.pass(simd, k, planes, &mut mq, &mut d, &mut cx);
                    }
                    k += 1;
                    if watched && !mq.exact(&d) {
                        self.mags.copy_from_slice(self.back);
                        stopped = true;
                        break;
                    }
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
    /// propagation or refinement pass of raw bits, of a narrow block laid
    /// out as `nw` says ([`Narrow`]) where `SHARED`.
    #[inline(always)]
    fn raw_pass<const SHARED: bool>(
        &mut self,
        nw: Narrow,
        k: u32,
        planes: u32,
        bits: &mut Raw<'_>,
    ) {
        let (kind, plane) = pass(k, planes);
        if SHARED {
            for word in 1..=nw.n {
                match kind {
                    Kind::Significance => {
                        self.mag = 3 << plane;
                        self.significance_narrow(bits, nw, word);
                    }
                    Kind::Refinement => self.raw_refinement_narrow(bits, nw, plane, word),
                    Kind::Cleanup => debug_assert!(false, "pass {k} is a cleanup"),
                }
            }
            return;
        }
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

    /// Decodes pass `k` as [`pass`](Self::pass) does, in the function the
    /// passes loop is in, for a block of at most [`IN_PLACE`] groups: each
    /// kind's body is inlined here rather than called, and the refinement
    /// list made at the passes' level.
    #[inline(always)]
    fn pass_here<S: Simd>(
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
                self.significance_body(false, mq, reg, cx);
            }
            Kind::Refinement => {
                let k = group(0, 0);
                if self.stripes == 1
                    && self.w <= GROUP
                    && (self.sig[k] & !self.coded[k]).count_ones() <= FEW
                {
                    let mut d = *reg;
                    self.refinement(mq, &mut d, cx, plane, 0, 0);
                    *reg = d;
                } else {
                    self.refinement_body(simd, true, plane, mq, reg, cx);
                }
            }
            Kind::Cleanup => {
                self.mag = 3 << plane;
                self.cleanup_body(simd, mq, reg, cx);
            }
        }
    }

    /// Decodes pass `k` of a narrow block laid out as `nw` says
    /// ([`Narrow`]) as [`pass_here`](Self::pass_here) does, a word of
    /// several stripes at a time, in the function the passes loop is in.
    ///
    /// A refinement pass takes a word at a time
    /// ([`refinement_narrow`](Self::refinement_narrow)) unless it has more
    /// than [`NARROW_LIST`] samples to take, and those from a list: the
    /// list of a word of a few samples costs more than its decisions.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the pass's registers, which the caller keeps in locals for the optimiser, and the block's layout"
    )]
    fn pass_narrow<S: Simd>(
        &mut self,
        simd: S,
        nw: Narrow,
        k: u32,
        planes: u32,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        let (kind, plane) = pass(k, planes);
        let mut d = *reg;
        let words = nw.n;
        // Most narrow blocks take one word, which each pass takes at a
        // place known as it is compiled.
        match kind {
            Kind::Significance => {
                self.mag = 3 << plane;
                let mut by = Arithmetic { mq, d: &mut d, cx };
                if words == 1 {
                    self.significance_narrow(&mut by, nw, 1);
                } else {
                    for word in 1..=words {
                        self.significance_narrow(&mut by, nw, word);
                    }
                }
            }
            Kind::Refinement => {
                let taken: u32 = (1..=words)
                    .map(|k| (self.sig[k] & !self.coded[k]).count_ones())
                    .sum();
                if taken > NARROW_LIST
                    && let Some(listed) = self.listed_narrow(simd, nw)
                {
                    self.refine(mq, &mut d, cx, plane, listed.n);
                } else if words == 1 {
                    self.refinement_narrow(mq, &mut d, cx, nw, plane, 1);
                } else {
                    for word in 1..=words {
                        self.refinement_narrow(mq, &mut d, cx, nw, plane, word);
                    }
                }
            }
            Kind::Cleanup => {
                self.mag = 3 << plane;
                if words == 1 {
                    self.cleanup_narrow(mq, &mut d, cx, nw, 1);
                } else {
                    for word in 1..=words {
                        self.cleanup_narrow(mq, &mut d, cx, nw, word);
                    }
                }
            }
        }
        *reg = d;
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
            || self.significance_body(true, mq, reg, cx),
        );
    }

    /// The body of [`significance_pass`](Self::significance_pass).
    ///
    /// Where it `spreads`, each group is taken a column at a time
    /// ([`Self::spread`]) once most of the samples the pass has coded have
    /// become significant ([`Coded::spreads`]), and otherwise a sample at a
    /// time ([`Self::significance`]). A block of a few groups, whose passes
    /// run in place, takes a sample at a time: there the code of both
    /// costs more than the column at a time saves.
    #[inline(always)]
    fn significance_body(
        &mut self,
        spreads: bool,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        let mut d = *reg;
        let mut by = Arithmetic { mq, d: &mut d, cx };
        let mut so_far = Coded::default();
        for s in 0..self.stripes {
            for x in (0..self.w).step_by(GROUP) {
                let group = if spreads && so_far.spreads() {
                    self.spread(&mut by, s, x)
                } else {
                    self.significance(&mut by, s, x)
                };
                so_far.coded += group.coded;
                so_far.made += group.made;
            }
        }
        *reg = d;
    }

    /// A magnitude refinement pass of the arithmetic decoder, in plane
    /// `plane`: from a list of its samples where the instruction set makes
    /// one ([`Self::listed`]), and otherwise a group at a time.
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
            || self.refinement_body(simd, false, plane, mq, reg, cx),
        );
    }

    /// The body of [`refinement_pass`](Self::refinement_pass); a `small`
    /// block's list made at the passes' level, in place, and decoded an
    /// entry at a time ([`Self::refine`]): there the code of both loops
    /// costs more than the runs save.
    #[inline(always)]
    fn refinement_body<S: Simd>(
        &mut self,
        simd: S,
        small: bool,
        plane: u32,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        let mut d = *reg;
        if let Some(listed) = self.listed(simd, small) {
            if !small && listed.in_runs() {
                self.refine_runs(mq, &mut d, cx, plane, listed.n);
            } else {
                self.refine(mq, &mut d, cx, plane, listed.n);
            }
        } else {
            for s in 0..self.stripes {
                for x in (0..self.w).step_by(GROUP) {
                    self.refinement(mq, &mut d, cx, plane, s, x);
                }
            }
        }
        *reg = d;
    }

    /// Lists the samples a refinement pass takes, giving how many and how
    /// many of them take each context, and marks them refined; `None`
    /// where the instruction set makes no list ([`lists`]).
    ///
    /// An entry is a sample's place among the magnitudes ([`PLACE`]) and
    /// its context ([`CONTEXT`]). The entries lie from the list's second in
    /// the order a pass takes its samples, backwards: a vector's lanes run
    /// from a map word's lowest bit, which is its group's last sample, so
    /// closing a group's entries up leaves them last to first, and the
    /// groups are taken last to first to match. The first entry is one
    /// more for the pass to read past its last sample, and not use. A
    /// `small` block's list is made at the passes' level: a call to the
    /// machine's best costs more than its few groups' list.
    #[inline(always)]
    fn listed<S: Simd>(&mut self, simd: S, small: bool) -> Option<Listed> {
        if !lists(simd.level()) {
            return None;
        }
        self.list[0] = 0;
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if !small && let Some(avx512) = self.best.as_avx512() {
            return Some(self.list_at(avx512));
        }
        // Elsewhere no instruction set beyond the pass's own makes lists.
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        let _ = small;
        Some(self.list_by_table(simd))
    }

    /// [`list_by_compress`](Self::list_by_compress) at an instruction set
    /// the pass itself does not run at.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline(never)]
    fn list_at<S: Simd>(&mut self, simd: S) -> Listed {
        simd.vectorize(
            #[inline(always)]
            || self.list_by_compress(simd),
        )
    }

    /// The maps of stripe `st` for a refinement pass, a word for each of
    /// its four groups: the samples the pass takes, those of them refined
    /// before, and those of the others with a significant sample among the
    /// eight around them ([`around`], less the sample itself). Marks the
    /// samples taken as refined. Where the pass takes none of the stripe,
    /// the other two maps are not made.
    #[inline(always)]
    fn refining<S: Simd>(&mut self, simd: S, st: usize) -> [[u64; 4]; 3] {
        let row = (st + 1) * PITCH;
        let own = four(simd, &self.sig, row + 1);
        let taken = own & !four(simd, &self.coded, row + 1);
        let mut maps = [[0; 4]; 3];
        taken.store_slice(&mut maps[0]);
        if maps[0] == [0; 4] {
            return maps;
        }
        let again = four(simd, &self.refined, row + 1);
        (again | taken).store_slice(&mut self.refined[row + 1..row + 5]);
        // The columns of the groups a word before and a word after, the
        // last of the one and the first of the other being the columns
        // beside each group's first and last.
        let west = four(simd, &self.sig, row);
        let west = west | beside(simd, &self.sig, row, west);
        let east = four(simd, &self.sig, row + 2);
        let east = east | beside(simd, &self.sig, row + 2, east);
        let upright = beside(simd, &self.sig, row + 1, own);
        let column = own | upright;
        let near = upright | ((column >> 4) | (west << 60)) | ((column << 4) | (east >> 60));
        again.store_slice(&mut maps[1]);
        (near & !again).store_slice(&mut maps[2]);
        maps
    }

    /// The list a group's 64 samples at a time, 32 to a vector, closed up
    /// by a compress.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline(always)]
    fn list_by_compress<S: Simd>(&mut self, simd: S) -> Listed {
        use fearless_simd::{mask16x32, u16x32};
        let places = [places32(simd, self.w, 0), places32(simd, self.w, 32)];
        let (near, later, none) = (
            u16x32::splat(simd, 1 << CONTEXT),
            u16x32::splat(simd, 2 << CONTEXT),
            u16x32::splat(simd, 0),
        );
        let groups = self.w.div_ceil(GROUP);
        let mut at = 1;
        let mut listed = Listed::default();
        for st in (0..self.stripes).rev() {
            let [taken, again, nears] = self.refining(simd, st);
            for g in (0..groups).rev() {
                if taken[g] == 0 {
                    continue;
                }
                listed.count(taken[g], again[g], nears[g]);
                let first = u16x32::splat(simd, (4 * st * self.w + GROUP * g) as u16);
                // A half's 32 entries are stored after as many as the half
                // before it kept, which is inside the group's room.
                let room = &mut self.list[at..at + ROOM];
                let mut to = 0;
                for (h, places) in places.into_iter().enumerate() {
                    let half = |map: u64| map >> (32 * h) & 0xFFFF_FFFF;
                    let context = mask16x32::from_bitmask(simd, half(again[g])).select(later, none)
                        | mask16x32::from_bitmask(simd, half(nears[g])).select(near, none);
                    let entries = (places + first) | context;
                    let chosen = mask16x32::from_bitmask(simd, half(taken[g]));
                    entries.compress(chosen).store_slice(&mut room[to..to + 32]);
                    to += half(taken[g]).count_ones() as usize;
                }
                at += to;
            }
        }
        listed.n = at - 1;
        listed
    }

    /// The list for instruction sets without a compress: entries made 16 at
    /// a time, their contexts from the group's maps by a shuffle and a
    /// multiplication ([`contexts16`]), and closed up 8 at a time by a
    /// shuffle from a table ([`close`]).
    #[inline(always)]
    fn list_by_table<S: Simd>(&mut self, simd: S) -> Listed {
        let places = [
            places16(simd, self.w, 0),
            places16(simd, self.w, 16),
            places16(simd, self.w, 32),
            places16(simd, self.w, 48),
        ];
        let groups = self.w.div_ceil(GROUP);
        let mut at = 1;
        let mut listed = Listed::default();
        for st in (0..self.stripes).rev() {
            let [taken, again, nears] = self.refining(simd, st);
            for g in (0..groups).rev() {
                if taken[g] == 0 {
                    continue;
                }
                listed.count(taken[g], again[g], nears[g]);
                let first = u16x16::splat(simd, (4 * st * self.w + GROUP * g) as u16);
                let maps = [nears[g], again[g], nears[g], again[g]];
                let held = u64x4::from_slice(simd, &maps).to_bytes();
                // Eight entries are stored after as many as the eights
                // before them kept, which is inside the group's room.
                let room = &mut self.list[at..at + ROOM];
                let mut to = 0;
                for (q, places) in places.into_iter().enumerate() {
                    let entries = (places + first) | contexts16(simd, held, q);
                    let (low, high) = entries.split();
                    let chosen = taken[g] >> (16 * q) & 0xFFFF;
                    close(simd, low, chosen).store_slice(&mut room[to..to + 8]);
                    to += (chosen & 0xFF).count_ones() as usize;
                    close(simd, high, chosen >> 8).store_slice(&mut room[to..to + 8]);
                    to += (chosen >> 8).count_ones() as usize;
                }
                at += to;
            }
        }
        listed.n = at - 1;
        listed
    }

    /// The list of the refinement pass of a narrow block laid out as `nw`
    /// says ([`Narrow`]), as [`listed`](Self::listed) gives a list, made
    /// at the passes' level.
    #[inline(always)]
    fn listed_narrow<S: Simd>(&mut self, simd: S, nw: Narrow) -> Option<Listed> {
        if !lists(simd.level()) {
            return None;
        }
        self.list[0] = 0;
        Some(self.list_narrow(simd, nw))
    }

    /// The list of a narrow block ([`Narrow`]) as
    /// [`list_by_table`](Self::list_by_table) makes it, a word of several
    /// stripes at a time, the words last to first: the places of a word's
    /// samples from its first come from tables of their rows and columns.
    #[inline(always)]
    fn list_narrow<S: Simd>(&mut self, simd: S, nw: Narrow) -> Listed {
        let (rows, columns) = (&NARROW_ROWS[nw.l as usize], &NARROW_COLUMNS[nw.l as usize]);
        let width = u16x16::splat(simd, self.w as u16);
        let places = [0, 16, 32, 48].map(|b| {
            u16x16::from_slice(simd, &rows[b..b + 16]) * width
                + u16x16::from_slice(simd, &columns[b..b + 16])
        });
        // The samples of a word's stripes.
        let samples = 4 * stripes_per_word(nw.l) * self.w;
        let mut at = 1;
        let mut listed = Listed::default();
        for k in (1..=nw.n).rev() {
            let taken = self.sig[k] & !self.coded[k];
            if taken == 0 {
                continue;
            }
            let again = self.refined[k];
            self.refined[k] = again | taken;
            let nears = nw.near(&self.sig, k) & !again;
            listed.count(taken, again, nears);
            let first = u16x16::splat(simd, ((k - 1) * samples) as u16);
            let maps = [nears, again, nears, again];
            let held = u64x4::from_slice(simd, &maps).to_bytes();
            // Eight entries are stored after as many as the eights before
            // them kept, which is inside the word's room.
            let room = &mut self.list[at..at + ROOM];
            let mut to = 0;
            for (q, places) in places.into_iter().enumerate() {
                let entries = (places + first) | contexts16(simd, held, q);
                let (low, high) = entries.split();
                let chosen = taken >> (16 * q) & 0xFFFF;
                close(simd, low, chosen).store_slice(&mut room[to..to + 8]);
                to += (chosen & 0xFF).count_ones() as usize;
                close(simd, high, chosen >> 8).store_slice(&mut room[to..to + 8]);
                to += (chosen >> 8).count_ones() as usize;
            }
            at += to;
        }
        listed.n = at - 1;
        listed
    }

    /// Decodes the refinement pass of plane `plane` from the list of its
    /// `n` samples ([`Self::listed`]), last entry first.
    ///
    /// As in [`refinement`](Self::refinement), a sample's context is read
    /// before the decision ahead of it stores its own, and the decision
    /// hands its context on where the two are one.
    #[inline(always)]
    fn refine(&mut self, mq: &mut Mq<'_>, d: &mut Reg, cx: &mut [Cx; 19], plane: u32, n: usize) {
        let mags = &mut *self.mags;
        let mut entries = self.list[..=n].iter().rev();
        let Some(&first) = entries.next() else {
            return;
        };
        let mut entry = first;
        let mut ctx = context(entry);
        let mut was = cx[ctx];
        for &after in entries {
            let next = context(after);
            let stored = cx[next];
            let (bit, now) = mq.decide(d, was);
            cx[ctx] = now;
            let m = usize::from(entry & PLACE);
            mags[m] = mags[m].wrapping_add(bit << (plane + 1)) - (1 << plane);
            was = select_unpredictable(next == ctx, now, stored);
            ctx = next;
            entry = after;
        }
    }

    /// Decodes the refinement pass of plane `plane` as [`refine`](Self::refine)
    /// does, where its list's entries come in long runs of one context
    /// ([`Listed::in_runs`]): a run's decisions hand their context on in a
    /// register, with no context read or stored between them, and a run
    /// ends at a branch on the list alone.
    #[inline(always)]
    fn refine_runs(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        plane: u32,
        n: usize,
    ) {
        let mags = &mut *self.mags;
        let mut rest = &self.list[1..=n];
        while let Some(&first) = rest.last() {
            let run = first >> CONTEXT;
            let ctx = context(first);
            let mut was = cx[ctx];
            while let Some((&entry, before)) = rest.split_last() {
                if entry >> CONTEXT != run {
                    break;
                }
                let (bit, now) = mq.decide(d, was);
                was = now;
                let m = &mut mags[usize::from(entry & PLACE)];
                // Twice the bit less one, at the plane: the plane's bit
                // added above the half bit, which moves down a plane.
                *m = m.wrapping_add((bit << 1).wrapping_sub(1) << plane);
                rest = before;
            }
            cx[ctx] = was;
        }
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
            || self.cleanup_body(simd, mq, reg, cx),
        );
    }

    /// The body of [`cleanup_pass`](Self::cleanup_pass).
    #[inline(always)]
    fn cleanup_body<S: Simd>(
        &mut self,
        simd: S,
        mq: &mut Mq<'_>,
        reg: &mut Reg,
        cx: &mut [Cx; 19],
    ) {
        let mut d = *reg;
        // The block's columns.
        let all = u64::MAX >> (64 - self.w);
        for s in 0..self.stripes {
            // The columns empty as the stripe starts. Decoding a column
            // changes, of the columns after it in its stripe, only the next,
            // so a run of them ahead of the column being decoded is as it was.
            let empty = self.empty(simd, s) & all;
            // The first column no run has taken: a run from the stripe's
            // first column is taken before any group is looked at, and a
            // group it took whole is passed by.
            let mut from = d.run(cx[CTX_RUN], empty.trailing_ones());
            for x in (0..self.w).step_by(GROUP) {
                if from < x + GROUP {
                    from = self.cleanup(mq, &mut d, cx, s, x, empty, from);
                }
            }
        }
        *reg = d;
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

    /// The block's words, magnitudes and what reads them, for a group's
    /// decisions ([`Here`]).
    #[inline(always)]
    fn here(&mut self) -> Here<'_> {
        Here {
            words: Cell::from_mut(&mut *self.words).as_slice_of_cells(),
            mags: &mut *self.mags,
            zc: self.zc,
            w: self.w,
            stride: self.stride,
            mag: self.mag,
        }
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

    /// Significance propagation of the 16 columns from `x0` of stripe `s`.
    ///
    /// The samples to code, insignificant ones with a significant
    /// neighbour, are found together from the map, and taken one after
    /// another with no test of the samples between. One made significant
    /// adds those it gives a significant neighbour that the pass has yet to
    /// reach in the group; the groups and stripes after it find theirs once
    /// it is in the map.
    #[inline(always)]
    fn significance(&mut self, by: &mut impl Decisions, s: usize, x0: usize) -> Coded {
        let k = group(s, x0);
        let base = (s + 1) * self.stride + 1 + x0;
        let top = 4 * s * self.w + x0;
        let sig = self.sig[k];
        let free = !sig & self.inside(s, x0);
        let mut rest = around(&self.sig, k) & free;
        let mut coded = rest;
        let mut new = 0;
        let h = self.here();
        let rows = h.rows(base);
        while let Some(left) = NonZeroU64::new(rest) {
            let p = left.leading_zeros();
            rest &= !sample(p);
            let (x, r) = ((p >> 2) as usize, p & 3);
            let mut f = rows.word(x);
            let ctx = h.zc[(f >> (3 * r) & 0x1FF) as usize];
            if by.significant(ctx) != 0 {
                let neg = by.negative(rows.sign(f, x, r));
                h.mags[top + x + r as usize * h.w] = h.mag | neg << 31;
                rows.set_significant(&mut f, x, r, neg);
                rows.own[x + 1].set(f);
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
        Coded {
            coded: coded.count_ones(),
            made: new.count_ones(),
        }
    }

    /// Significance propagation of the 16 columns from `x0` of stripe `s`
    /// as [`significance`](Self::significance) decodes them, a column at a
    /// time: each of a column's rows the pass is to code is coded in turn
    /// ([`Here::propagate`]), a row made significant adding the row below
    /// it before that is looked at. The samples are coded in the same
    /// order, since what one adds lies after it.
    #[inline(always)]
    fn spread(&mut self, by: &mut impl Decisions, s: usize, x0: usize) -> Coded {
        let k = group(s, x0);
        let base = (s + 1) * self.stride + 1 + x0;
        let top = 4 * s * self.w + x0;
        let sig = self.sig[k];
        let free = !sig & self.inside(s, x0);
        let mut rest = around(&self.sig, k) & free;
        let mut coded = rest;
        let mut new = 0;
        let mut h = self.here();
        let rows = h.rows(base);
        while let Some(left) = NonZeroU64::new(rest) {
            // The column's first row.
            let p = left.leading_zeros() & !3;
            let x = (p >> 2) as usize;
            let m = top + x;
            let mut f = rows.word(x);
            macro_rules! row {
                ($r:literal) => {
                    if rest & sample(p + $r) != 0 && h.propagate::<$r>(by, rows, &mut f, x, m) {
                        new |= sample(p + $r);
                        let gained = GAINS[$r] >> p & free;
                        rest |= gained;
                        coded |= gained;
                    }
                };
            }
            row!(0);
            row!(1);
            row!(2);
            row!(3);
            rest &= !(COLUMN >> p);
            rows.own[x + 1].set(f);
        }
        self.sig[k] = sig | new;
        self.coded[k] = coded;
        Coded {
            coded: coded.count_ones(),
            made: new.count_ones(),
        }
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
        let (words, mags, w) = (&*self.words, &mut *self.mags, self.w);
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
            let m = top + (p >> 2) as usize + (p & 3) as usize * w;
            mags[m] = mags[m].wrapping_add(bit << (plane + 1)) - (1 << plane);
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
        let (mags, w) = (&mut *self.mags, self.w);
        while rest != 0 {
            let p = rest.leading_zeros();
            rest &= !sample(p);
            let m = top + (p >> 2) as usize + (p & 3) as usize * w;
            mags[m] = mags[m].wrapping_add(bits.bit() << (plane + 1)) - (1 << plane);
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
        let mut h = self.here();
        let rows = h.rows(base);
        while let Some(left) = NonZeroU64::new(rest) {
            // The column's first row.
            let p = left.leading_zeros() & !3;
            let x = (p >> 2) as usize;
            let m = top + x;
            let f = rows.word(x);
            let mut c;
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
                h.mags[m + r as usize * h.w] = h.mag | neg << 31;
                c = rows.column(x, f);
                rows.became(&mut c, x, r, neg);
                new |= sample(p + r);
                // The rows after the first significant one are coded as in
                // any column.
                if r < 1 {
                    new |= h.zero_code::<1>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
                if r < 2 {
                    new |= h.zero_code::<2>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
                if r < 3 {
                    new |= h.zero_code::<3>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
            } else {
                // The column's rows to code, as a group's first column.
                let to_code = rest << p;
                rest &= !(COLUMN >> p);
                c = rows.column(x, f);
                if to_code & sample(0) != 0 {
                    new |= h.zero_code::<0>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
                if to_code & sample(1) != 0 {
                    new |= h.zero_code::<1>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
                if to_code & sample(2) != 0 {
                    new |= h.zero_code::<2>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
                if to_code & sample(3) != 0 {
                    new |= h.zero_code::<3>(mq, d, cx, rows, &mut c, x, m) >> p;
                }
            }
            rows.put(x, c);
        }
        self.sig[k] |= new;
        from
    }

    /// The context word and the first magnitude of the first column of
    /// word `k` of the maps of a narrow block laid out as `nw` says
    /// ([`Narrow`]).
    #[inline(always)]
    fn narrow_origin(&self, nw: Narrow, k: usize) -> (usize, usize) {
        let s = (k - 1) * stripes_per_word(nw.l);
        ((s + 1) * self.stride + 1, 4 * s * self.w)
    }

    /// Significance propagation of word `k` of a narrow block's maps, as
    /// [`significance`](Self::significance) decodes a group: a sample made
    /// significant adds those it gives a significant neighbour that the
    /// pass has yet to reach in the word, in the stripe below its own too.
    #[inline(always)]
    fn significance_narrow(&mut self, by: &mut impl Decisions, nw: Narrow, k: usize) {
        let (base, top) = self.narrow_origin(nw, k);
        let sig = self.sig[k];
        let free = !sig & nw.inside(k);
        let mut rest = nw.around(&self.sig, k) & free;
        let mut coded = rest;
        let mut new = 0;
        let h = self.here();
        while rest != 0 {
            let p = rest.leading_zeros();
            rest &= !sample(p);
            let r = p & 3;
            let (i, m) = h.narrow_column(nw, base, top, p >> 2);
            let mut f = h.words[i].get();
            let ctx = h.zc[(f >> (3 * r) & 0x1FF) as usize];
            if by.significant(ctx) != 0 {
                let rows = h.rows(i);
                let neg = by.negative(rows.sign(f, 0, r));
                h.mags[m + r as usize * h.w] = h.mag | neg << 31;
                rows.set_significant(&mut f, 0, r, neg);
                rows.own[1].set(f);
                new |= sample(p);
                // A sample ahead of the pass is as free as it was when the
                // word began.
                let gained = nw.gains(p) & free;
                rest |= gained;
                coded |= gained;
            }
        }
        self.sig[k] = sig | new;
        self.coded[k] = coded;
    }

    /// Magnitude refinement of word `k` of a narrow block's maps, in plane
    /// `plane`, as [`refinement`](Self::refinement) decodes a group.
    #[inline(always)]
    fn refinement_narrow(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        nw: Narrow,
        plane: u32,
        k: usize,
    ) {
        let (base, top) = self.narrow_origin(nw, k);
        let mut rest = self.sig[k] & !self.coded[k];
        let again = self.refined[k];
        self.refined[k] = again | rest;
        if rest == 0 {
            return;
        }
        let (l, stride, w) = (nw.l, self.stride, self.w);
        let words = &*self.words;
        let mags = &mut *self.mags;
        // The context word of the word's sample `p`, and its magnitude.
        let at = move |p: u32| {
            let j = p >> 2;
            let (s, x) = ((j >> l) as usize, (j & ((1 << l) - 1)) as usize);
            (
                base + s * stride + x,
                top + (4 * s + (p & 3) as usize) * w + x,
            )
        };
        // The refinement context of the word's sample `p`: 14 for a first
        // refinement with no significant neighbour, 15 with one, and 16 for
        // a later refinement.
        let context = |p: u32| {
            let f = words[at(p).0];
            let first = 14 + usize::from(f >> (3 * (p & 3)) & NEIGHBOURS != 0);
            if again & sample(p) != 0 { 16 } else { first }
        };
        let mut p = rest.leading_zeros();
        rest &= !sample(p);
        let mut ctx = context(p);
        let mut was = cx[ctx];
        loop {
            // The sample after this one, 64 where this is the last: the
            // word's first is then read in its place, and not used.
            let after = rest.leading_zeros();
            let read = after & 63;
            rest &= !sample(read);
            let next = context(read);
            let stored = cx[next];
            let (bit, now) = mq.decide(d, was);
            cx[ctx] = now;
            let m = at(p).1;
            mags[m] = mags[m].wrapping_add(bit << (plane + 1)) - (1 << plane);
            if after == u64::BITS {
                break;
            }
            was = select_unpredictable(next == ctx, now, stored);
            p = after;
            ctx = next;
        }
    }

    /// [`refinement_narrow`](Self::refinement_narrow) from raw bits, which
    /// take no context.
    #[inline(always)]
    fn raw_refinement_narrow(&mut self, bits: &mut Raw<'_>, nw: Narrow, plane: u32, k: usize) {
        let (base, top) = self.narrow_origin(nw, k);
        let mut rest = self.sig[k] & !self.coded[k];
        self.refined[k] |= rest;
        let h = self.here();
        while rest != 0 {
            let p = rest.leading_zeros();
            rest &= !sample(p);
            let (_, m) = h.narrow_column(nw, base, top, p >> 2);
            let m = m + (p & 3) as usize * h.w;
            h.mags[m] = h.mags[m].wrapping_add(bits.bit() << (plane + 1)) - (1 << plane);
        }
    }

    /// Cleanup of word `k` of a narrow block's maps, as
    /// [`cleanup`](Self::cleanup) decodes a group.
    ///
    /// A column whose word is empty as the pass reaches it is coded in
    /// run-length mode, and with it as many of the empty columns after it
    /// in its stripe as the run-length context makes certain. Those are as
    /// they were when the stripe began: decoding a column changes, of the
    /// columns after it in its stripe, only the next, and this one is
    /// empty.
    #[inline(always)]
    fn cleanup_narrow(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [Cx; 19],
        nw: Narrow,
        k: usize,
    ) {
        let (base, top) = self.narrow_origin(nw, k);
        let mut rest = !(self.sig[k] | self.coded[k]) & nw.inside(k);
        let mut new = 0;
        let mut h = self.here();
        while rest != 0 {
            // The column's first row.
            let p = rest.leading_zeros() & !3;
            let (i, m) = h.narrow_column(nw, base, top, p >> 2);
            let f = h.words[i].get();
            let mut c;
            let rows;
            if f == 0 {
                // The empty columns from this one to its stripe's last in
                // the block.
                let x = (p >> 2 & ((1 << nw.l) - 1)) as usize;
                let mut run = 1;
                while x + run < h.w && h.words[i + run].get() == 0 {
                    run += 1;
                }
                let n = d.run(cx[CTX_RUN], run as u32);
                if n != 0 {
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
                h.mags[m + r as usize * h.w] = h.mag | neg << 31;
                rows = h.rows(i);
                c = rows.column(0, f);
                rows.became(&mut c, 0, r, neg);
                new |= sample(p + r);
                // The rows after the first significant one are coded as in
                // any column.
                if r < 1 {
                    new |= h.zero_code::<1>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
                if r < 2 {
                    new |= h.zero_code::<2>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
                if r < 3 {
                    new |= h.zero_code::<3>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
            } else {
                // The column's rows to code, as a word's first column.
                let to_code = rest << p;
                rest &= !(COLUMN >> p);
                rows = h.rows(i);
                c = rows.column(0, f);
                if to_code & sample(0) != 0 {
                    new |= h.zero_code::<0>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
                if to_code & sample(1) != 0 {
                    new |= h.zero_code::<1>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
                if to_code & sample(2) != 0 {
                    new |= h.zero_code::<2>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
                if to_code & sample(3) != 0 {
                    new |= h.zero_code::<3>(mq, d, cx, rows, &mut c, 0, m) >> p;
                }
            }
            rows.put(0, c);
        }
        self.sig[k] |= new;
    }
}

#[cfg(test)]
mod tests;
