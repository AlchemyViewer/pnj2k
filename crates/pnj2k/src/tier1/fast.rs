//! The code-block decoder for the common case: no code-block style flags,
//! at most 64x64 samples and at most [`MAX_PLANES`] bit-planes. It decodes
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
//! - **Skipping.** A column whose neighbourhood holds nothing significant
//!   costs significance propagation one test, and one with nothing
//!   significant costs refinement one; in cleanup such a column is the
//!   run-length mode.
//! - **An MQ decoder without branches.** Its registers are locals of each
//!   pass, the code register reading up to six bytes ahead, and a decision
//!   selects its sub-interval, exchange and renormalisation shift with no
//!   branch, only the refill of read-ahead bytes branching. In the
//!   high-rate blocks where Tier-1's time goes, half or more of the
//!   decisions renormalise and their symbols are close to a coin's toss,
//!   which leaves the common-path shortcut (Taubman and Marcellin, section
//!   17.1.1) mostly mispredicting.
//! - **The instruction set's bit instructions.** The passes are compiled for
//!   each instruction set level and run at the decoder's, which gives them
//!   `lzcnt` and BMI2's shifts.
//!
//! Magnitudes are held at twice their value with the half bit of the last
//! plane decoded, as the generic decoder holds them, the sign in the top
//! bit. Only the block's own area is cleared before it is decoded.

use fearless_simd::{Level, dispatch};

use super::{CTX_RUN, CTX_SIGN, CTX_UNIFORM, Faults, ZERO_CODING};
use crate::tile::Orient;

/// The most bit-planes this decoder takes: a magnitude at twice its value,
/// with its half bit, stays clear of the sign bit.
pub(crate) const MAX_PLANES: u32 = 29;

/// The largest code-block side this decoder takes.
pub(crate) const MAX_SIDE: u32 = 64;

/// The sign bit of a decoded magnitude.
pub(crate) const NEG: u32 = 1 << 31;

const fn sig(r: u32) -> u32 {
    1 << (3 * r + 4)
}

const fn refined(r: u32) -> u32 {
    1 << (24 + r)
}

const fn visited(r: u32) -> u32 {
    1 << (28 + r)
}

const SIG_ANY: u32 = sig(0) | sig(1) | sig(2) | sig(3);
const VISITED_ALL: u32 = 0xF << 28;
/// The nine-bit window less the sample itself.
const NEIGHBOURS: u32 = 0x1EF;
/// The 3x6 neighbourhood's significance bits.
const WINDOW: u32 = 0x3FFFF;

/// Zero coding contexts indexed by a row's nine-bit window, for LL and LH,
/// HL, and HH subbands.
static ZC: [[u8; 512]; 3] = window_tables();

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
static SC: [u8; 256] = sign_table();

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

/// One entry of the probability estimation table (T.800 Table C.2), for a
/// context state that holds its most probable symbol in bit 0: Qe shifted
/// to the top of the code register, and the states after a most and a
/// least probable symbol, the switch of the most probable symbol built in.
#[derive(Clone, Copy)]
struct Entry {
    qe: i64,
    nmps: u8,
    nlps: u8,
}

/// Indexed by any byte, so that no lookup needs a bounds check; states past
/// the 94 that exist are never reached.
static TABLE: [Entry; 256] = state_table();

const fn state_table() -> [Entry; 256] {
    use super::mq::STATES;
    let mut t = [Entry {
        qe: 0,
        nmps: 0,
        nlps: 0,
    }; 256];
    let mut i = 0;
    while i < 94 {
        let (qe, nmps, nlps, switch) = STATES[i >> 1];
        let mps = (i & 1) as u8;
        t[i] = Entry {
            qe: (qe as i64) << 48,
            nmps: nmps << 1 | mps,
            nlps: nlps << 1 | (mps ^ switch as u8),
        };
        i += 1;
    }
    t
}

/// The initial context states (T.800 Table D.7), most probable symbol 0.
const INITIAL: [u8; 19] = {
    let mut c = [0u8; 19];
    c[0] = 4 << 1;
    c[CTX_RUN] = 3 << 1;
    c[CTX_UNIFORM] = 46 << 1;
    c
};

/// The MQ decoder's registers (T.800 C.3): the code register `C` in the top
/// 16 bits of a 64-bit word, with up to 48 bits of the codeword read ahead
/// below it, the interval `A` at the same scale, and the count of bits read
/// ahead. They are a local of each pass, kept in registers.
#[derive(Clone, Copy)]
struct Reg {
    a: u64,
    c: u64,
    bits: u32,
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
        let (c, bits) = mq.refill(u64::from(data[0]) << 48, 0);
        let reg = Reg {
            a: 1 << 63,
            c: c << 7,
            bits: bits - 7,
        };
        (mq, reg)
    }

    /// Reads bytes into `c` until at least 41 bits lie ahead (BYTEIN). After
    /// 0xFF a byte above 0x8F is a marker, never consumed; from it on 1 bits
    /// are fed, so that the sentinel is never read past.
    #[inline(never)]
    fn refill(&mut self, mut c: u64, mut bits: u32) -> (u64, u32) {
        while bits <= 40 {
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
                c += u64::from(next) << (41 - bits);
                bits += 7;
            } else {
                c += u64::from(next) << (40 - bits);
                bits += 8;
            }
            self.pos += 1;
        }
        (c, bits)
    }

    /// Decodes one decision in the context whose state is `cx` (DECODE),
    /// without a branch on the symbol or on renormalisation: half or more
    /// of a high-rate block's decisions renormalise, and their outcome is
    /// close to a coin's toss.
    #[inline(always)]
    fn decode(&mut self, r: &mut Reg, cx: &mut u8) -> u32 {
        let state = *cx;
        let e = TABLE[usize::from(state)];
        let qe = e.qe as u64;
        let a = r.a - qe;
        // The lower sub-interval leaves C and takes Qe as the interval; the
        // upper takes Qe from C. Where the sub-interval taken is the smaller,
        // the symbols are exchanged.
        let lower = r.c < qe;
        let c = if lower { r.c } else { r.c - qe };
        let a = if lower { qe } else { a };
        let lps = lower == (r.a - qe >= qe);
        let n = a.leading_zeros();
        *cx = if lps {
            e.nlps
        } else if n != 0 {
            e.nmps
        } else {
            state
        };
        r.a = a << n;
        r.c = c << n;
        r.bits -= n;
        if r.bits < 16 {
            (r.c, r.bits) = self.refill(r.c, r.bits);
        }
        u32::from(state & 1) ^ u32::from(lps)
    }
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

impl Fast {
    /// Decodes `passes` coding passes of a block of `width` by `height`
    /// samples and `planes` bit-planes from `data`, one codeword segment
    /// ending with 0xFF 0xFF. Its samples are then read with
    /// [`row`](Self::row).
    ///
    /// The passes are compiled once for each instruction set level and run
    /// at `level`: scalar code as they are, they gain the bit instructions
    /// that come with the vector ones (`lzcnt`, and BMI2's shifts that take
    /// any register).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn decode(
        &mut self,
        level: Level,
        data: &[u8],
        width: u32,
        height: u32,
        orient: Orient,
        planes: u32,
        passes: u32,
    ) -> Faults {
        debug_assert!(width <= MAX_SIDE && height <= MAX_SIDE && planes <= MAX_PLANES);
        let (w, h) = (width as usize, height as usize);
        if self.mags.len() < w * h {
            self.mags.resize(w * h, 0);
        }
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
        let passes = passes.min(max_passes);
        let stripes = h.div_ceil(4);
        let stride = w + 2;
        self.words.clear();
        self.words.resize((stripes + 2) * stride, 0);
        // The rows of a last stripe that lie outside the block.
        let short = h % 4;
        let outside = if short == 0 {
            0
        } else {
            VISITED_ALL & !((1 << (28 + short)) - 1)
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
        dispatch!(level, _simd => b.passes(data, planes, passes));
        faults
    }

    /// The last block's row `y`: magnitudes at twice their value, with the
    /// half bit, and the sign in [`NEG`].
    pub(crate) fn row(&self, y: usize) -> &[u32] {
        let w = self.width;
        &self.mags[y * w..(y + 1) * w]
    }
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
    /// Decodes `passes` passes from `data`, the first at plane `planes - 1`.
    #[inline(always)]
    fn passes(&mut self, data: &[u8], planes: u32, passes: u32) {
        let (mut mq, mut d) = Mq::new(data);
        let mut cx = INITIAL;
        let mut plane = planes - 1;
        self.cleanup(&mut mq, &mut d, &mut cx, plane);
        let mut k = 1;
        while k < passes {
            plane -= 1;
            self.significance(&mut mq, &mut d, &mut cx, plane);
            if k + 1 >= passes {
                break;
            }
            self.refinement(&mut mq, &mut d, &mut cx, plane);
            if k + 2 >= passes {
                break;
            }
            self.cleanup(&mut mq, &mut d, &mut cx, plane);
            k += 3;
        }
    }

    /// Marks row `r` of the column at word `i` significant with sign `neg`,
    /// telling the neighbouring columns and stripes; the column's own word
    /// is `f`, held by the caller.
    #[inline(always)]
    fn set_significant(&mut self, f: &mut u32, i: usize, r: u32, neg: u32) {
        let s = self.stride;
        *f |= sig(r) | neg << (19 + r);
        self.words[i - 1] |= 1 << (3 * r + 5);
        self.words[i + 1] |= 1 << (3 * r + 3);
        if r == 0 {
            self.words[i - s - 1] |= 1 << 17;
            self.words[i - s] |= 1 << 16 | neg << 23;
            self.words[i - s + 1] |= 1 << 15;
        } else if r == 3 {
            self.words[i + s - 1] |= 1 << 2;
            self.words[i + s] |= 1 << 1 | neg << 18;
            self.words[i + s + 1] |= 1;
        }
    }

    /// Decodes row `r`'s sign, from the neighbours in `f` and the columns
    /// on either side.
    #[inline(always)]
    fn sign(
        &self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        f: u32,
        i: usize,
        r: u32,
    ) -> u32 {
        let west = self.words[i - 1];
        let east = self.words[i + 1];
        let index = (f >> (3 * r + 1) & 1)
            | (f >> (18 + r) & 1) << 1
            | (f >> (3 * r + 7) & 1) << 2
            | (f >> (20 + r) & 1) << 3
            | (f >> (3 * r + 3) & 1) << 4
            | (west >> (19 + r) & 1) << 5
            | (f >> (3 * r + 5) & 1) << 6
            | (east >> (19 + r) & 1) << 7;
        let t = u32::from(SC[index as usize]);
        mq.decode(d, &mut cx[CTX_SIGN + (t & 7) as usize]) ^ (t >> 3)
    }

    /// Zero coding of row `r` and, where it becomes significant, its sign.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn zero_code(
        &mut self,
        mq: &mut Mq<'_>,
        d: &mut Reg,
        cx: &mut [u8; 19],
        f: &mut u32,
        i: usize,
        r: u32,
        m: usize,
    ) {
        let ctx = self.zc[(*f >> (3 * r) & 0x1FF) as usize];
        if mq.decode(d, &mut cx[usize::from(ctx)]) != 0 {
            let neg = self.sign(mq, d, cx, *f, i, r);
            self.mags[m] = self.mag | neg << 31;
            self.set_significant(f, i, r, neg);
        }
    }

    #[inline(always)]
    fn significance(&mut self, mq: &mut Mq<'_>, reg: &mut Reg, cx: &mut [u8; 19], plane: u32) {
        let mut d = *reg;
        self.mag = 3 << plane;
        let w = self.w;
        for s in 0..self.stripes {
            let row = (s + 1) * self.stride + 1;
            for x in 0..w {
                let i = row + x;
                let mut f = self.words[i];
                if f & WINDOW == 0 {
                    continue;
                }
                for r in 0..4 {
                    if f & (sig(r) | visited(r)) == 0 && f >> (3 * r) & NEIGHBOURS != 0 {
                        let m = (4 * s + r as usize) * w + x;
                        self.zero_code(mq, &mut d, cx, &mut f, i, r, m);
                        f |= visited(r);
                    }
                }
                self.words[i] = f;
            }
        }
        *reg = d;
    }

    #[inline(always)]
    fn refinement(&mut self, mq: &mut Mq<'_>, reg: &mut Reg, cx: &mut [u8; 19], plane: u32) {
        let mut d = *reg;
        let half = 1u32 << plane;
        let w = self.w;
        for s in 0..self.stripes {
            let row = (s + 1) * self.stride + 1;
            for x in 0..w {
                let i = row + x;
                let mut f = self.words[i];
                if f & SIG_ANY == 0 {
                    continue;
                }
                for r in 0..4 {
                    if f & (sig(r) | visited(r)) == sig(r) {
                        let ctx = if f & refined(r) != 0 {
                            16
                        } else if f >> (3 * r) & NEIGHBOURS != 0 {
                            15
                        } else {
                            14
                        };
                        let bit = mq.decode(&mut d, &mut cx[ctx]);
                        let m = (4 * s + r as usize) * w + x;
                        self.mags[m] = self.mags[m].wrapping_add(bit << (plane + 1)) - half;
                        f |= refined(r);
                    }
                }
                self.words[i] = f;
            }
        }
        *reg = d;
    }

    #[inline(always)]
    fn cleanup(&mut self, mq: &mut Mq<'_>, reg: &mut Reg, cx: &mut [u8; 19], plane: u32) {
        let mut d = *reg;
        self.mag = 3 << plane;
        let w = self.w;
        for s in 0..self.stripes {
            let row = (s + 1) * self.stride + 1;
            let keep = if s + 1 == self.stripes {
                !VISITED_ALL | self.outside
            } else {
                !VISITED_ALL
            };
            for x in 0..w {
                let i = row + x;
                let mut f = self.words[i];
                let mut first = 0;
                if f == 0 {
                    // Run-length mode: four rows with nothing significant
                    // around them.
                    if mq.decode(&mut d, &mut cx[CTX_RUN]) == 0 {
                        continue;
                    }
                    let u = &mut cx[CTX_UNIFORM];
                    let r = mq.decode(&mut d, u) << 1;
                    let r = r | mq.decode(&mut d, u);
                    // Every neighbour is insignificant: the first sign
                    // context, no flip.
                    let neg = mq.decode(&mut d, &mut cx[CTX_SIGN]);
                    self.mags[(4 * s + r as usize) * w + x] = self.mag | neg << 31;
                    self.set_significant(&mut f, i, r, neg);
                    first = r + 1;
                }
                for r in first..4 {
                    if f & (sig(r) | visited(r)) == 0 {
                        let m = (4 * s + r as usize) * w + x;
                        self.zero_code(mq, &mut d, cx, &mut f, i, r, m);
                    }
                }
                self.words[i] = f & keep;
            }
        }
        *reg = d;
    }
}

#[cfg(test)]
mod tests;
