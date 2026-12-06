//! The HT block coder (T.814 Annex F): a code-block's coefficients coded
//! as HT sets, each a cleanup pass that codes them down to a bit-plane at
//! once, a significance propagation pass and a magnitude refinement pass
//! that code the plane below.
//!
//! An HT set codes the block over again rather than adding to the set
//! before it, so a decoder takes one. The coder makes a set for each
//! bit-plane the block could be cut at, and the allocation picks which a
//! block is written with, and how many of its passes: the cut points are
//! Part 1's, a pass apart, and each removes the squared error Part 1's
//! pass of the same place removes. What differs is the bytes: those of a
//! cut are its own set's, not a prefix of the next cut's. A later quality
//! layer adds to a block the refinement passes of the set it has, or
//! another set whole.
//!
//! Where every pass is to be kept, as in a lossless encode, only the last
//! set, a cleanup pass at the lowest bit-plane, is coded.

use super::block::{Job, Magnitude, PassOut};
use crate::codestream::block_style;
use crate::tier1::ht::tables::ENCODE;
use fearless_simd::Level;

mod fast;

/// The MEL code's exponents (T.814 Table 2), as the decoder has them
/// ([`crate::tier1::ht::MEL_E`]): a test holds the two to each other.
const MEL_E: [u32; 13] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 5];

/// A sample the cleanup pass found significant.
const SIG: u8 = 1;
/// A sample the significance propagation pass found significant.
const NEW: u8 = 2;

/// The values [`Coder::code`] keeps for each HT set of a code-block: where
/// its bytes start past the block's first, then the bytes of its cleanup
/// segment, of its refinement segment holding the significance propagation
/// pass alone, of the one holding both refinement passes, and of the
/// magnitude refinement pass's own, which a layer after the one that sent
/// the first of them adds to it: they follow one another there.
pub(crate) const SET_VALUES: usize = 5;

/// The MagSgn and SigProp byte-streams' packer (T.814 F.4): bits from each
/// byte's lowest, seven in the byte after one of 0xFF.
#[derive(Debug, Default)]
struct Forward {
    out: Vec<u8>,
    tmp: u32,
    bits: u32,
    max: u32,
}

impl Forward {
    fn clear(&mut self) {
        self.out.clear();
        self.tmp = 0;
        self.bits = 0;
        self.max = 8;
    }

    /// The low `len` bits of `v`, at most 64, the lowest first.
    #[inline]
    fn put(&mut self, mut v: u64, mut len: u32) {
        while len > 0 {
            let take = (self.max - self.bits).min(len);
            self.tmp |= ((v & ((1 << take) - 1)) as u32) << self.bits;
            self.bits += take;
            v = v.checked_shr(take).unwrap_or(0);
            len -= take;
            if self.bits == self.max {
                self.out.push(self.tmp as u8);
                self.max = if self.tmp == 0xFF { 7 } else { 8 };
                self.tmp = 0;
                self.bits = 0;
            }
        }
    }

    /// Ends the MagSgn byte-stream (termMSPacker): the last byte filled
    /// with ones, and a last byte of 0xFF left out, which a decoder
    /// supplies.
    fn finish_magsgn(&mut self) {
        if self.bits > 0 {
            self.tmp |= (0xFF << self.bits) & (0xFF >> (8 - self.max));
            if self.tmp != 0xFF {
                self.out.push(self.tmp as u8);
            }
        } else if self.max == 7 {
            self.out.pop();
        }
    }
}

/// The VLC and MagRef byte-streams' packer (T.814 F.4), which a decoder
/// reads from the last byte written back to the first: bits from each
/// byte's lowest, seven in a byte that would otherwise read 0x7F after one
/// above 0x8F.
#[derive(Debug, Default)]
struct Backward {
    out: Vec<u8>,
    tmp: u32,
    bits: u32,
    last: u32,
}

impl Backward {
    /// The VLC byte-stream: its first byte the segment's last, which holds
    /// the suffix length, and four bits of its second for the rest of it.
    fn start_vlc(&mut self) {
        self.out.clear();
        self.out.push(0xFF);
        self.tmp = 15;
        self.bits = 4;
        self.last = 0xFF;
    }

    fn start_magref(&mut self) {
        self.out.clear();
        self.tmp = 0;
        self.bits = 0;
        self.last = 0xFF;
    }

    /// The low `len` bits of `v`, the lowest first.
    #[inline]
    fn put(&mut self, mut v: u32, len: u32) {
        for _ in 0..len {
            self.tmp |= (v & 1) << self.bits;
            v >>= 1;
            self.bits += 1;
            if self.last > 0x8F && self.tmp == 0x7F {
                self.bits += 1;
            }
            if self.bits == 8 {
                self.out.push(self.tmp as u8);
                self.last = self.tmp;
                self.tmp = 0;
                self.bits = 0;
            }
        }
    }
}

/// The MEL coder and its byte-stream's packer (T.814 F.3, F.4): an adaptive
/// run-length code of the symbols, its bits from each byte's highest.
#[derive(Debug, Default)]
struct Mel {
    out: Vec<u8>,
    tmp: u32,
    /// Bits the byte in hand still takes.
    room: u32,
    k: usize,
    run: u32,
    threshold: u32,
}

impl Mel {
    fn clear(&mut self) {
        self.out.clear();
        self.tmp = 0;
        self.room = 8;
        self.k = 0;
        self.run = 0;
        self.threshold = 1;
    }

    #[inline]
    fn bit(&mut self, bit: u32) {
        self.tmp = self.tmp << 1 | bit;
        self.room -= 1;
        if self.room == 0 {
            self.out.push(self.tmp as u8);
            self.room = if self.tmp == 0xFF { 7 } else { 8 };
            self.tmp = 0;
        }
    }

    /// Codes one symbol.
    #[inline]
    fn symbol(&mut self, one: bool) {
        if one {
            self.bit(0);
            for i in (0..MEL_E[self.k]).rev() {
                self.bit(self.run >> i & 1);
            }
            self.run = 0;
            self.k = self.k.saturating_sub(1);
        } else {
            self.run += 1;
            if self.run < self.threshold {
                return;
            }
            self.bit(1);
            self.run = 0;
            self.k = (self.k + 1).min(12);
        }
        self.threshold = 1 << MEL_E[self.k];
    }

    /// Codes the `n` symbols of `symbols`, 64 at most, the first its lowest
    /// bit, as [`symbol`](Self::symbol) does one after another.
    ///
    /// The coder's state is held apart from its bytes while it codes them
    /// ([`Held`]), and their bytes go onto its own after: a push onto its
    /// `Vec`, which may grow it and so takes the coder's address, kept its
    /// state in memory, read and written on every symbol. The bytes are an
    /// array apart from the state too, which an index into them that
    /// varies would otherwise keep in memory with them. Kept out of line,
    /// where the scan for ones is no `tzcnt` that waits on its last result.
    #[inline(never)]
    fn symbols(&mut self, symbols: u64, n: u32) {
        let mut bytes = [0; HELD_BYTES];
        let mut held = Held {
            tmp: self.tmp,
            room: self.room,
            k: self.k,
            run: self.run,
            threshold: self.threshold,
            len: 0,
        };
        held.symbols(&mut bytes, symbols, n);
        self.out.extend_from_slice(&bytes[..held.len]);
        (self.tmp, self.room, self.k) = (held.tmp, held.room, held.k);
        (self.run, self.threshold) = (held.run, held.threshold);
    }
}

/// The most bytes [`Mel::symbols`] puts for a word of symbols: each of its
/// 64 symbols takes six bits at most, a one a bit of zero and the run so
/// far in five bits at most, and a zero one bit where it ends a run; 384
/// bits, of which a byte takes seven at least.
const HELD_BYTES: usize = 64;

/// A MEL coder's state held apart from its bytes' `Vec` while it codes a
/// word of symbols, with how many bytes it has put into an array of
/// [`HELD_BYTES`].
struct Held {
    tmp: u32,
    room: u32,
    k: usize,
    run: u32,
    threshold: u32,
    len: usize,
}

impl Held {
    /// The low `len` bits of `value`, fewer than 32, the highest first, as
    /// [`Mel::bit`] takes them one after another: a byte at a time, into
    /// `bytes`.
    #[inline(always)]
    fn bits(&mut self, bytes: &mut [u8; HELD_BYTES], value: u32, mut len: u32) {
        while len >= self.room {
            len -= self.room;
            let byte = self.tmp << self.room | value >> len & ((1 << self.room) - 1);
            bytes[self.len] = byte as u8;
            self.len += 1;
            self.room = if byte == 0xFF { 7 } else { 8 };
            self.tmp = 0;
        }
        self.tmp = self.tmp << len | value & ((1 << len) - 1);
        self.room -= len;
    }

    /// [`Mel::symbols`], into `bytes`.
    #[inline(always)]
    fn symbols(&mut self, bytes: &mut [u8; HELD_BYTES], mut symbols: u64, mut n: u32) {
        debug_assert!(n <= 64, "{n} symbols");
        loop {
            let zeros = symbols.trailing_zeros().min(n);
            self.zeros(bytes, zeros);
            n -= zeros;
            if n == 0 {
                return;
            }
            // A one: a bit of zero and the run so far, which is shorter
            // than its threshold, in the threshold's bits.
            let e = MEL_E[self.k];
            self.bits(bytes, self.run, e + 1);
            self.run = 0;
            self.k = self.k.saturating_sub(1);
            self.threshold = 1 << MEL_E[self.k];
            symbols = symbols.checked_shr(zeros + 1).unwrap_or(0);
            n -= 1;
        }
    }

    /// Codes `n` symbols of zero, 64 at most, as [`Mel::symbol`] does one
    /// after another, into `bytes`: a run of them is a bit of one each time
    /// it fills, and once the threshold is at its highest each time 32 more
    /// do.
    #[inline(always)]
    fn zeros(&mut self, bytes: &mut [u8; HELD_BYTES], mut n: u32) {
        loop {
            let room = self.threshold - self.run;
            if n < room {
                self.run += n;
                return;
            }
            n -= room;
            self.run = 0;
            if self.k == 12 {
                let ones = 1 + n / 32;
                self.run = n % 32;
                self.bits(bytes, (1 << ones) - 1, ones);
                return;
            }
            self.bits(bytes, 1, 1);
            self.k += 1;
            self.threshold = 1 << MEL_E[self.k];
        }
    }
}

/// A residual's U-VLC codeword (T.814 Table 3): its prefix and the
/// prefix's bits, its suffix and the suffix's, and its extension and the
/// extension's. None of them for a residual of 0.
#[inline]
fn uvlc(u: u32) -> [(u32, u32); 3] {
    match u {
        0 => [(0, 0); 3],
        1 => [(1, 1), (0, 0), (0, 0)],
        2 => [(2, 2), (0, 0), (0, 0)],
        3 | 4 => [(4, 3), (u - 3, 1), (0, 0)],
        5..=32 => [(0, 3), (u - 5, 5), (0, 0)],
        _ => [(0, 3), (28 + (u - 33) % 4, 5), ((u - 33) / 4, 4)],
    }
}

/// The squared error, in steps squared, of a coefficient whose magnitude
/// with its `frac` fraction bits is `m`, decoded down to bit-plane `plane`
/// and reconstructed at the middle of what is left: or exactly, for a
/// reversible coefficient decoded whole. As the Part 1 coder measures it.
#[inline]
fn error(m: u64, plane: u32, frac: u32, reversible: bool) -> f64 {
    if m == 0 {
        return 0.0;
    }
    let half = if reversible { 0.0 } else { 0.5 };
    let value = (m as f64 + half) / f64::from(1u32 << frac);
    let q = m.checked_shr(frac + plane).unwrap_or(0);
    if q == 0 {
        return value * value;
    }
    let middle = if reversible && plane == 0 { 0.0 } else { 0.5 };
    let d = value - (q as f64 + middle) * f64::from(plane).exp2();
    d * d
}

/// Which of a block's HT sets to code: those from the first to the last,
/// the others being ones the caller expects no layer to take; and whether
/// the last of them is coded with its two refinement passes, or as its
/// cleanup pass alone, the caller expecting no layer to take those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sets {
    pub(crate) first: u32,
    pub(crate) last: u32,
    pub(crate) refined: bool,
}

impl Sets {
    /// Every set, each with its refinement passes.
    pub(crate) const EVERY: Self = Self {
        first: 0,
        last: u32::MAX,
        refined: true,
    };
}

/// An HT code-block coder, holding its buffers between blocks.
#[derive(Debug)]
pub(crate) struct Coder {
    /// The instruction set level the passes of [`fast`] run at, for the
    /// blocks they take, or none where no block is to go to them.
    level: Option<Level>,
    /// Whether [`code`](Self::code) measures the error each cut removes.
    measured: bool,
    quick: fast::Quick,
    magsgn: Forward,
    mel: Mel,
    vlc: Backward,
    sigprop: Forward,
    magref: Backward,
    /// The exponents of the samples above a row of quads, and those of its
    /// own lower samples, a column either side of each.
    exponents: [Vec<u8>; 2],
    /// The significance patterns of the quads above, and of the row's own,
    /// a quad either side of each.
    patterns: [Vec<u8>; 2],
    /// What the passes found of each sample, a sample around the block.
    state: Vec<u8>,
    /// Each cut's bytes and the squared error it removes beyond the cut
    /// before.
    cuts: Vec<(u32, f64)>,
    /// Whether an irreversible block kept whole is chosen by coding every
    /// set, for a test to hold the two ways to each other.
    #[cfg(test)]
    every_set: bool,
}

impl Default for Coder {
    fn default() -> Self {
        Self::at(Some(Level::new()))
    }
}

/// The bits a cleanup pass is estimated to take ([`sketch`]): for
/// each significant sample beyond those of its quad's widest magnitude,
/// for each quad that holds one, and for each that holds none. Against
/// the passes coded, they come within a tenth for blocks of noise and of
/// smooth fields, and within a factor of two for the worst, a few large
/// magnitudes among small ones, whose quads' residuals they do not count.
const SKETCH_SAMPLE: f64 = 0.8;
const SKETCH_QUAD: f64 = 5.0;
const SKETCH_EMPTY: f64 = 0.25;

/// Estimates each HT set's cleanup pass without coding it: a
/// [`PassOut`] onto `passes` for each cut [`Coder::code`] would
/// give one, a set's cleanup pass with the bytes it is estimated to
/// take and the squared error it is estimated to remove beyond the set
/// before, and its refinement passes with nothing more.
///
/// Both come from how many magnitudes have each number of bits. A
/// sample significant at a plane takes about the bits that the widest
/// magnitude of its quad has above the plane, and leaves the error of
/// a value known to the plane; one not yet significant takes none, and
/// leaves its square. A quad that holds a significant sample takes a
/// codeword, and one that holds none next to nothing.
pub(crate) fn sketch<M: Magnitude>(level: Level, job: &Job<'_, M>, passes: &mut Vec<PassOut>) {
    let (w, h) = (job.width, job.height);
    if job.planes == 0 || job.passes == 0 || w == 0 || h == 0 {
        return;
    }
    // For the magnitudes of each bit length above the fraction bits:
    // how many, the bit lengths of the widest of their quads summed,
    // and the squares of their values. And how many quads have a
    // widest magnitude of each bit length.
    let narrow = M::narrow(job.data).filter(|_| job.planes + job.frac <= fast::MAX_BITS);
    let (count, widest, squares, quads) = match narrow {
        Some(data) => fast::tally(level, data, w, h, job.frac, job.reversible),
        None => tally(job),
    };
    // The least error a set so far leaves, the block's whole error before
    // the first: each set's gain is a difference of errors left, which a
    // difference from the whole error would lose in a block of many
    // planes, as `Coder::code` has it.
    let mut least: f64 = squares.iter().sum();
    let all = (w.div_ceil(2) * h.div_ceil(2)) as f64;
    let mut last_bytes = 0u32;
    for set in 0..job.planes {
        let plane = (job.planes - 1 - set) as usize;
        let (mut significant, mut magnitude_bits, mut held, mut left) = (0u32, 0u64, 0u32, 0.0);
        for bits in 0..=64 {
            if bits > plane {
                significant += count[bits];
                magnitude_bits += u64::from(widest[bits]) - u64::from(count[bits]) * plane as u64;
                held += quads[bits];
            } else {
                left += squares[bits];
            }
        }
        // A value known down to the plane lies anywhere in an interval
        // of two to the plane, and is taken for its middle.
        let interval = if plane == 0 && job.reversible {
            0.0
        } else {
            (plane as f64).exp2()
        };
        left += f64::from(significant) * interval * interval / 12.0;
        let bits = magnitude_bits as f64
            + SKETCH_SAMPLE * f64::from(significant)
            + SKETCH_QUAD * f64::from(held)
            + SKETCH_EMPTY * (all - f64::from(held));
        let bytes = ((bits / 8.0).ceil().max(0.0) as u32 + 2).max(last_bytes);
        passes.push(PassOut {
            len: bytes,
            gain: (least - left).max(0.0),
        });
        (last_bytes, least) = (bytes, least.min(left));
        if plane > 0 {
            passes.extend(
                [PassOut {
                    len: bytes,
                    gain: 0.0,
                }; 2],
            );
        }
    }
}

/// What [`sketch`] estimates a block's sets from: for the magnitudes of
/// each bit length above the fraction bits, how many there are, the bit
/// lengths of the widest of their quads summed, and the squares of their
/// values; and how many quads have a widest magnitude of each bit
/// length.
fn tally<M: Magnitude>(job: &Job<'_, M>) -> ([u32; 65], [u32; 65], [f64; 65], [u32; 65]) {
    let (w, h) = (job.width, job.height);
    let mut count = [0u32; 65];
    let mut widest = [0u32; 65];
    let mut squares = [0f64; 65];
    let mut quads = [0u32; 65];
    let unit = f64::from(1u32 << job.frac);
    let half = if job.reversible { 0.0 } else { 0.5 };
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let mut lengths = [0usize; 4];
            let mut values = [0f64; 4];
            let mut n = 0;
            for sy in y..(y + 2).min(h) {
                for sx in x..(x + 2).min(w) {
                    let m = job.data[sy * w + sx].magnitude();
                    lengths[n] = (64 - (m >> job.frac).leading_zeros()) as usize;
                    values[n] = if m == 0 {
                        0.0
                    } else {
                        (m as f64 + half) / unit
                    };
                    n += 1;
                }
            }
            let most = lengths[..n].iter().copied().max().unwrap_or(0);
            quads[most] += 1;
            for i in 0..n {
                count[lengths[i]] += 1;
                widest[lengths[i]] += most as u32;
                squares[lengths[i]] += values[i] * values[i];
            }
        }
    }
    (count, widest, squares, quads)
}

impl Coder {
    /// A coder whose blocks go to the passes of [`fast`] at `level` where
    /// those take them, or with none, to the passes here.
    pub(crate) fn at(level: Option<Level>) -> Self {
        Self {
            level,
            measured: true,
            quick: fast::Quick::default(),
            magsgn: Forward::default(),
            mel: Mel::default(),
            vlc: Backward::default(),
            sigprop: Forward::default(),
            magref: Backward::default(),
            exponents: Default::default(),
            patterns: Default::default(),
            state: Vec::new(),
            cuts: Vec::new(),
            #[cfg(test)]
            every_set: false,
        }
    }

    /// The coder, for a caller that reads of what it codes only the bytes
    /// and the sets' values, as a transcode does: it measures no error, so
    /// that every cut's gain is 0 and no slope stops it, but codes the
    /// same bytes; but for an irreversible block coded whole, which no
    /// such caller asks for, whose set it cannot choose without the error,
    /// and codes as its last.
    pub(crate) fn unmeasured(self) -> Self {
        Self {
            measured: false,
            ..self
        }
    }

    /// Codes `job` onto the end of `out`: an HT set for each bit-plane,
    /// from the highest; or, where `whole` says every pass is kept, the
    /// one set that is written, as one cut: a reversible block's last, and
    /// an irreversible one's of the cut that leaves the least error, found
    /// from the sets' errors alone where the passes of `fast` take the
    /// block and no stop may end its coding early, and otherwise with every
    /// set coded to find it. Of the sets, only those `within` names are
    /// coded, the last of them without its refinement passes where it
    /// says so. Where
    /// `layered` says the block may be written over several
    /// quality layers, each set's magnitude refinement pass is kept apart
    /// as well. Gives a [`PassOut`] for each cut onto `passes`, whose length
    /// is that of the bytes the block takes cut there, and the
    /// [`SET_VALUES`] of each of the block's sets onto `sets`, zeros for
    /// one not coded.
    ///
    /// A cut that takes as many bytes as a later one is no cut to make: it
    /// is given the bytes of the cut before it and no gain, which the next
    /// carries.
    ///
    /// Gives the least slope of a set that the job's `stop` let coding go
    /// on past, infinity where there was none: with any `stop` up to it
    /// the block is coded the same, as
    /// [`block::Coder::code`](super::block::Coder::code) says of its own.
    /// An irreversible block kept whole whose set is chosen without coding
    /// the others gives 0, a stop above which is not known to code it the
    /// same: its sets' lengths are not known. A coder made
    /// [`unmeasured`](Self::unmeasured) gives every cut a gain of 0, and
    /// infinity.
    #[expect(
        clippy::too_many_arguments,
        reason = "a block, which of its sets to code, and the three lists they go onto"
    )]
    pub(crate) fn code<M: Magnitude>(
        &mut self,
        job: &Job<'_, M>,
        whole: bool,
        within: Sets,
        layered: bool,
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
        sets: &mut Vec<u32>,
    ) -> f64 {
        // An irreversible block kept whole is coded as the set of its cut
        // of least error, which the sets' errors alone tell where the
        // passes of `fast` take it and no stop may end its coding before
        // the last set, as one that reads the sets' lengths would.
        let (w, h) = (job.width, job.height);
        #[cfg(test)]
        let by_gains = !self.every_set;
        #[cfg(not(test))]
        let by_gains = true;
        if self.measured
            && whole
            && !job.reversible
            && job.stop <= 0.0
            && by_gains
            && job.planes > 0
            && job.passes > 0
            && w > 0
            && h > 0
            && w.max(h) <= fast::SIDE
            && job.planes + job.frac <= fast::MAX_BITS
            && let Some((level, data)) = self.level.zip(M::narrow(job.data))
        {
            let block = fast::Block {
                data,
                w,
                h,
                frac: job.frac,
                reversible: false,
            };
            let vcausal = job.style & block_style::VCAUSAL != 0;
            return self.least(
                level,
                &block,
                job.planes,
                (vcausal, layered),
                out,
                passes,
                sets,
            );
        }
        // Each its own code, so that the encoder's keeps the sums it
        // needs and no test of whether to make them.
        if self.measured {
            self.code_as::<M, true>(job, whole, within, layered, out, passes, sets)
        } else {
            self.code_as::<M, false>(job, whole, within, layered, out, passes, sets)
        }
    }

    /// [`code`](Self::code), measuring the error each cut removes where
    /// `MEASURED` says.
    #[expect(
        clippy::too_many_arguments,
        reason = "a block, which of its sets to code, and the three lists they go onto"
    )]
    fn code_as<M: Magnitude, const MEASURED: bool>(
        &mut self,
        job: &Job<'_, M>,
        whole: bool,
        within: Sets,
        layered: bool,
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
        sets: &mut Vec<u32>,
    ) -> f64 {
        let (w, h) = (job.width, job.height);
        if job.planes == 0 || job.passes == 0 || w == 0 || h == 0 {
            return f64::INFINITY;
        }
        // The least slope of a set that coding went on past.
        let mut past = f64::INFINITY;
        let start = out.len();
        let first_set = sets.len();
        sets.resize(first_set + SET_VALUES * job.planes as usize, 0);
        let vcausal = job.style & block_style::VCAUSAL != 0;
        let (frac, reversible) = (job.frac, job.reversible);
        // Where every pass is kept, a reversible block is its last set,
        // exact at plane 0. An irreversible one is the cut that leaves it
        // the least error, as a Part 1 block's every pass ends at its
        // hull's last point: decoded to plane 0 each coefficient lies at
        // the middle of its step, and coefficients on a grid coarser than
        // the step, as an image decoded from an earlier encode has them,
        // lie nearer the middles of a plane above, or of a refinement pass
        // a plane or more above. Every set is coded to find it, but where
        // `code` finds it from the sets' errors alone. A coder that
        // measures no error cannot tell, and codes the last set.
        let choose = whole && !reversible && MEASURED;
        let (whole, within) = if choose {
            (false, Sets::EVERY)
        } else {
            (whole, within)
        };
        // The block as the passes of `fast` take it, where they do.
        let quick = self
            .level
            .zip(M::narrow(job.data))
            .filter(|_| w.max(h) <= fast::SIDE && job.planes + frac <= fast::MAX_BITS)
            .map(|(level, data)| {
                let block = fast::Block {
                    data,
                    w,
                    h,
                    frac,
                    reversible,
                };
                (level, block)
            });
        // The error of the block with nothing coded: the passes of `fast`
        // sum it as they read the samples for the first cleanup pass.
        let mut before: Option<f64> = match &quick {
            Some(_) => None,
            None if !MEASURED => Some(0.0),
            None => Some(
                job.data
                    .iter()
                    .map(|m| error(m.magnitude(), u32::MAX - frac, frac, reversible))
                    .sum(),
            ),
        };
        self.cuts.clear();
        let Sets {
            first,
            last,
            refined,
        } = within;
        // Each cut's bytes and the error it removes beyond the cut before,
        // a difference of the errors left, not of the errors removed: those
        // are differences from the block's whole error, which in a block of
        // many planes is past 2^53 of a low plane's gain.
        //
        // The error left after the last set's refinement passes, and the
        // bytes and error left after the last cleanup pass: none before the
        // first set, which counts from the block's whole error.
        let mut rest = None;
        let mut last_cleanup = (0u32, None);
        for set in 0..job.planes {
            let plane = job.planes - 1 - set;
            if plane > 0 && (whole || set < first) {
                self.cuts.extend([(0, 0.0); 3]);
                continue;
            }
            let at = (out.len() - start) as u32;
            let left = match &quick {
                Some((level, block)) => {
                    let (left, whole) =
                        fast::cleanup::<MEASURED>(self, *level, block, plane, before.is_none());
                    before = before.or(whole);
                    self.finish_cleanup(out);
                    left
                }
                None => self.cleanup(job, plane, out),
            };
            let cleanup = out.len() as u32 - start as u32 - at;
            let (cut, removed) = if MEASURED {
                let whole = before.expect("the error before the first cleanup pass");
                (
                    rest.unwrap_or(whole) - left,
                    last_cleanup.1.unwrap_or(whole) - left,
                )
            } else {
                (0.0, 0.0)
            };
            self.cuts.push((cleanup, cut));
            let values = &mut sets[first_set + SET_VALUES * set as usize..][..SET_VALUES];
            values[0] = at;
            values[1] = cleanup;
            // Where a plane's passes remove less error for their bytes than
            // the allocation will keep, the planes below remove less still.
            let gain = removed * job.weight;
            let bytes = f64::from(cleanup.saturating_sub(last_cleanup.0).max(1));
            let slope = gain / bytes;
            let stop = set > 0 && job.stop > 0.0 && gain > 0.0 && slope < job.stop;
            last_cleanup = (cleanup, Some(left));
            if plane == 0 || stop || set >= last && !refined {
                break;
            }
            // A set whose slope would have stopped coding here, had the
            // job's `stop` been above it.
            if set > 0 && gain > 0.0 {
                past = past.min(slope);
            }
            let found = match &quick {
                Some((level, block)) => {
                    fast::significance::<MEASURED>(self, *level, block, plane - 1, vcausal)
                }
                None if !MEASURED => {
                    self.significance(job, plane - 1, vcausal);
                    0.0
                }
                None => self.significance(job, plane - 1, vcausal),
            };
            let alone = self.sigprop_alone(out, layered);
            values[2] = alone;
            self.cuts.push((cleanup + alone, found));
            let refined = match &quick {
                Some((level, block)) => {
                    fast::refinement::<MEASURED>(self, *level, block, plane - 1)
                }
                None if !MEASURED => {
                    self.refinement(job, plane - 1);
                    0.0
                }
                None => self.refinement(job, plane - 1),
            };
            let both = self.both_refinements(out);
            values[3] = both;
            if layered {
                values[4] = self.magref_alone(out);
            }
            self.cuts.push((cleanup + both, refined));
            rest = Some(left - found - refined);
            if set >= last {
                break;
            }
        }
        if choose {
            // One cut, as the last set alone would be: the cut that leaves
            // the least error, its gain all the error it removes, and every
            // cut before it of no bytes and no gain. The gains are
            // differences of the errors left, so their sum to a cut is the
            // error it removes.
            let (mut best, mut removed, mut sum) = (0, f64::NEG_INFINITY, 0.0);
            for (i, &(_, gain)) in self.cuts.iter().enumerate() {
                sum += gain;
                if sum > removed {
                    (best, removed) = (i, sum);
                }
            }
            let len = self.cuts[best].0;
            self.cuts.truncate(best + 1);
            self.cuts.fill((0, 0.0));
            self.cuts[best] = (len, removed);
            // Its set's bytes first and alone, as a set coded alone has
            // them; the other sets' values none.
            let set = best / 3;
            let at = first_set + SET_VALUES * set;
            let values: [u32; SET_VALUES] = sets[at..at + SET_VALUES]
                .try_into()
                .expect("a set's values");
            let total = values[1..].iter().sum::<u32>() as usize;
            let begin = start + values[0] as usize;
            out.copy_within(begin..begin + total, start);
            out.truncate(start + total);
            sets[first_set..first_set + SET_VALUES * job.planes as usize].fill(0);
            sets[at..at + SET_VALUES].copy_from_slice(&values);
            sets[at] = 0;
        }
        self.push_cuts(passes);
        past
    }

    /// Puts a [`PassOut`] for each of the cuts onto `passes`: each cut
    /// that a later one does not better in bytes, and for each that one
    /// does, the bytes of the cut before and no gain, which the next
    /// carries.
    #[inline(always)]
    fn push_cuts(&self, passes: &mut Vec<PassOut>) {
        // Each cut that a later one does not better in bytes.
        let mut least = u32::MAX;
        let mut keep = [false; 3 * 64];
        for (i, &(len, _)) in self.cuts.iter().enumerate().rev() {
            if len < least {
                least = len;
                keep[i] = true;
            }
        }
        // A cut not made gives its gain to the next.
        let (mut last, mut carried) = (0u32, 0.0);
        for (i, &(len, gain)) in self.cuts.iter().enumerate() {
            carried += gain;
            if keep[i] {
                passes.push(PassOut { len, gain: carried });
                (last, carried) = (len, 0.0);
            } else {
                passes.push(PassOut {
                    len: last,
                    gain: 0.0,
                });
            }
        }
    }

    /// Codes onto `out` the one set of an irreversible `block` of `planes`
    /// bit-planes kept whole that every set coded would choose: the set of
    /// the cut that leaves the least error, with its refinement passes, as
    /// one cut that removes all of it, of contexts `vcausal` and over
    /// several layers where `layered` says, as [`code`](Self::code) does.
    /// Its cuts, every one before it of no bytes and no gain, go onto
    /// `passes`, and the values of the block's sets, none but its own, onto
    /// `sets`. Gives 0 for the least slope past: its sets' slopes are not
    /// known, and a stop above none is known to code it the same.
    ///
    /// The errors are those coding every set measures ([`fast::gains`]),
    /// made `f64` and summed in its order, so the cut is the one it
    /// chooses, ties and all. The set is then coded without measuring,
    /// which codes the same bytes. Out of line, so that the coder of every
    /// other block keeps its frame and registers.
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "a block, how it is coded, and the three lists it goes onto"
    )]
    fn least(
        &mut self,
        level: Level,
        block: &fast::Block<'_>,
        planes: u32,
        (vcausal, layered): (bool, bool),
        out: &mut Vec<u8>,
        passes: &mut Vec<PassOut>,
        sets: &mut Vec<u32>,
    ) -> f64 {
        let start = out.len();
        let first_set = sets.len();
        sets.resize(first_set + SET_VALUES * planes as usize, 0);
        let mut sums = [[0i128; 3]; fast::MOST_SETS];
        let whole = block.steps(fast::gains(level, block, planes, vcausal, &mut sums));
        // Each cut's gain, a difference of the errors left, as `code_as`
        // has it; and the cut to which they sum the most.
        let (mut best, mut removed, mut sum) = (0, f64::NEG_INFINITY, 0.0);
        let mut cut = 0;
        let mut take = |gain: f64| {
            sum += gain;
            if sum > removed {
                (best, removed) = (cut, sum);
            }
            cut += 1;
        };
        let mut rest = None;
        for (set, &[left, found, refined]) in sums.iter().take(planes as usize).enumerate() {
            let left = block.steps(left);
            take(rest.unwrap_or(whole) - left);
            if set + 1 == planes as usize {
                break;
            }
            let (found, refined) = (block.steps(found), block.steps(refined));
            take(found);
            take(refined);
            rest = Some(left - found - refined);
        }
        let set = best / 3;
        let plane = planes - 1 - set as u32;
        fast::cleanup::<false>(self, level, block, plane, false);
        self.finish_cleanup(out);
        let cleanup = (out.len() - start) as u32;
        let values = &mut sets[first_set + SET_VALUES * set..][..SET_VALUES];
        values[1] = cleanup;
        if plane > 0 {
            fast::significance::<false>(self, level, block, plane - 1, vcausal);
            values[2] = self.sigprop_alone(out, layered);
            fast::refinement::<false>(self, level, block, plane - 1);
            values[3] = self.both_refinements(out);
            if layered {
                values[4] = self.magref_alone(out);
            }
        }
        let len = match best % 3 {
            0 => cleanup,
            1 => cleanup + values[2],
            _ => cleanup + values[3],
        };
        self.cuts.clear();
        self.cuts.resize(best + 1, (0, 0.0));
        self.cuts[best] = (len, removed);
        self.push_cuts(passes);
        0.0
    }

    /// Codes the HT cleanup pass at bit-plane `plane` onto `out` (T.814
    /// F.3), and marks the samples it finds significant. Gives the squared
    /// error left after it.
    fn cleanup<M: Magnitude>(&mut self, job: &Job<'_, M>, plane: u32, out: &mut Vec<u8>) -> f64 {
        let (w, h) = (job.width, job.height);
        let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
        let shift = job.frac + plane;
        self.magsgn.clear();
        self.mel.clear();
        self.vlc.start_vlc();
        for e in &mut self.exponents {
            e.clear();
            e.resize(2 * qw + 3, 0);
        }
        for p in &mut self.patterns {
            p.clear();
            p.resize(qw + 2, 0);
        }
        self.state.clear();
        self.state.resize((w + 2) * (h + 2), 0);
        let mut left = 0.0;
        for qy in 0..qh {
            let table = &ENCODE[usize::from(qy > 0)];
            let [above, below] = &mut self.exponents;
            let [north, row] = &mut self.patterns;
            let mut west = 0u32;
            let mut qx = 0;
            while qx < qw {
                let pair = (qw - qx).min(2);
                // Each quad's residual and its samples' MagSgn values and
                // bit counts.
                let mut residual = [0u32; 2];
                let mut values = [[(0u64, 0u32); 4]; 2];
                for i in 0..pair {
                    let x = qx + i;
                    let mut rho = 0u32;
                    let mut exps = [0u32; 4];
                    let mut mags = [0u64; 4];
                    let mut signs = [0u64; 4];
                    for j in 0..4 {
                        let (sx, sy) = (2 * x + (j >> 1), 2 * qy + (j & 1));
                        if sx >= w || sy >= h {
                            continue;
                        }
                        let m = job.data[sy * w + sx];
                        left += error(m.magnitude(), plane, job.frac, job.reversible);
                        let mu = m.magnitude() >> shift;
                        if mu == 0 {
                            continue;
                        }
                        rho |= 1 << j;
                        mags[j] = mu;
                        signs[j] = u64::from(m.sign());
                        exps[j] = 64 - (2 * mu - 1).leading_zeros();
                        self.state[(sy + 1) * (w + 2) + sx + 1] = SIG;
                    }
                    let most = exps.iter().copied().max().unwrap_or(0);
                    // The predictor (T.814 Equation 5), from the exponents
                    // of the four samples above the quad and beside those.
                    let predictor = if qy > 0 && rho & (rho.wrapping_sub(1)) != 0 {
                        let around = above[2 * x..2 * x + 4].iter().copied().max().unwrap_or(0);
                        u32::from(around).saturating_sub(1).max(1)
                    } else {
                        1
                    };
                    let bound = most.max(predictor);
                    let u = bound - predictor;
                    // The whole EMB pattern: the samples that reach the
                    // bound, where it lies above the predictor.
                    let mut emb = 0;
                    if u > 0 {
                        for (j, &e) in exps.iter().enumerate() {
                            emb |= u32::from(e == most) << j;
                        }
                    }
                    let context = if qy == 0 {
                        u32::from(west & 3 != 0) | (west >> 2 & 1) << 1 | (west >> 3) << 2
                    } else {
                        let (nw, n, nf) = (
                            u32::from(north[x]),
                            u32::from(north[x + 1]),
                            u32::from(north[x + 2]),
                        );
                        (nw >> 3 | n >> 1) & 1
                            | u32::from(west & 0b1100 != 0) << 1
                            | ((n >> 3 | nf >> 1) & 1) << 2
                    };
                    let word = u32::from(table[(context << 8 | rho << 4 | emb) as usize]);
                    debug_assert!(
                        word != 0 || (context == 0 && rho == 0),
                        "no CxtVLC codeword for context {context}, pattern {rho:#x}, EMB {emb:#x}"
                    );
                    if context == 0 {
                        self.mel.symbol(rho != 0);
                    }
                    self.vlc.put(word & 0x7F, word >> 8 & 7);
                    let known = word >> 12;
                    for j in 0..4 {
                        if rho >> j & 1 != 0 {
                            let v = 2 * (mags[j] - 1) + signs[j];
                            values[i][j] = (v, bound - (known >> j & 1));
                        }
                    }
                    residual[i] = u;
                    west = rho;
                    row[x + 1] = rho as u8;
                    below[2 * x + 1] = exps[1] as u8;
                    below[2 * x + 2] = exps[3] as u8;
                }
                // The residuals (T.814 7.3.6): in the first row, a MEL
                // symbol says of two that are not 0 whether both are above
                // 2, and they are then coded from 2 up; if not, and the
                // first is above 2, the second is 1 or 2 and takes one bit.
                let both = qy == 0 && residual[0] > 0 && residual[1] > 0;
                let mut codes = [uvlc(residual[0]), uvlc(residual[1])];
                if both {
                    let above_two = residual[0] > 2 && residual[1] > 2;
                    self.mel.symbol(above_two);
                    if above_two {
                        codes = [uvlc(residual[0] - 2), uvlc(residual[1] - 2)];
                    } else if residual[0] > 2 {
                        codes[1] = [(residual[1] - 1, 1), (0, 0), (0, 0)];
                    }
                }
                for part in 0..3 {
                    for code in &codes {
                        self.vlc.put(code[part].0, code[part].1);
                    }
                }
                for quad in &values[..pair] {
                    for &(v, bits) in quad {
                        self.magsgn.put(v, bits);
                    }
                }
                qx += 2;
            }
            // Every quad of the row wrote its own.
            self.exponents.swap(0, 1);
            self.patterns.swap(0, 1);
        }
        self.finish_cleanup(out);
        left
    }

    /// Ends the cleanup pass's three byte-streams and puts its segment on
    /// `out` (T.814 F.4): the MagSgn bytes, the MEL bytes, the VLC bytes
    /// from the last written, and the suffix length in the last two bytes.
    fn finish_cleanup(&mut self, out: &mut Vec<u8>) {
        self.magsgn.finish_magsgn();
        let (mel, vlc) = (&mut self.mel, &mut self.vlc);
        // Any run in hand (termMEL).
        if mel.run > 0 {
            mel.bit(1);
        }
        // The two streams' last bytes are one where their bits agree
        // (termMELandVLCPackers).
        let mel_tmp = mel.tmp << mel.room;
        let mel_mask = (0xFF << mel.room) & 0xFF;
        let vlc_mask = 0xFF >> (8 - vlc.bits);
        if mel_mask | vlc_mask != 0 {
            let fuse = mel_tmp | vlc.tmp;
            if ((fuse ^ mel_tmp) & mel_mask) | ((fuse ^ vlc.tmp) & vlc_mask) == 0 && fuse != 0xFF {
                mel.out.push(fuse as u8);
            } else {
                mel.out.push(mel_tmp as u8);
                vlc.out.push(vlc.tmp as u8);
            }
        }
        let from = out.len();
        out.extend_from_slice(&self.magsgn.out);
        out.extend_from_slice(&mel.out);
        out.extend(vlc.out.iter().rev());
        let suffix = mel.out.len() + vlc.out.len();
        let len = out.len();
        debug_assert!(len - from >= 2 && len - from < 65535 && (2..=4079).contains(&suffix));
        // The second-last byte's high four bits are the VLC bit-stream's
        // first, and never all ones: the packer begins as after a byte
        // above 0x8F, so the bit after three ones is a stuffed 0, and a
        // byte it shares with the MEL's is not 0xFF. So no suffix length
        // makes a marker of the two bytes that hold it.
        debug_assert!(
            out[len - 2] >> 4 != 15,
            "a VLC byte-stream that begins with four ones"
        );
        out[len - 1] = (suffix >> 4) as u8;
        out[len - 2] = out[len - 2] & 0xF0 | (suffix & 15) as u8;
    }

    /// Codes the HT significance propagation pass at bit-plane `plane`
    /// (T.814 7.4) into its packer: for each sample not significant that
    /// has a significant neighbour, whether it is at this plane, and, after
    /// each four columns, the signs of those that are. Gives the squared
    /// error it removes.
    fn significance<M: Magnitude>(&mut self, job: &Job<'_, M>, plane: u32, vcausal: bool) -> f64 {
        let (w, h) = (job.width, job.height);
        let stride = w + 2;
        let shift = job.frac + plane;
        self.sigprop.clear();
        let mut removed = 0.0;
        for y0 in (0..h).step_by(4) {
            for x0 in (0..w).step_by(4) {
                let mut signs = 0u64;
                let mut count = 0;
                for x in x0..(x0 + 4).min(w) {
                    for y in y0..(y0 + 4).min(h) {
                        let i = (y + 1) * stride + x + 1;
                        if self.state[i] != 0 {
                            continue;
                        }
                        let s = &self.state;
                        let mut around = s[i - stride - 1] | s[i - stride] | s[i - stride + 1];
                        around |= s[i - 1] | s[i + 1];
                        // A stripe's last row takes nothing from the next
                        // where contexts are vertically causal.
                        if !(vcausal && y % 4 == 3) {
                            around |= s[i + stride - 1] | s[i + stride] | s[i + stride + 1];
                        }
                        if around == 0 {
                            continue;
                        }
                        let m = job.data[y * w + x];
                        let bit = m.magnitude() >> shift & 1;
                        self.sigprop.put(bit, 1);
                        if bit != 0 {
                            self.state[i] = NEW;
                            signs |= u64::from(m.sign()) << count;
                            count += 1;
                            let mag = m.magnitude();
                            removed += error(mag, plane + 1, job.frac, job.reversible)
                                - error(mag, plane, job.frac, job.reversible);
                        }
                    }
                }
                self.sigprop.put(signs, count);
            }
        }
        removed
    }

    /// Codes the HT magnitude refinement pass at bit-plane `plane` (T.814
    /// 7.5) into its packer: the bit at this plane of each sample the
    /// cleanup pass found significant. Gives the squared error it removes.
    fn refinement<M: Magnitude>(&mut self, job: &Job<'_, M>, plane: u32) -> f64 {
        let (w, h) = (job.width, job.height);
        let stride = w + 2;
        let shift = job.frac + plane;
        self.magref.start_magref();
        let mut removed = 0.0;
        for y0 in (0..h).step_by(4) {
            for x in 0..w {
                for y in y0..(y0 + 4).min(h) {
                    if self.state[(y + 1) * stride + x + 1] != SIG {
                        continue;
                    }
                    let mag = job.data[y * w + x].magnitude();
                    self.magref.put((mag >> shift & 1) as u32, 1);
                    removed += error(mag, plane + 1, job.frac, job.reversible)
                        - error(mag, plane, job.frac, job.reversible);
                }
            }
        }
        removed
    }

    /// Puts on `out` the refinement segment that holds the significance
    /// propagation pass alone (termSPPacker), and gives its length. The
    /// packer is left as it was, for the segment that holds both passes.
    ///
    /// A decoder reads the bits past a segment's end as zeros, so a last
    /// byte of none but zeros is left out: but not where `layered` says a
    /// later packet may put the magnitude refinement pass's bytes after
    /// these, which would then be read in its place.
    fn sigprop_alone(&self, out: &mut Vec<u8>, layered: bool) -> u32 {
        let from = out.len();
        let sp = &self.sigprop;
        out.extend_from_slice(&sp.out);
        let mut after_ff = sp.max == 7;
        if sp.tmp != 0 || layered && sp.bits > 0 {
            out.push(sp.tmp as u8);
            after_ff = sp.tmp == 0xFF;
        }
        // No segment ends in 0xFF.
        if after_ff {
            out.push(0);
        }
        (out.len() - from) as u32
    }

    /// Puts on `out` the refinement segment that holds both refinement
    /// passes (termSPandMRPackers), and gives its length: the SigProp
    /// bytes, then the MagRef bytes from the last written, the two streams'
    /// last bytes one where their bits agree.
    fn both_refinements(&self, out: &mut Vec<u8>) -> u32 {
        let from = out.len();
        let (sp, mr) = (&self.sigprop, &self.magref);
        out.extend_from_slice(&sp.out);
        // The bits of the SigProp stream's byte in hand, and the bit
        // stuffed after 0xFF.
        let sp_mask = 0xFF >> (8 - sp.bits) | (1 << sp.max) & 0x80;
        let mr_mask = 0xFF >> (8 - mr.bits);
        let mut apart = None;
        if sp_mask | mr_mask != 0 {
            let fuse = sp.tmp | mr.tmp;
            if ((fuse ^ sp.tmp) & sp_mask) | ((fuse ^ mr.tmp) & mr_mask) == 0 {
                out.push(fuse as u8);
            } else {
                out.push(sp.tmp as u8);
                apart = Some(mr.tmp as u8);
            }
        }
        out.extend(apart);
        out.extend(mr.out.iter().rev());
        (out.len() - from) as u32
    }

    /// Puts on `out` the magnitude refinement pass's bytes alone, and
    /// gives their length: a codeword segment that, after the one of
    /// [`sigprop_alone`](Self::sigprop_alone) in an earlier packet, makes
    /// with it a refinement segment of both passes (T.814 B.3). Each
    /// stream ends within its own bytes, read from its own end of them.
    fn magref_alone(&self, out: &mut Vec<u8>) -> u32 {
        let from = out.len();
        let mr = &self.magref;
        if mr.bits > 0 {
            out.push(mr.tmp as u8);
        }
        out.extend(mr.out.iter().rev());
        (out.len() - from) as u32
    }
}

#[cfg(test)]
mod tests;
