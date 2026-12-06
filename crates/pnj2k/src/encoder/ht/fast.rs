//! The HT block coder's passes for the blocks most are: magnitudes of 32
//! bits, at most [`SIDE`] samples a side and [`MAX_BITS`] bits deep. They
//! put into the packers what the passes of [`super`] put, bit for bit, and
//! measure the same error, by other means.
//!
//! A packer stuffs a bit after some bytes, so it takes its bits a byte at
//! a time at best. Here a pass's bits go one after another into a word
//! and from there into bytes, 32 at a time, with nothing stuffed
//! ([`Raw`]); when the pass is over they are stuffed into the packer,
//! seven bytes at a time where none of the seven is one a bit follows.
//!
//! The cleanup pass takes a row of quads in three steps, so that no step
//! waits on what another keeps. Sixteen samples at once, it makes ready
//! each sample's exponent and the value its magnitude and sign are coded
//! as, and each quad's bound and residual; and for the whole row, as
//! words of four bits a quad, which samples are significant, which reach
//! their quad's bound, and the quads' contexts. The quads are then coded
//! into the VLC bit-stream, a pair's codewords and residuals together,
//! their MEL symbols going into a word that the MEL coder takes when the
//! row is done: below the first row, where a pair's residuals take no MEL
//! symbol, sixteen quads at once but for a lookup each; in the first, one
//! by one. Last, the bits each sample has in the MagSgn bit-stream are
//! made sixteen samples at once and put two quads, or one, at a time.
//!
//! The significance propagation and magnitude refinement passes read no
//! sample. Which samples are significant, which have the plane's bit set
//! and which are negative are words of bits, one for each row, a bit a
//! column. Which samples a pass codes is worked out for the four rows of
//! a stripe as words, every column at once; the stripe's bits are then
//! turned column by column, sixteen columns to a word, and go out a group
//! of four columns at a time.
//!
//! The squared error a cleanup pass leaves, and for a block's first the
//! error with nothing coded, is summed in integers as the pass reads the
//! samples, sixteen at once, and so is the same whatever order it is
//! summed in: the square of twice a sample's distance from what it
//! decodes to, with its fraction bits, is a whole number. What a refinement pass removes
//! comes from sums of its samples' bits and how many they are, the same
//! whole number with no square taken.

use fearless_simd::prelude::*;
use fearless_simd::{
    Level, dispatch, f32x16, i32x16, mask32x16, u8x64, u32x4, u32x8, u32x16, u64x8,
};

use super::{Backward, Coder, Forward};
use crate::tier1::ht::tables::ENCODE;

/// The most samples a side of a block these passes take has.
pub(super) const SIDE: usize = 64;

/// The most bits a magnitude these passes take has, fraction bits and
/// all: twice it, less one, is then a whole number a float converts.
pub(super) const MAX_BITS: u32 = 30;

/// The sign of a magnitude.
const NEG: u32 = 1 << 31;

/// A word of bits for each row of a block, a bit a column.
type Rows = [u64; SIDE];

/// A block these passes take.
#[derive(Clone, Copy)]
pub(super) struct Block<'a> {
    /// Magnitudes, the sign in their top bit, row after row.
    pub(super) data: &'a [u32],
    pub(super) w: usize,
    pub(super) h: usize,
    /// Fraction bits below plane 0 in each magnitude.
    pub(super) frac: u32,
    pub(super) reversible: bool,
}

impl Block<'_> {
    /// Twice the middle of what a sample decodes to at `plane`, in units
    /// of that plane: 1, but that a reversible sample decoded whole is
    /// exact.
    fn middle(&self, plane: u32) -> u32 {
        u32::from(!(self.reversible && plane == 0))
    }

    /// Twice the half step a sample's value lies above its magnitude.
    fn half(&self) -> u32 {
        u32::from(!self.reversible)
    }

    /// The squared error of `sum`, squares of twice a distance with its
    /// fraction bits, in steps squared.
    pub(super) fn steps(&self, sum: i128) -> f64 {
        sum as f64 * 0.5f64.powi(2 * self.frac as i32 + 2)
    }

    /// What samples that had nothing decoded and are now known to have
    /// bit-plane `plane` set and none above it remove, in squares of twice
    /// a distance with fraction bits: of `count` samples whose magnitudes
    /// sum to `magnitudes`. Every one decodes to the same value, twice
    /// which is `decoded`. Of a sample twice whose value is v, the squares
    /// differ by v * v - (v - decoded) * (v - decoded), which is decoded *
    /// (2 * v - decoded): the samples' values summed say what they remove.
    #[inline(always)]
    fn found(&self, plane: u32, (magnitudes, count): (i128, i128)) -> i128 {
        let values = 2 * magnitudes + count * i128::from(self.half());
        let decoded = i128::from(2 + self.middle(plane)) << (self.frac + plane);
        decoded * (2 * values - count * decoded)
    }

    /// What a magnitude refinement pass at bit-plane `plane` removes, in
    /// squares of twice a distance with fraction bits: of the samples it
    /// refines, the sum of their bits from the plane's down and how many
    /// they are, `all`, and the same of those with the plane's bit, `ones`.
    ///
    /// A significant sample was known down to the plane above, and is now
    /// known down to this one. Its bits above the plane's are in what it
    /// decoded to and in what it decodes to: with twice the others and the
    /// half step as e, and the plane's bit as b, in units of the plane it
    /// lay e - 2 * over from the first and lies e - (2 * b + here) from
    /// the second. The squares of the two differ by their difference times
    /// their sum, (2 * b + here - 2 * over) * (2 * e - 2 * over - 2 * b -
    /// here): for the samples of each b, their e summed say what the pass
    /// removes.
    #[inline(always)]
    fn refined(&self, plane: u32, all: (i128, i128), ones: (i128, i128)) -> i128 {
        let unit = 1i128 << (self.frac + plane);
        let half = i128::from(self.half());
        let (over, here) = (
            2 * i128::from(self.middle(plane + 1)),
            i128::from(self.middle(plane)),
        );
        let removed = |b: i128, (below, count): (i128, i128)| {
            let e = 2 * below + count * half;
            (2 * b + here - over) * unit * (2 * e - count * (over + 2 * b + here) * unit)
        };
        let zeros = (all.0 - ones.0, all.1 - ones.1);
        removed(0, zeros) + removed(1, ones)
    }
}

/// The bits of a pass, one after another with none stuffed.
#[derive(Debug, Default)]
pub(super) struct Raw {
    bytes: Vec<u8>,
}

impl Raw {
    /// Begins a pass that puts `most` bits at most.
    fn begin(&mut self, most: usize) -> Put<'_> {
        let bytes = most / 8 + 24;
        if self.bytes.len() < bytes {
            self.bytes.resize(bytes, 0);
        }
        Put {
            bytes: &mut self.bytes,
            at: 0,
            hold: 0,
            held: 0,
        }
    }

    /// The 57 bits or more from bit `at`.
    #[inline(always)]
    fn from(&self, at: usize) -> u64 {
        let (eight, _) = self.bytes[at >> 3..]
            .split_first_chunk::<8>()
            .expect("eight bytes past the bits");
        u64::from_le_bytes(*eight) >> (at & 7)
    }
}

/// A pass's bits as they are put into a [`Raw`]: apart from it, so that
/// a pass holds what it puts with in registers, where a write to the
/// bytes is not taken for a write to it.
struct Put<'a> {
    bytes: &'a mut [u8],
    /// The bytes written.
    at: usize,
    /// The bits not yet a whole byte, fewer than eight, the first the
    /// lowest.
    hold: u64,
    held: u32,
}

impl Put<'_> {
    /// The low `len` bits of `bits`, at most 32, which has none above
    /// them.
    #[inline(always)]
    fn put(&mut self, bits: u32, len: u32) {
        self.put_wide(bits.into(), len);
    }

    /// The low `len` bits of `bits`, at most 56, which has none above
    /// them. Every put writes eight bytes from the last whole one, and
    /// so none waits on whether a word has filled.
    #[inline(always)]
    fn put_wide(&mut self, bits: u64, len: u32) {
        self.hold |= bits << self.held;
        self.held += len;
        self.bytes[self.at..self.at + 8].copy_from_slice(&self.hold.to_le_bytes());
        self.at += (self.held >> 3) as usize;
        self.hold >>= self.held & !7;
        self.held &= 7;
    }

    /// Ends the bits, and gives how many there are: the bytes hold them
    /// with zeros after.
    fn end(self) -> usize {
        self.bytes[self.at..self.at + 8].copy_from_slice(&self.hold.to_le_bytes());
        self.bytes[self.at + 8..self.at + 16].fill(0);
        8 * self.at + self.held as usize
    }
}

/// Whether any of the low seven bytes of `word` is zero.
#[inline(always)]
fn has_zero(word: u64) -> bool {
    const ONES: u64 = 0x0101_0101_0101_0101;
    let seven = word | 0xFF << 56;
    seven.wrapping_sub(ONES) & !seven & (ONES << 7) != 0
}

/// Gives the packer `to`, which holds nothing, the `bits` bits of `raw`,
/// as [`Forward::put`] would take them: seven bytes at a time where none
/// of them is 0xFF.
fn stuff_forward(to: &mut Forward, raw: &Raw, bits: usize) {
    let (mut at, mut after_ff) = (0, false);
    loop {
        let left = bits - at;
        let word = raw.from(at);
        if !after_ff && left >= 56 && !has_zero(!word) {
            to.out.extend_from_slice(&word.to_le_bytes()[..7]);
            at += 56;
            continue;
        }
        let n = if after_ff { 7 } else { 8 };
        if left < n {
            to.tmp = (word & ((1 << left) - 1)) as u32;
            to.bits = left as u32;
            to.max = n as u32;
            return;
        }
        let byte = (word & ((1 << n) - 1)) as u8;
        to.out.push(byte);
        after_ff = byte == 0xFF;
        at += n;
    }
}

/// Gives the packer `to`, which has no bits in hand, the `bits` bits of
/// `raw`, as [`Backward::put`] would take them: seven bytes at a time
/// where none of them has its low seven bits all set.
fn stuff_backward(to: &mut Backward, raw: &Raw, bits: usize) {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let mut at = 0;
    loop {
        let left = bits - at;
        let word = raw.from(at);
        if left >= 56 && !has_zero(!(word | HIGH)) {
            to.out.extend_from_slice(&word.to_le_bytes()[..7]);
            to.last = (word >> 48) as u32 & 0xFF;
            at += 56;
            continue;
        }
        // Seven bits make a byte where they are all set after a byte
        // above 0x8F.
        if left >= 7 && to.last > 0x8F && word & 0x7F == 0x7F {
            to.out.push(0x7F);
            to.last = 0x7F;
            at += 7;
        } else if left >= 8 {
            to.out.push(word as u8);
            to.last = word as u32 & 0xFF;
            at += 8;
        } else {
            to.tmp = (word & ((1 << left) - 1)) as u32;
            to.bits = left as u32;
            return;
        }
    }
}

/// A residual's U-VLC codeword (T.814 Table 3) below 33, which has no
/// extension: its prefix in the low three bits and the prefix's bits in
/// the two above, then its suffix in five and the suffix's bits.
static RESIDUAL: [u16; 33] = residuals();

const fn residuals() -> [u16; 33] {
    let mut table = [0u16; 33];
    let mut u = 1;
    while u < 33 {
        let (prefix, bits, suffix, more) = match u {
            1 => (1, 1, 0, 0),
            2 => (2, 2, 0, 0),
            3 | 4 => (4, 3, u - 3, 1),
            _ => (0, 3, u - 5, 5),
        };
        table[u] = (prefix | bits << 3 | suffix << 5 | more << 10) as u16;
        u += 1;
    }
    table
}

/// What these passes keep between them.
#[derive(Debug)]
pub(super) struct Quick {
    magsgn: Raw,
    vlc: Raw,
    sigprop: Raw,
    magref: Raw,
    /// The samples the last cleanup pass found significant.
    significant: Rows,
    /// Those the last significance propagation pass found.
    found: Rows,
}

impl Default for Quick {
    fn default() -> Self {
        Self {
            magsgn: Raw::default(),
            vlc: Raw::default(),
            sigprop: Raw::default(),
            magref: Raw::default(),
            significant: [0; SIDE],
            found: [0; SIDE],
        }
    }
}

/// The samples of `data`, `w` to a row, that have a bit of `pattern`
/// set.
#[inline(always)]
fn rows<S: Simd>(simd: S, data: &[u32], w: usize, pattern: u32) -> Rows {
    let zero = u32x16::splat(simd, 0);
    let of = u32x16::splat(simd, pattern);
    let mut rows = [0; SIDE];
    for (row, word) in data.chunks(w).zip(&mut rows) {
        let (sixteens, rest) = row.as_chunks::<16>();
        for (i, samples) in sixteens.iter().enumerate() {
            let set = (u32x16::from_slice(simd, samples) & of).simd_ne(zero);
            *word |= set.to_bitmask() << (16 * i);
        }
        for (i, &sample) in rest.iter().enumerate() {
            *word |= u64::from(sample & pattern != 0) << (16 * sixteens.len() + i);
        }
    }
    rows
}

/// The square of twice the distance, with its fraction bits, of `sample`
/// from what it decodes to where its magnitude is known down to bit
/// `shift`: nothing, or the middle of what is left, which `middle` is
/// twice of in units of that bit. `half` is twice the half step its
/// value lies above its magnitude.
#[inline(always)]
fn square(sample: u32, shift: u32, half: u32, middle: u32) -> u64 {
    let magnitude = sample & !NEG;
    let known = magnitude >> shift;
    let decoded = if known == 0 {
        0
    } else {
        (2 * known + middle) << shift
    };
    let distance = u64::from((2 * magnitude + half).abs_diff(decoded));
    distance * distance
}

/// The sum of [`square`] over the samples of `data`, `w` to a row.
#[inline(always)]
fn squares<S: Simd>(simd: S, data: &[u32], w: usize, shift: u32, half: u32, middle: u32) -> i128 {
    let mut sums = Squares::new(simd);
    let mut rest = 0u128;
    for row in data.chunks(w) {
        let (sixteens, last) = row.as_chunks::<16>();
        for samples in sixteens {
            sums.add(simd, u32x16::from_slice(simd, samples), shift, half, middle);
        }
        for &sample in last {
            rest += u128::from(square(sample, shift, half, middle));
        }
    }
    (sums.total(simd) + rest) as i128
}

/// Sums of [`square`] over sixteen samples at a time: of the squares' low
/// halves and of their high halves, which 4096 of them do not carry out
/// of.
struct Squares<S: Simd> {
    small: u64x8<S>,
    large: u64x8<S>,
}

impl<S: Simd> Squares<S> {
    #[inline(always)]
    fn new(simd: S) -> Self {
        Self {
            small: u64x8::splat(simd, 0),
            large: u64x8::splat(simd, 0),
        }
    }

    /// Adds the squares of `samples`, as [`square`] gives them.
    #[cfg_attr(not(debug_assertions), inline(always))]
    fn add(&mut self, simd: S, samples: u32x16<S>, shift: u32, half: u32, middle: u32) {
        let zero = u32x16::splat(simd, 0);
        let low = u64x8::splat(simd, 0xFFFF_FFFF);
        let magnitude = samples & u32x16::splat(simd, !NEG);
        let known = magnitude >> shift;
        let decoded = known
            .simd_ne(zero)
            .select((known + known + u32x16::splat(simd, middle)) << shift, zero);
        let value = magnitude + magnitude + u32x16::splat(simd, half);
        let distance = value.max(decoded) - value.min(decoded);
        let (first, second) = simd.widening_mul_u32x16(distance, distance);
        self.small += (first & low) + (second & low);
        self.large += (first >> 32) + (second >> 32);
    }

    /// The squares added, all summed.
    #[inline(always)]
    fn total(&self, simd: S) -> u128 {
        (u128::from(simd.reduce_sum_u64x8(self.large)) << 32)
            + u128::from(simd.reduce_sum_u64x8(self.small))
    }
}

/// The sum of the bits `keep` of the samples of `data`, `w` to a row, that
/// `of` has, and how many those are.
#[inline(always)]
fn sum<S: Simd>(simd: S, data: &[u32], w: usize, of: &Rows, keep: u32) -> (i128, i128) {
    let zero = u32x16::splat(simd, 0);
    // The lower halves of what is kept and the upper, which 256 samples
    // to a lane do not carry out of.
    let (mut low, mut high) = (zero, zero);
    let (mut rest, mut count) = (0u64, 0);
    for (row, &of) in data.chunks(w).zip(of) {
        if of == 0 {
            continue;
        }
        count += of.count_ones();
        let (sixteens, last) = row.as_chunks::<16>();
        for (i, samples) in sixteens.iter().enumerate() {
            let kept = u32x16::from_slice(simd, samples) & u32x16::splat(simd, keep);
            let kept = mask32x16::from_bitmask(simd, of >> (16 * i) & 0xFFFF).select(kept, zero);
            low += kept & u32x16::splat(simd, 0xFFFF);
            high += kept >> 16;
        }
        for (i, &sample) in last.iter().enumerate() {
            if of >> (16 * sixteens.len() + i) & 1 != 0 {
                rest += u64::from(sample & keep);
            }
        }
    }
    let sum = (u64::from(simd.reduce_sum_u32x16(high)) << 16)
        + u64::from(simd.reduce_sum_u32x16(low))
        + rest;
    (sum.into(), count.into())
}

/// What [`sketch`](super::sketch) estimates a block's sets from, for
/// magnitudes these passes take, `w` to a row with `frac` fraction bits:
/// for the magnitudes of each bit length above the fraction bits, how
/// many there are, the bit lengths of the widest of their quads summed,
/// and the squares of their values in steps squared; and how many quads
/// have a widest magnitude of each bit length. The squares are summed in
/// integers, twice a value with its fraction bits being a whole number.
pub(super) fn tally(
    level: Level,
    data: &[u32],
    w: usize,
    h: usize,
    frac: u32,
    reversible: bool,
) -> ([u32; 65], [u32; 65], [f64; 65], [u32; 65]) {
    dispatch!(level, simd => tally_at(simd, data, w, h, frac, reversible))
}

/// The bit lengths of `magnitudes` above `frac` fraction bits: the
/// exponents, as floats, of the numbers with each bit that has a one above
/// it cleared, which keep their top bit and round to no power of two
/// above it.
#[cfg_attr(not(debug_assertions), inline(always))]
fn lengths<S: Simd>(simd: S, magnitudes: u32x16<S>, frac: u32) -> u32x16<S> {
    let bias = u32x16::splat(simd, 126);
    let above = magnitudes >> frac;
    let top: i32x16<S> = (above & !(above >> 1)).bitcast();
    let float: u32x16<S> = f32x16::float_from(top).bitcast();
    (float >> 23).max(bias) - bias
}

/// [`tally`], at a level: two rows of sixteen samples at a time, eight
/// quads, whose bit lengths, quads' widest and squares are made at once;
/// then for each bit length the block has, the samples of it are counted
/// and their quads' widest and squares added to its sums by masks. The
/// sums are whole numbers, so the same whatever order they are added in.
#[inline(always)]
fn tally_at<S: Simd>(
    simd: S,
    data: &[u32],
    w: usize,
    h: usize,
    frac: u32,
    reversible: bool,
) -> ([u32; 65], [u32; 65], [f64; 65], [u32; 65]) {
    let data = &data[..w * h];
    let half = u32::from(!reversible);
    let zero = u32x16::splat(simd, 0);
    let magnitude = u32x16::splat(simd, !NEG);
    // The widest magnitude: the bit lengths the block may have, and
    // whether 4096 squares of its values fit 64 bits.
    let (sixteens, rest) = data.as_chunks::<16>();
    let mut most = zero;
    for samples in sixteens {
        most = most.max(u32x16::from_slice(simd, samples) & magnitude);
    }
    let most = rest
        .iter()
        .fold(simd.reduce_max_u32x16(most), |a, &s| a.max(s & !NEG));
    let longest = (32 - (most >> frac).leading_zeros()) as usize;
    let narrow = 2 * u64::from(most) + u64::from(half) < 1 << 25;
    let none64 = u64x8::splat(simd, 0);
    let low32 = u64x8::splat(simd, 0xFFFF_FFFF);
    let mut counts = [0u32; 33];
    let mut quads = [0u32; 33];
    let mut widths = [zero; 33];
    let mut lower_halves = [none64; 33];
    let mut upper_halves = [none64; 33];
    let half = u32x16::splat(simd, half);
    for y in (0..h).step_by(2) {
        let upper = &data[y * w..][..w];
        let lower = data.get((y + 1) * w..(y + 2) * w);
        for at in (0..w).step_by(16) {
            let n = (w - at).min(16);
            let valid = mask32x16::from_bitmask(simd, (1 << n) - 1);
            let first = sixteen(simd, &upper[at..]) & magnitude;
            let (second, under) = match lower {
                Some(row) => (sixteen(simd, &row[at..]) & magnitude, valid),
                None => (zero, zero.simd_ne(zero)),
            };
            let (above, below) = (lengths(simd, first, frac), lengths(simd, second, frac));
            // Each quad's widest, and each sample's quad's.
            let (left, right) = above.max(below).split();
            let (even, odd) = left.deinterleave(right);
            let quad = even.max(odd);
            let (left, right) = quad.interleave(quad);
            let widest = left.combine(right);
            let in_quads = (1u64 << n.div_ceil(2)) - 1;
            // Twice each value, and its square.
            let first = first.simd_ne(zero).select(first + first + half, zero);
            let second = second.simd_ne(zero).select(second + second + half, zero);
            let firsts = simd.widening_mul_u32x16(first, first);
            let seconds = simd.widening_mul_u32x16(second, second);
            for length in 0..=longest {
                let at_length = u32x16::splat(simd, length as u32);
                let (up, down) = (
                    valid & above.simd_eq(at_length),
                    under & below.simd_eq(at_length),
                );
                let (ups, downs) = (up.to_bitmask(), down.to_bitmask());
                if ups | downs == 0 {
                    continue;
                }
                counts[length] += ups.count_ones() + downs.count_ones();
                let of_quads = quad.simd_eq(u32x8::splat(simd, length as u32)).to_bitmask();
                quads[length] += (of_quads & in_quads).count_ones();
                widths[length] += up.select(widest, zero) + down.select(widest, zero);
                let (up0, up1) = up.widen();
                let (down0, down1) = down.widen();
                let squares = [
                    up0.select(firsts.0, none64),
                    up1.select(firsts.1, none64),
                    down0.select(seconds.0, none64),
                    down1.select(seconds.1, none64),
                ];
                if narrow {
                    lower_halves[length] += (squares[0] + squares[1]) + (squares[2] + squares[3]);
                } else {
                    for square in squares {
                        lower_halves[length] += square & low32;
                        upper_halves[length] += square >> 32;
                    }
                }
            }
        }
    }
    let (mut count, mut widest, mut squares, mut quad) =
        ([0u32; 65], [0u32; 65], [0f64; 65], [0u32; 65]);
    let steps = 0.5f64.powi(2 * frac as i32 + 2);
    for length in 0..=longest {
        count[length] = counts[length];
        quad[length] = quads[length];
        widest[length] = simd.reduce_sum_u32x16(widths[length]);
        let sum = (u128::from(simd.reduce_sum_u64x8(upper_halves[length])) << 32)
            + u128::from(simd.reduce_sum_u64x8(lower_halves[length]));
        squares[length] = sum as f64 * steps;
    }
    (count, widest, squares, quad)
}

/// Codes the HT cleanup pass at bit-plane `plane` (T.814 F.3) into the
/// coder's packers, as [`Coder::cleanup`] does but for ending them, and
/// gives the squared error left after it; and, where `before` asks for
/// it, the squared error of the block with nothing coded. Both are in
/// steps squared, and 0 unless `MEASURED`.
pub(super) fn cleanup<const MEASURED: bool>(
    coder: &mut Coder,
    level: Level,
    block: &Block<'_>,
    plane: u32,
    before: bool,
) -> (f64, Option<f64>) {
    coder.mel.clear();
    let (magsgn_bits, vlc_bits, left, whole) =
        dispatch!(level, simd => cleanup_at::<_, MEASURED>(simd, coder, block, plane, before));
    // The sums as a pass of their own makes them.
    if MEASURED && cfg!(debug_assertions) {
        let (data, w, half) = (block.data, block.w, block.half());
        let (shift, middle) = (block.frac + plane, block.middle(plane));
        let sums = dispatch!(level, simd => (
            squares(simd, data, w, shift, half, middle),
            squares(simd, data, w, 31, half, 0),
        ));
        assert_eq!(left, sums.0, "the error a cleanup pass leaves");
        assert!(!before || whole == sums.1, "the error of the block");
    }
    let Coder {
        quick, magsgn, vlc, ..
    } = coder;
    magsgn.clear();
    stuff_forward(magsgn, &quick.magsgn, magsgn_bits);
    // The VLC byte-stream's first four bits are the raw bits' first.
    vlc.start_vlc();
    (vlc.tmp, vlc.bits) = (0, 0);
    stuff_backward(vlc, &quick.vlc, vlc_bits);
    (block.steps(left), before.then(|| block.steps(whole)))
}

/// The bits of `even` in the even places of a word and those of `odd`
/// in the odd ones.
#[inline(always)]
fn interleave(even: u64, odd: u64) -> u128 {
    let spread = |bits: u64| {
        let mut bits = u128::from(bits);
        bits = (bits | bits << 32) & 0x0000_0000_FFFF_FFFF_0000_0000_FFFF_FFFF;
        bits = (bits | bits << 16) & 0x0000_FFFF_0000_FFFF_0000_FFFF_0000_FFFF;
        bits = (bits | bits << 8) & 0x00FF_00FF_00FF_00FF_00FF_00FF_00FF_00FF;
        bits = (bits | bits << 4) & 0x0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F;
        bits = (bits | bits << 2) & 0x3333_3333_3333_3333_3333_3333_3333_3333;
        (bits | bits << 1) & 0x5555_5555_5555_5555_5555_5555_5555_5555
    };
    spread(even) | spread(odd) << 1
}

/// The contexts of a row of quads (T.814 Equations 1 and 2), four bits
/// a quad as their significance patterns `row` are: in the first row
/// from the quad to the left, below it from that quad's second column
/// and the samples above, which `north` has the patterns of.
#[inline(always)]
fn contexts(top: bool, north: u128, row: u128) -> u128 {
    const ONES: u128 = 0x1111_1111_1111_1111_1111_1111_1111_1111;
    if top {
        let west = row << 4;
        ((west | west >> 1) & ONES) | (west >> 2 & ONES) << 1 | (west >> 3 & ONES) << 2
    } else {
        // A quad's lower samples, the first column's and the second's.
        let (first, second) = (north >> 1 & ONES, north >> 3 & ONES);
        let west = ((row >> 2 | row >> 3) & ONES) << 4;
        (second << 4 | first) | west << 1 | (second | first >> 4) << 2
    }
}

/// The sixteen samples a row begins with, or those it has and zeros.
#[cfg_attr(not(debug_assertions), inline(always))]
fn sixteen<S: Simd>(simd: S, row: &[u32]) -> u32x16<S> {
    if let Some(sixteen) = row.first_chunk::<16>() {
        u32x16::from_slice(simd, sixteen)
    } else {
        let mut sixteen = [0u32; 16];
        sixteen[..row.len()].copy_from_slice(row);
        u32x16::from_slice(simd, &sixteen)
    }
}

/// The four bits of each of the sixteen quads of `word`, the first the
/// lowest, a lane each.
#[cfg_attr(not(debug_assertions), inline(always))]
fn nibbles<S: Simd>(simd: S, word: u64) -> u32x16<S> {
    const SHIFTS: [u32; 16] = [0, 4, 8, 12, 16, 20, 24, 28, 0, 4, 8, 12, 16, 20, 24, 28];
    let halves = u32x8::splat(simd, word as u32).combine(u32x8::splat(simd, (word >> 32) as u32));
    (halves >> u32x16::from_slice(simd, &SHIFTS)) & u32x16::splat(simd, 15)
}

/// The U-VLC codewords (T.814 Table 3) of pairs of residuals below 33,
/// the first of each pair in `first` and the second in `second`, as a
/// row of quads below the first codes them: both prefixes and then both
/// suffixes, as bits and how many there are.
#[cfg_attr(not(debug_assertions), inline(always))]
fn residual_pairs<S: Simd>(simd: S, first: u32x8<S>, second: u32x8<S>) -> (u32x8<S>, u32x8<S>) {
    let (a, b) = (uvlc_parts(simd, first), uvlc_parts(simd, second));
    let prefixes = a[1] + b[1];
    let bits = a[0] | b[0] << a[1] | a[2] << prefixes | b[2] << (prefixes + a[3]);
    (bits, prefixes + a[3] + b[3])
}

/// Of residuals below 33, their U-VLC codewords' prefixes, the prefixes'
/// bits, their suffixes and the suffixes' bits, as [`RESIDUAL`] has them.
#[cfg_attr(not(debug_assertions), inline(always))]
fn uvlc_parts<S: Simd>(simd: S, u: u32x8<S>) -> [u32x8<S>; 4] {
    let (zero, one) = (u32x8::splat(simd, 0), u32x8::splat(simd, 1));
    let (three, four, five) = (
        u32x8::splat(simd, 3),
        u32x8::splat(simd, 4),
        u32x8::splat(simd, 5),
    );
    // 1 and 2 are their own prefixes; 3 and 4 a prefix of 4 and a bit of
    // suffix, and the rest no prefix bits set and five of suffix.
    let some = u.simd_ge(three);
    let long = u.simd_ge(five);
    let prefix = some.select(long.select(zero, four), u);
    let suffix = some.select(u - long.select(five, three), zero);
    let suffix_bits = some.select(long.select(five, one), zero);
    [prefix, u.min(three), suffix, suffix_bits]
}

/// Of samples whose magnitudes are coded down to bit `shift`: which are
/// significant, their exponents, and the values they are coded as.
#[cfg_attr(not(debug_assertions), inline(always))]
fn ready<S: Simd>(simd: S, sample: u32x16<S>, shift: u32) -> (mask32x16<S>, u32x16<S>, u32x16<S>) {
    let zero = u32x16::splat(simd, 0);
    let one = u32x16::splat(simd, 1);
    let bias = u32x16::splat(simd, 126);
    let magnitude = (sample & u32x16::splat(simd, !NEG)) >> shift;
    let on = magnitude.simd_ne(zero);
    let twice = magnitude + magnitude;
    // The exponent (T.814 7.3.2), the bits of twice the magnitude less
    // one: the exponent of the number as a float, of a number that keeps
    // its top bit and rounds to no power of two above it.
    let most = on.select(twice - one, zero);
    let top: i32x16<S> = (most & !(most >> 1)).bitcast();
    let float: u32x16<S> = f32x16::float_from(top).bitcast();
    let exponent = (float >> 23).max(bias) - bias;
    // Twice the magnitude less one, and the sign.
    (on, exponent, twice - one - one + (sample >> 31))
}

/// Each quad's bound and residual among the sixteen samples of a row of
/// quads from `$at`, into `$bounds` and `$residuals`, from whether each
/// sample of its upper row (`$on`) and its lower (`$under`) is significant
/// and their exponents (`$exponent` and `$deeper`), and the exponents
/// `$above` of the row above; and in `$rows` the significant samples of
/// each row, and in `$reach` those that reach their quad's bound where it
/// lies above the predictor, the whole EMB pattern.
///
/// [`cleanup_at`] writes it out in place where debug assertions are off,
/// as in release builds, and calls the function `quad_bounds`, which holds
/// it alone, where they are on, as it does `magsgn_sixteen!`: at the
/// scalar fallback it took 0.14 MB of [`cleanup_at`]'s frame, which with
/// `magsgn_sixteen`'s below it passed half a Windows main thread's stack
/// once `fearless_simd` 1.3 gave an unoptimised build's vector operations
/// more stack.
macro_rules! quad_bounds {
    (
        $simd:expr, $at:expr, $on:expr, $exponent:expr, $under:expr, $deeper:expr,
        $above:expr, $bounds:expr, $residuals:expr, $rows:expr, $reach:expr, $zero:expr,
        $one:expr, $none:expr
    ) => {
        // The largest exponent of each quad.
        let (left, right) = $exponent.max($deeper).split();
        let (even, odd) = left.deinterleave(right);
        let most = even.max(odd);
        // The predictor (T.814 Equation 5): for a quad of more than one
        // significant sample, one less than the largest exponent of the
        // four samples above it and beside those, and 1 at least.
        let near = u32x16::from_slice($simd, &$above[$at..$at + 16])
            .max(u32x16::from_slice($simd, &$above[$at + 2..$at + 18]));
        let (left, right) = near.split();
        let (even, odd) = left.deinterleave(right);
        let around = even.max(odd).max(u32x8::splat($simd, 2)) - 1;
        let ones = $on.select($one, $zero) + $under.select($one, $zero);
        let (left, right) = ones.split();
        let (even, odd) = left.deinterleave(right);
        let several = ((even + odd) >> 1).simd_ne($none);
        let predictor = several.select(around, u32x8::splat($simd, 1));
        let bound = most.max(predictor);
        let residual = bound - predictor;
        bound.store_slice(&mut $bounds[$at / 2..$at / 2 + 8]);
        residual.store_slice(&mut $residuals[$at / 2..$at / 2 + 8]);
        // Each of a quad's columns, with its largest exponent, and every
        // bit where it has a residual.
        let (left, right) = most.interleave(most);
        let most = left.combine(right);
        let over = residual
            .simd_ne($none)
            .select(u32x8::splat($simd, u32::MAX), $none);
        let (left, right) = over.interleave(over);
        let over = left.combine(right);
        $rows[0] |= $on.to_bitmask() << $at;
        $rows[1] |= $under.to_bitmask() << $at;
        let reaches = $exponent.simd_eq(most).select(over, $zero).simd_ne($zero);
        $reach[0] |= reaches.to_bitmask() << $at;
        let reaches = $deeper.simd_eq(most).select(over, $zero).simd_ne($zero);
        $reach[1] |= reaches.to_bitmask() << $at;
    };
}

/// `quad_bounds!` alone, for an unoptimised build ([`cleanup_at`]).
#[cfg(debug_assertions)]
fn quad_bounds<S: Simd>(
    simd: S,
    at: usize,
    (on, exponent, under, deeper): (mask32x16<S>, u32x16<S>, mask32x16<S>, u32x16<S>),
    above: &[u32; SIDE + 20],
    (bounds, residuals): (&mut [u32; SIDE / 2], &mut [u32; SIDE / 2]),
    (rows, reach): (&mut [u64; 2], &mut [u64; 2]),
    (zero, one, none): (u32x16<S>, u32x16<S>, u32x8<S>),
) {
    quad_bounds!(
        simd, at, on, exponent, under, deeper, above, *bounds, *residuals, *rows, *reach, zero,
        one, none
    );
}

/// Puts the MagSgn bits of the sixteen samples of a row of quads from
/// column `$at` of a block `$w` wide into `$magsgn`: of the quads'
/// `$bounds`, the top bits their codewords tell (`$tolds`) and the
/// `$values` the samples are coded as, those of the significant samples,
/// `$upper` and `$under` of the quads' upper and lower rows; `$fields`,
/// `$quads` and `$counts` are the row's room to lay them out in, and
/// `$skip` ends the sixteen early.
///
/// [`cleanup_at`] writes it out in place where debug assertions are off,
/// as in release builds, which so code it as they did, and calls the
/// function `magsgn_sixteen`, which holds it alone, where they are on: an
/// unoptimised build gives every vector operation inlined into a function
/// stack of its own, and at the scalar fallback, whose vectors are arrays,
/// this took 0.17 MB of [`cleanup_at`]'s frame, which with
/// [`Squares::add`]'s below it then passed half a Windows main thread's
/// stack.
macro_rules! magsgn_sixteen {
    (
        $simd:expr, $at:expr, $w:expr, $upper:expr, $under:expr, $zero:expr, $one:expr,
        $bounds:expr, $tolds:expr, $values:expr, $fields:expr, $quads:expr, $counts:expr,
        $magsgn:expr, $skip:tt
    ) => {
        let first = $at / 2;
        let bound = u32x8::from_slice($simd, &$bounds[first..first + 8]);
        let (left, right) = bound.interleave(bound);
        let bound = left.combine(right);
        let told = u32x8::from_slice($simd, &$tolds[first..first + 8]);
        let bit = u32x8::splat($simd, 1);
        let (left, right) = (told & bit).interleave(told >> 2 & bit);
        let above = bound - left.combine(right);
        let (left, right) = (told >> 1 & bit).interleave(told >> 3);
        let below = bound - left.combine(right);
        let above = mask32x16::from_bitmask($simd, $upper).select(above, $zero);
        let below = mask32x16::from_bitmask($simd, $under).select(below, $zero);
        let [uppers, unders] = $values;
        let value = u32x16::from_slice($simd, &uppers[$at..$at + 16]) & (($one << above) - $one);
        let other = u32x16::from_slice($simd, &unders[$at..$at + 16]) & (($one << below) - $one);
        // Each quad's four together, where they come to 56 bits at
        // most, as a quad's samples of a block well above its last
        // plane do: a column's two, and then the quad's two columns.
        let (left, right) = (above + below).split();
        let (firsts, seconds) = left.deinterleave(right);
        let lengths = firsts + seconds;
        if lengths.simd_le(u32x8::splat($simd, 56)).all_true() {
            let (value, other, above) = (value.widen(), other.widen(), above.widen());
            let columns = (value.0 | other.0 << above.0, value.1 | other.1 << above.1);
            let (first, second) = columns.0.deinterleave(columns.1);
            let (low, high) = firsts.widen();
            let quad = first | second << low.combine(high);
            let n = ($w - $at).min(16).div_ceil(2);
            // Two quads together where those come to 56 bits as well.
            let (left, right) = lengths.split();
            let (firsts, seconds) = left.deinterleave(right);
            let both = firsts + seconds;
            if both.simd_le(u32x4::splat($simd, 56)).all_true() {
                let (left, right) = quad.split();
                let (first, second) = left.deinterleave(right);
                let (low, high) = firsts.widen();
                (first | second << low.combine(high)).store_slice(&mut $quads[..4]);
                both.store_slice(&mut $counts[..4]);
                for q in 0..n.div_ceil(2) {
                    $magsgn.put_wide($quads[q], $counts[q]);
                }
            } else {
                quad.store_slice(&mut $quads);
                lengths.store_slice(&mut $counts);
                for q in 0..n {
                    $magsgn.put_wide($quads[q], $counts[q]);
                }
            }
            $skip;
        }
        value.store_slice(&mut $fields[0]);
        above.store_slice(&mut $fields[1]);
        other.store_slice(&mut $fields[2]);
        below.store_slice(&mut $fields[3]);
        for x in (0..($w - $at).min(16)).step_by(2) {
            let samples = [
                ($fields[0][x], $fields[1][x]),
                ($fields[2][x], $fields[3][x]),
                ($fields[0][x + 1], $fields[1][x + 1]),
                ($fields[2][x + 1], $fields[3][x + 1]),
            ];
            let all = samples[0].1 + samples[1].1 + samples[2].1 + samples[3].1;
            if all <= 56 {
                let (mut bits, mut len) = (0, 0);
                for (value, more) in samples {
                    bits |= u64::from(value) << len;
                    len += more;
                }
                $magsgn.put_wide(bits, len);
            } else {
                for (value, bits) in samples {
                    $magsgn.put(value, bits);
                }
            }
        }
    };
}

/// `magsgn_sixteen!` alone, for an unoptimised build ([`cleanup_at`]).
#[cfg(debug_assertions)]
#[expect(
    clippy::too_many_arguments,
    reason = "a sixteen of a row of quads, what it is coded from, and where"
)]
fn magsgn_sixteen<S: Simd>(
    simd: S,
    at: usize,
    w: usize,
    (upper, under): (u64, u64),
    (zero, one): (u32x16<S>, u32x16<S>),
    (bounds, tolds, values): (&[u32; SIDE / 2], &[u32; SIDE / 2], &[[u32; SIDE]; 2]),
    (fields, quads, counts): (&mut [[u32; 16]; 4], &mut [u64; 8], &mut [u32; 8]),
    magsgn: &mut Put<'_>,
) {
    magsgn_sixteen!(
        simd, at, w, upper, under, zero, one, bounds, tolds, values, *fields, *quads, *counts,
        magsgn, return
    );
}

/// The cleanup pass at bit-plane `plane`: its bits into the coder's raw
/// MagSgn and VLC bit-streams, of which it gives how many each has, and
/// its symbols into the MEL coder; and, where `MEASURED`, the sum of the
/// [`square`] of each sample, the error it leaves, which it takes as it
/// reads them, and where `before` asks for it the same sum with nothing
/// decoded.
///
/// Its vector helpers ([`Squares::add`], [`sixteen`], [`ready`],
/// [`nibbles`], [`residual_pairs`], [`uvlc_parts`]) are inlined only where
/// debug assertions are off, as in release builds, and its MagSgn bits
/// (`magsgn_sixteen!`) and its quads' bounds (`quad_bounds!`) written out
/// in place only there: an unoptimised build gives each inlined copy stack
/// of its own, and with them inlined this kernel's frame was 0.6 MB at
/// SSE2 and SSE4.2, over half the 1 MB a Windows main thread has, and with
/// the MagSgn bits in place 0.44 MB at the scalar fallback, whose vectors
/// are arrays.
#[inline(always)]
fn cleanup_at<S: Simd, const MEASURED: bool>(
    simd: S,
    coder: &mut Coder,
    block: &Block<'_>,
    plane: u32,
    before: bool,
) -> (usize, usize, i128, i128) {
    let Block { data, w, h, .. } = *block;
    let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
    let shift = block.frac + plane;
    let (half, middle) = (block.half(), block.middle(plane));
    let (mut squares, mut whole) = (Squares::new(simd), Squares::new(simd));
    let Coder { quick, mel, .. } = coder;
    let Quick {
        magsgn,
        vlc,
        significant,
        ..
    } = quick;
    // A sample has 31 bits at most, and a quad a codeword of seven and a
    // residual of eight.
    let mut magsgn = magsgn.begin(32 * w * h);
    let mut vlc = vlc.begin(16 * qw * qh + 4);
    // The four bits the VLC byte-stream begins with, beside the suffix
    // length.
    vlc.put(15, 4);
    let (zero, one) = (u32x16::splat(simd, 0), u32x16::splat(simd, 1));
    let none = u32x8::splat(simd, 0);
    // The exponents of the row of samples above a row of quads and of
    // its own lower samples, a column of none before the first and
    // zeros after the last.
    let mut lines = [[0u32; SIDE + 20]; 2];
    // The values the samples of the quads' two rows are coded as; each
    // quad's bound, the most bits a sample of it has, and its residual,
    // the bound less the predictor; and the samples whose top bit a
    // quad's codeword tells, which the quads' loop leaves for their bits.
    let mut values = [[0u32; SIDE]; 2];
    let mut bounds = [0u32; SIDE / 2];
    let mut residuals = [0u32; SIDE / 2];
    let mut tolds = [0u32; SIDE / 2];
    // Below the first row, for sixteen quads, what each quad's codeword is
    // looked up by and what is looked up; and for each pair of them the
    // bits it puts in the VLC bit-stream and how many.
    let (mut indices, mut words) = ([0u32; 16], [0u32; 16]);
    let mut codes = [[0u32; 8]; 2];
    // The significance patterns of the row of quads above.
    let mut north = 0u128;
    *significant = [0; SIDE];
    for qy in 0..qh {
        let table = &ENCODE[usize::from(qy > 0)];
        let [first, second] = &mut lines;
        let (above, below) = if qy % 2 == 0 {
            (&*first, second)
        } else {
            (&*second, first)
        };
        let upper = &data[2 * qy * w..][..w];
        let lower = (2 * qy + 1 < h).then(|| &data[(2 * qy + 1) * w..][..w]);
        // The samples that are significant, and those that reach their
        // quad's bound where it lies above the predictor, the whole EMB
        // pattern, in the quads' upper row and its lower.
        let (mut rows, mut reach) = ([0u64; 2], [0u64; 2]);
        for i in 0..w.div_ceil(16) {
            let at = 16 * i;
            let samples = sixteen(simd, &upper[at..]);
            if MEASURED {
                squares.add(simd, samples, shift, half, middle);
                if before {
                    whole.add(simd, samples, 31, half, 0);
                }
            }
            let (on, exponent, value) = ready(simd, samples, shift);
            let (under, deeper, other) = match lower {
                Some(row) => {
                    let samples = sixteen(simd, &row[at..]);
                    if MEASURED {
                        squares.add(simd, samples, shift, half, middle);
                        if before {
                            whole.add(simd, samples, 31, half, 0);
                        }
                    }
                    ready(simd, samples, shift)
                }
                None => (zero.simd_ne(zero), zero, zero),
            };
            // Sixteen of each, which past a row's last sample are of no
            // magnitude.
            value.store_slice(&mut values[0][at..at + 16]);
            other.store_slice(&mut values[1][at..at + 16]);
            deeper.store_slice(&mut below[at + 1..at + 17]);
            #[cfg(not(debug_assertions))]
            quad_bounds!(
                simd, at, on, exponent, under, deeper, above, bounds, residuals, rows, reach, zero,
                one, none
            );
            #[cfg(debug_assertions)]
            quad_bounds(
                simd,
                at,
                (on, exponent, under, deeper),
                above,
                (&mut bounds, &mut residuals),
                (&mut rows, &mut reach),
                (zero, one, none),
            );
        }
        significant[2 * qy] = rows[0];
        if lower.is_some() {
            significant[2 * qy + 1] = rows[1];
        }
        // A quad's samples run down its first column and then its
        // second.
        let patterns = interleave(rows[0], rows[1]);
        let reaches = interleave(reach[0], reach[1]);
        let around = contexts(qy == 0, north, patterns);
        north = patterns;
        // The row's MEL symbols, the first the lowest bit, and how many
        // they are: one for a quad with nothing around it and one for a
        // pair of the first row, 48 at most. The MEL coder takes them when
        // the row is done, so that the quads do not wait on it.
        let (mut symbols, mut count) = (0u64, 0u32);
        // Sixteen quads at a time, whose four bits each are a word.
        for from in (0..qw).step_by(16) {
            let to = (from + 16).min(qw);
            let mut pattern = (patterns >> (4 * from)) as u64;
            let mut reaching = (reaches >> (4 * from)) as u64;
            let mut context = (around >> (4 * from)) as u64;
            if qy > 0 {
                // Below the first row a pair's residuals take no MEL
                // symbol and their codewords depend on nothing else: what
                // the quads' codewords are looked up by, their symbols,
                // and each pair's codewords and residuals together are
                // made sixteen quads at once, but for the lookups, one a
                // quad; and a pair's bits then take a put.
                let n = to - from;
                if (pattern | context) & (u64::MAX >> (64 - 4 * n)) == 0 {
                    count += n as u32;
                    continue;
                }
                let quads = mask32x16::from_bitmask(simd, (1 << n) - 1);
                let rho = nibbles(simd, pattern);
                let context = nibbles(simd, context);
                let index = (context << 8) | (rho << 4) | nibbles(simd, reaching);
                quads.select(index, zero).store_slice(&mut indices);
                let quiet = (quads & context.simd_eq(zero)).to_bitmask();
                let (bits, more) = taken(rho.simd_ne(zero).to_bitmask(), quiet);
                symbols |= u64::from(bits) << count;
                count += more;
                // The lookups alone one by one; past the last quad, of
                // none.
                for (word, &index) in words.iter_mut().zip(&indices) {
                    *word = u32::from(table[index as usize]);
                }
                let word = u32x16::from_slice(simd, &words);
                (word >> 12).store_slice(&mut tolds[from..from + 16]);
                let (left, right) = (word & u32x16::splat(simd, 0x7F)).split();
                let (first_code, second_code) = left.deinterleave(right);
                let (left, right) = ((word >> 8) & u32x16::splat(simd, 7)).split();
                let (first_bits, second_bits) = left.deinterleave(right);
                let (left, right) = u32x16::from_slice(simd, &residuals[from..from + 16]).split();
                let (first, second) = left.deinterleave(right);
                let (bits, lengths) = residual_pairs(simd, first, second);
                // A pair's two codewords and then its residuals', 30 bits
                // at most.
                let both = first_bits + second_bits;
                let code = first_code | second_code << first_bits | bits << both;
                code.store_slice(&mut codes[0]);
                (both + lengths).store_slice(&mut codes[1]);
                for pair in 0..n.div_ceil(2) {
                    vlc.put(codes[0][pair], codes[1][pair]);
                }
                continue;
            }
            let mut qx = from;
            while qx < to {
                // A quad with no significant sample and none around it is
                // a MEL symbol of zero and nothing else: it has no
                // codeword, no residual and no magnitude. So are the pairs
                // of a run of them, which most of a block's quads are in
                // at a plane well above its last. A run of none is passed
                // over as any other is, with no branch taken on it.
                let empty = ((pattern | context).trailing_zeros() as usize / 4).min(to - qx) & !1;
                count += empty as u32;
                qx += empty;
                if qx >= to {
                    break;
                }
                // Fewer than sixteen of them, and so not every bit the
                // words have.
                let past = 4 * empty as u32;
                (pattern, reaching, context) = (pattern >> past, reaching >> past, context >> past);
                let pair = (to - qx).min(2);
                let mut residual = [0u32; 2];
                // The pair's bits in the VLC bit-stream: the quads'
                // codewords and then their residuals, 30 at most.
                let (mut code, mut length) = (0u64, 0u32);
                for (i, residual) in residual.iter_mut().enumerate().take(pair) {
                    let quad = qx + i;
                    let (rho, emb) = (pattern as u32 & 15, reaching as u32 & 15);
                    let around = context as u32 & 7;
                    let word = u32::from(table[(around << 8 | rho << 4 | emb) as usize]);
                    symbols |= u64::from(around == 0 && rho != 0) << count;
                    count += u32::from(around == 0);
                    code |= u64::from(word & 0x7F) << length;
                    length += word >> 8 & 7;
                    tolds[quad] = word >> 12;
                    *residual = residuals[quad];
                    (pattern, reaching, context) = (pattern >> 4, reaching >> 4, context >> 4);
                }
                // The residuals (T.814 7.3.6): in the first row, a MEL
                // symbol says of two that are not 0 whether both are above
                // 2, and they are then coded from 2 up; if not, and the
                // first is above 2, the second is 1 or 2 and takes one bit.
                let both = qy == 0 && residual[0] > 0 && residual[1] > 0;
                let above_two = both && residual[0] > 2 && residual[1] > 2;
                symbols |= u64::from(above_two) << count;
                count += u32::from(both);
                let less = if above_two { 2 } else { 0 };
                let [first, mut second] =
                    residual.map(|u| u32::from(RESIDUAL[(u - less) as usize]));
                if both && !above_two && residual[0] > 2 {
                    // One bit and no suffix.
                    second = (residual[1] - 1) | 1 << 3;
                }
                // Both quads' prefixes, then their suffixes: 16 bits at
                // most.
                let prefixes = [first >> 3 & 3, second >> 3 & 3];
                let suffixes = first >> 5 & 31 | (second >> 5 & 31) << (first >> 10);
                let bits = first & 7
                    | (second & 7) << prefixes[0]
                    | suffixes << (prefixes[0] + prefixes[1]);
                code |= u64::from(bits) << length;
                length += prefixes[0] + prefixes[1] + (first >> 10) + (second >> 10);
                vlc.put_wide(code, length);
                qx += 2;
            }
        }
        mel.symbols(symbols, count);
        // The bits each sample has in the MagSgn bit-stream: its quad's
        // bound, less one where the codeword tells its top bit, and none
        // where it is not significant. A quad's four run down its first
        // column and then its second.
        let mut fields = [[0u32; 16]; 4];
        let (mut quads, mut counts) = ([0u64; 8], [0u32; 8]);
        for at in (0..w).step_by(16) {
            let (upper, under) = (rows[0] >> at & 0xFFFF, rows[1] >> at & 0xFFFF);
            if upper | under == 0 {
                continue;
            }
            #[cfg(not(debug_assertions))]
            magsgn_sixteen!(
                simd, at, w, upper, under, zero, one, bounds, tolds, &values, fields, quads,
                counts, magsgn, continue
            );
            #[cfg(debug_assertions)]
            magsgn_sixteen(
                simd,
                at,
                w,
                (upper, under),
                (zero, one),
                (&bounds, &tolds, &values),
                (&mut fields, &mut quads, &mut counts),
                &mut magsgn,
            );
        }
    }
    // A row's sixteens past its last sample are zeros, each of which is
    // half a step from what it decodes to.
    let past = (h * (16 * w.div_ceil(16) - w)) as u128 * u128::from(half);
    let left = if MEASURED {
        squares.total(simd) - past
    } else {
        0
    };
    let whole = if MEASURED && before {
        whole.total(simd) - past
    } else {
        0
    };
    (magsgn.end(), vlc.end(), left as i128, whole as i128)
}

/// The stripe of `rows` that begins at row `y` of a block of `h` rows,
/// with no bits where it has no row.
#[inline(always)]
fn stripe(rows: &Rows, y: usize, h: usize) -> [u64; 4] {
    let mut stripe = [0; 4];
    for (row, word) in stripe.iter_mut().enumerate().take(h - y) {
        *word = rows[y + row];
    }
    stripe
}

/// The bits of the sixteen columns from column `at` of a stripe's four
/// `rows`, column by column: a column's four together, its first row's
/// the lowest.
#[inline(always)]
pub(super) fn by_column<S: Simd>(simd: S, rows: &[u64; 4], at: usize) -> u64 {
    if cfg!(target_endian = "little") {
        let zero = u32x16::splat(simd, 0);
        // A column's word has a byte for each row, the first row's the
        // lowest, and so the first in memory.
        let mut bytes = zero;
        for (row, bits) in rows.iter().enumerate() {
            let of = mask32x16::from_bitmask(simd, bits >> at & 0xFFFF);
            bytes |= of.select(u32x16::splat(simd, 0xFF << (8 * row)), zero);
        }
        let bytes: u8x64<S> = bytes.bitcast();
        bytes.simd_ne(u8x64::splat(simd, 0)).to_bitmask()
    } else {
        by_column_plain(rows, at)
    }
}

/// [`by_column`], a bit at a time.
pub(super) fn by_column_plain(rows: &[u64; 4], at: usize) -> u64 {
    let mut columns = 0;
    for (row, bits) in rows.iter().enumerate() {
        for x in 0..16 {
            columns |= (bits >> (at + x) & 1) << (4 * x + row);
        }
    }
    columns
}

/// The bits of `bits` at the ones of `of`, sixteen bits each, one after
/// another from the lowest, and how many they are.
#[inline(always)]
fn taken(bits: u64, of: u64) -> (u32, u32) {
    let (mut all, mut len) = (0, 0);
    for four in (0..16).step_by(4) {
        let pattern = (of >> four & 15) as usize;
        all |= u32::from(EXTRACT[pattern][(bits >> four & 15) as usize]) << len;
        len += pattern.count_ones();
    }
    (all, len)
}

/// Codes the HT significance propagation pass at bit-plane `plane`
/// (T.814 7.4) into the coder's packer, as [`Coder::significance`] does,
/// and gives the squared error it removes, 0 unless `MEASURED`.
pub(super) fn significance<const MEASURED: bool>(
    coder: &mut Coder,
    level: Level,
    block: &Block<'_>,
    plane: u32,
    vcausal: bool,
) -> f64 {
    let Block { data, w, h, .. } = *block;
    let shift = block.frac + plane;
    let Coder { quick, sigprop, .. } = coder;
    let Quick {
        sigprop: raw,
        significant,
        found,
        ..
    } = quick;
    let bits = dispatch!(level, simd => {
        let set = rows(simd, data, w, 1 << shift);
        let negative = rows(simd, data, w, NEG);
        significance_at(simd, raw, significant, found, &set, &negative, (w, h), vcausal)
    });
    sigprop.clear();
    stuff_forward(sigprop, raw, bits);
    if !MEASURED {
        return 0.0;
    }
    // A sample found had nothing decoded, and now has the plane's bit and
    // nothing above it.
    let sums = dispatch!(level, simd => sum(simd, data, w, found, !NEG));
    block.steps(block.found(plane, sums))
}

/// The samples of a row to code for what is significant before a stripe
/// is: those of `columns` that are not significant and have a neighbour
/// that is, in their row or the rows over and under it.
#[inline(always)]
fn near(over: u64, here: u64, under: u64, columns: u64) -> u64 {
    let any = over | here | under;
    (any | any << 1 | any >> 1) & !here & columns
}

/// The samples the significance propagation pass codes in the stripe of
/// four rows from row `y`, and those of them it finds, which have the
/// plane's bit, `set` the stripe's of those: of a block of `h` rows and
/// `columns`, whose samples the cleanup pass found significant are
/// `significant`, and the samples the pass found in the rows above the
/// stripe `found`.
///
/// Which samples it comes to code is worked out for the stripe's four
/// rows as words, every column at once, over again until no more are
/// found: each time over, what was found gives its neighbours that come
/// after it.
#[inline(always)]
fn reach(
    significant: &Rows,
    found: &Rows,
    set: &[u64; 4],
    y: usize,
    (h, columns): (usize, u64),
    vcausal: bool,
) -> ([u64; 4], [u64; 4]) {
    let n = (h - y).min(4);
    let before = stripe(significant, y, h);
    // The row above, with what the pass found in it, and the row
    // below, which vertically causal contexts leave out.
    let above = if y > 0 {
        significant[y - 1] | found[y - 1]
    } else {
        0
    };
    let below = if y + 4 < h && !vcausal {
        significant[y + 4]
    } else {
        0
    };
    // The samples to code for what is significant before the stripe
    // is, where the stripe has a row.
    let mut first = [
        near(above, before[0], before[1], columns),
        near(before[0], before[1], before[2], columns),
        near(before[1], before[2], before[3], columns),
        near(before[2], before[3], below, columns),
    ];
    // The samples that may be coded: those of the block not yet
    // significant.
    let mut open = [0u64; 4];
    for row in 0..4 {
        if row < n {
            open[row] = !before[row] & columns;
        } else {
            first[row] = 0;
        }
    }
    // The samples coded and those of them found, which have the
    // plane's bit. A sample found gives a neighbour to the one under
    // it and to the three beside it in the next column.
    let mut code = first;
    let mut new = [0u64; 4];
    for row in 0..4 {
        new[row] = first[row] & set[row];
    }
    loop {
        let mut more = 0;
        for row in 0..4 {
            let over = if row > 0 { new[row - 1] } else { 0 };
            let under = if row < 3 { new[row + 1] } else { 0 };
            code[row] = first[row] | open[row] & ((over | new[row] | under) << 1 | over);
            let now = code[row] & set[row];
            more |= now ^ new[row];
            new[row] = now;
        }
        if more == 0 {
            break;
        }
    }
    (code, new)
}

/// The significance propagation pass's bits into `raw`, of which it gives
/// how many there are, and the samples it finds into `found`: of a block
/// of `size`, whose samples with the plane's bit are `set` and whose
/// negative ones `negative`.
///
/// The pass goes down a stripe's columns one after another, and a sample
/// it finds gives the one below it and the three of the next column
/// beside it a neighbour. Which samples it comes to code is worked out
/// for the stripe's four rows as words, every column at once ([`reach`]).
/// The bits then go out a group of four columns at a time, the group's
/// coded samples' and after them the signs of those found, with nothing
/// more to wait for between groups.
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "a block's maps of bits, each a row to a word"
)]
fn significance_at<S: Simd>(
    simd: S,
    raw: &mut Raw,
    significant: &Rows,
    found: &mut Rows,
    set: &Rows,
    negative: &Rows,
    size: (usize, usize),
    vcausal: bool,
) -> usize {
    let (w, h) = size;
    // A sample has a bit and, found, a sign.
    let mut put = raw.begin(2 * w * h);
    let columns = u64::MAX >> (64 - w);
    for y in (0..h).step_by(4) {
        let n = (h - y).min(4);
        let (set, negative) = (stripe(set, y, h), stripe(negative, y, h));
        let (code, new) = reach(significant, found, &set, y, (h, columns), vcausal);
        found[y..y + n].copy_from_slice(&new[..n]);
        let any = code[0] | code[1] | code[2] | code[3];
        for at in (0..w).step_by(16) {
            if (any >> at).trailing_zeros() >= 16 {
                continue;
            }
            let (coded, here) = (by_column(simd, &code, at), by_column(simd, &new, at));
            let (ones, minus) = (by_column(simd, &set, at), by_column(simd, &negative, at));
            for group in (0..64).step_by(16) {
                let (bits, len) = taken(ones >> group, coded >> group);
                let (signs, more) = taken(minus >> group, here >> group);
                put.put_wide(u64::from(bits) | u64::from(signs) << len, len + more);
            }
        }
    }
    put.end()
}

/// The bits of a number at the ones of a pattern of four bits, one after
/// another from the lowest: by the pattern, then the number.
static EXTRACT: [[u8; 16]; 16] = extract();

const fn extract() -> [[u8; 16]; 16] {
    let mut table = [[0u8; 16]; 16];
    let mut pattern = 0;
    while pattern < 16 {
        let mut bits = 0;
        while bits < 16 {
            let (mut taken, mut next, mut row) = (0, 0, 0);
            while row < 4 {
                if pattern >> row & 1 != 0 {
                    taken |= (bits >> row & 1) << next;
                    next += 1;
                }
                row += 1;
            }
            table[pattern][bits] = taken as u8;
            bits += 1;
        }
        pattern += 1;
    }
    table
}

/// The magnitude refinement pass's bits into `raw`, of which it gives how
/// many there are: the plane's bit, which `set` has, of each sample of
/// `significant`, in a block of `size`, down a stripe's columns one after
/// another.
#[inline(always)]
fn refinement_at<S: Simd>(
    simd: S,
    raw: &mut Raw,
    significant: &Rows,
    set: &Rows,
    size: (usize, usize),
) -> usize {
    let (w, h) = size;
    let mut put = raw.begin(w * h);
    for y in (0..h).step_by(4) {
        let (before, set) = (stripe(significant, y, h), stripe(set, y, h));
        let any = before[0] | before[1] | before[2] | before[3];
        for at in (0..w).step_by(16) {
            if (any >> at).trailing_zeros() >= 16 {
                continue;
            }
            let (coded, ones) = (by_column(simd, &before, at), by_column(simd, &set, at));
            for group in (0..64).step_by(16) {
                let (bits, len) = taken(ones >> group, coded >> group);
                put.put(bits, len);
            }
        }
    }
    put.end()
}

/// Codes the HT magnitude refinement pass at bit-plane `plane` (T.814
/// 7.5) into the coder's packer, as [`Coder::refinement`] does, and gives
/// the squared error it removes, 0 unless `MEASURED`.
pub(super) fn refinement<const MEASURED: bool>(
    coder: &mut Coder,
    level: Level,
    block: &Block<'_>,
    plane: u32,
) -> f64 {
    let Block { data, w, h, .. } = *block;
    let shift = block.frac + plane;
    let Coder { quick, magref, .. } = coder;
    let Quick {
        magref: raw,
        significant,
        ..
    } = quick;
    // The bits of a magnitude from the plane's down.
    let below = (2 << shift) - 1;
    let (bits, all, ones) = dispatch!(level, simd => {
        let mut set = rows(simd, data, w, 1 << shift);
        let bits = refinement_at(simd, raw, significant, &set, (w, h));
        if MEASURED {
            // The significant samples, and those of them with the plane's
            // bit.
            for (set, significant) in set.iter_mut().zip(&*significant) {
                *set &= significant;
            }
            (bits, sum(simd, data, w, significant, below), sum(simd, data, w, &set, below))
        } else {
            (bits, (0, 0), (0, 0))
        }
    });
    magref.start_magref();
    stuff_backward(magref, raw, bits);
    if !MEASURED {
        return 0.0;
    }
    block.steps(block.refined(plane, all, ones))
}

/// The most HT sets a block these passes take has.
pub(super) const MOST_SETS: usize = MAX_BITS as usize;

/// What every HT set of a block of `planes` bit-planes removes, as the
/// passes measure it when every set is coded, without coding one: for the
/// set of each bit-plane from the highest, into `sums`, the error its
/// cleanup pass leaves, and but for the last's the errors its significance
/// propagation and magnitude refinement passes remove; and the error of
/// the block with nothing decoded, which it gives. Each is the whole
/// number the passes sum, squares of twice a distance with fraction bits.
pub(super) fn gains(
    level: Level,
    block: &Block<'_>,
    planes: u32,
    vcausal: bool,
    sums: &mut [[i128; 3]; MOST_SETS],
) -> i128 {
    dispatch!(level, simd => gains_at(simd, block, planes, vcausal, sums))
}

/// [`gains`], at a level.
///
/// The samples a cleanup pass finds significant are those of the set's
/// plane or above; a significance propagation pass at the plane below
/// finds some of those with that plane's bit, as [`reach`] works them
/// out; and the cleanup pass at that plane then finds the rest of them.
/// A sample found by either goes from nothing decoded to the middle of
/// what the plane leaves, the same error removed ([`Block::found`]). So
/// the error a cleanup pass leaves is the error the set above leaves after
/// its refinement passes, less what the samples newly significant at its
/// plane that the set above did not find remove; and the block's whole
/// error before the first. Each plane takes a sweep over the rows that
/// have a sample at it or above, which finds the samples with its bit and
/// sums those newly significant and the bits a magnitude refinement pass
/// at it reads; the samples found by a significance propagation pass are
/// summed as it sums them.
#[inline(always)]
fn gains_at<S: Simd>(
    simd: S,
    block: &Block<'_>,
    planes: u32,
    vcausal: bool,
    sums: &mut [[i128; 3]; MOST_SETS],
) -> i128 {
    let Block { data, w, h, .. } = *block;
    let half = block.half();
    let zero = u32x16::splat(simd, 0);
    let low = u32x16::splat(simd, 0xFFFF);
    let magnitude = u32x16::splat(simd, !NEG);
    // The error of the block with nothing decoded, and each row's largest
    // magnitude.
    let mut squares = Squares::new(simd);
    let mut tops = [0u32; SIDE];
    for (row, top) in data[..w * h].chunks(w).zip(&mut tops) {
        let mut most = zero;
        for at in (0..w).step_by(16) {
            let samples = sixteen(simd, &row[at..]);
            squares.add(simd, samples, 31, half, 0);
            most = most.max(samples & magnitude);
        }
        *top = simd.reduce_max_u32x16(most);
    }
    // A row's sixteens past its last sample are zeros, each of which is
    // half a step from what it decodes to.
    let past = (h * (16 * w.div_ceil(16) - w)) as u128 * u128::from(half);
    let whole = (squares.total(simd) - past) as i128;
    let columns = u64::MAX >> (64 - w);
    // The samples significant after the cleanup pass of the set above, and
    // those its significance propagation pass found.
    let (mut significant, mut found) = ([0u64; SIDE], [0u64; SIDE]);
    let mut left = whole;
    // The sum of lower and upper halves apart, which 4096 samples of 30
    // bits do not carry out of.
    let total = |lower: u32x16<S>, upper: u32x16<S>| {
        let sum = (u64::from(simd.reduce_sum_u32x16(upper)) << 16)
            + u64::from(simd.reduce_sum_u32x16(lower));
        i128::from(sum)
    };
    for set in 0..planes as usize {
        let plane = planes - 1 - set as u32;
        let shift = block.frac + plane;
        let bit = u32x16::splat(simd, 1 << shift);
        // The bits a magnitude refinement pass at the plane reads, from
        // the plane's down.
        let below = u32x16::splat(simd, (2 << shift) - 1);
        // The samples with the plane's bit; the bits from the plane's down
        // of those significant above it, and of those of them with the
        // plane's bit; and the magnitudes of those newly significant.
        let mut on = [0u64; SIDE];
        let (mut all, mut all_upper) = (zero, zero);
        let (mut ones, mut ones_upper) = (zero, zero);
        let (mut new, mut new_upper) = (zero, zero);
        for y in 0..h {
            // A row with no sample at the plane or above has none with its
            // bit and none significant.
            if tops[y] >> shift == 0 {
                continue;
            }
            let row = &data[y * w..][..w];
            let was = significant[y];
            let mut bits = 0;
            for at in (0..w).step_by(16) {
                let samples = sixteen(simd, &row[at..]) & magnitude;
                let set = (samples & bit).simd_ne(zero);
                let before = mask32x16::from_bitmask(simd, was >> at & 0xFFFF);
                let kept = samples & below;
                let refined = before.select(kept, zero);
                all += refined & low;
                all_upper += refined >> 16;
                let one = (before & set).select(kept, zero);
                ones += one & low;
                ones_upper += one >> 16;
                let newly = (set & !before).select(samples, zero);
                new += newly & low;
                new_upper += newly >> 16;
                bits |= set.to_bitmask() << at;
            }
            on[y] = bits;
        }
        let (mut refined, mut refined_ones, mut newly) = (0, 0, 0);
        for (&was, &on) in significant.iter().zip(&on).take(h) {
            refined += i128::from(was.count_ones());
            refined_ones += i128::from((was & on).count_ones());
            newly += i128::from((on & !was).count_ones());
        }
        // Those the cleanup pass finds newly significant that the set
        // above's significance propagation pass did not.
        let mut missed = (total(new, new_upper), newly);
        if set > 0 {
            for y in (0..h).step_by(4) {
                let n = (h - y).min(4);
                let set = stripe(&on, y, h);
                let (_, new) = reach(&significant, &found, &set, y, (h, columns), vcausal);
                found[y..y + n].copy_from_slice(&new[..n]);
            }
            let sums_found = sum(simd, data, w, &found, !NEG);
            missed = (missed.0 - sums_found.0, missed.1 - sums_found.1);
            let removed = block.found(plane, sums_found);
            let all = (total(all, all_upper), refined);
            let ones = (total(ones, ones_upper), refined_ones);
            let refined = block.refined(plane, all, ones);
            sums[set - 1][1] = removed;
            sums[set - 1][2] = refined;
            left -= removed + refined;
        }
        left -= block.found(plane, missed);
        sums[set][0] = left;
        for (was, &on) in significant.iter_mut().zip(&on).take(h) {
            *was |= on;
        }
    }
    whole
}
