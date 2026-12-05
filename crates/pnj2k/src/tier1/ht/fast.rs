//! The specialised HT cleanup decoder: a code-block of at most
//! [`MAX_PLANES`](crate::tier1::fast::MAX_PLANES) bit-planes and
//! [`MAX_SIDE`](crate::tier1::fast::MAX_SIDE) samples a side, decoded into
//! the specialised decoder's rows, a magnitude at twice its value with its
//! half bit and its sign in the top bit, which the transform takes a row
//! at a time. It gives what the generic decoder gives or nothing: whatever
//! it does not take (damage, a magnitude wider than its rows hold or than
//! its sub-band or a strict decode allows, a quad whose samples take more
//! than [`MAX_BOUND`] bits) it leaves to that decoder, which reads the
//! segment again.
//!
//! Two of the pass's three bit-streams have bits stuffed into them, which
//! a reader must look for at every byte. Both are unstuffed before they
//! are read, eight bytes at a time where none of the eight can hold a
//! stuffed bit: the VLC bit-stream into bytes of its own, turned round to
//! read forwards, and the MagSgn bit-stream where it lies. What is left of
//! each is its bits one after another, so that any run of them is read
//! from the bytes it lies in, with no state but its place.
//!
//! The first sweep reads the VLC and MEL bit-streams into a word for each
//! quad, as the generic decoder's does, a pair of quads from one read of
//! the VLC bit-stream.
//!
//! The second sweep takes four quads at a time, one to each 128 bits of a
//! vector. A quad's samples lie one after another in the MagSgn
//! bit-stream, so the sixteen bytes from where its first begins hold them
//! all; each sample's four bytes are picked out of them, shifted down to
//! its first bit and cut to the bits it has. The magnitudes, their signs
//! and the exponents the next row of quads predicts from are then made
//! sixteen samples at once.

use fearless_simd::prelude::*;
use fearless_simd::{
    Level, dispatch, f32x8, i32x8, mask32x8, u8x16, u8x64, u32x4, u32x8, u32x16, u64x4,
};

use super::tables::DECODE;
use super::{Mel, suffix_len};

mod passes;
#[cfg(test)]
mod tests;

/// The bytes of zeros kept after a bit-stream unstuffed, which a read of
/// it past its end takes, a quad's sixteen bytes at the most.
const PAD: usize = 16;

/// The bytes a decoder's copy of a set's segments takes, a cleanup
/// segment of `len` bytes and a refinement segment of `refinement`: the
/// cleanup segment, and as many again for whichever of its bit-streams is
/// being read, unstuffed; then the refinement segment, and as many again
/// for each of its two; with padding after each.
pub(super) const fn room(len: usize, refinement: usize) -> usize {
    after(len).saturating_add(refinement.saturating_add(PAD).saturating_mul(3))
}

/// Where the refinement segment begins in a decoder's copy of a set's
/// segments ([`room`]), after a cleanup segment of `len` bytes.
pub(super) const fn after(len: usize) -> usize {
    len.saturating_add(PAD).saturating_mul(2)
}

/// The passes that follow a set's cleanup pass.
pub(super) struct Refinement {
    /// The bytes of their segment, which follow the cleanup segment's
    /// in the decoder's copy ([`room`]).
    pub(super) len: usize,
    /// How many there are: none, the significance propagation pass, or
    /// that and the magnitude refinement pass.
    pub(super) passes: u32,
    /// Whether contexts are vertically causal.
    pub(super) vcausal: bool,
}

/// The most samples a side of a code-block has.
const SIDE: usize = crate::tier1::fast::MAX_SIDE as usize;

/// The most bits a sample of a quad has in the MagSgn bit-stream: so
/// many, from any bit of a byte, lie in four bytes, and four samples of
/// them in sixteen.
const MAX_BOUND: u32 = 25;

/// The most quads a row of a code-block has.
const QUADS: usize = SIDE / 2;

/// The U-VLC prefixes (T.814 Table 3) by the three bits they are found
/// in: the prefix's value, its bits, and the bits of the suffix after it.
const PREFIX: [(u8, u8, u8); 8] = [
    (5, 3, 5),
    (1, 1, 0),
    (2, 2, 0),
    (1, 1, 0),
    (3, 3, 1),
    (1, 1, 0),
    (2, 2, 0),
    (1, 1, 0),
];

/// Whether a quad has a residual, in its codeword as [`CODEWORDS`] gives
/// it. The first sweep leaves the second a word for each quad: that
/// codeword, and the residual from bit [`RESIDUAL`].
const OFF: u32 = 1 << 6;

/// What the quad gives the context of the quad after it, in a codeword:
/// that context's bits, where they lie in an index into [`CODEWORDS`].
const NEXT: u32 = 7 << 7;

/// Where a codeword's significance pattern begins, a bit for each of the
/// quad's samples. The samples whose top bit the codeword tells are the
/// four bits above it, and what that bit is the four above those.
const PATTERN: u32 = 12;

/// Where a quad's residual begins in its word.
const RESIDUAL: u32 = 24;

/// The codewords of [`DECODE`] as the first sweep wants them, for the
/// first row of quads and for the rest, by a quad's context and the
/// seven bits its codeword is found in: the codeword's bits in the low
/// six, which a shift takes as they are, then [`OFF`], [`NEXT`] and from
/// [`PATTERN`] what [`DECODE`] has above its fourth bit.
static CODEWORDS: [[u32; 1024]; 2] = codewords();

const fn codewords() -> [[u32; 1024]; 2] {
    let mut tables = [[0u32; 1024]; 2];
    let mut top = 0;
    while top < 2 {
        let mut i = 0;
        while i < 1024 {
            let entry = DECODE[top][i >> 7][i & 127] as u32;
            let rho = entry >> 4 & 15;
            // T.814 Equations 1 and 2: in the first row a context is the
            // pattern of the quad to the left, below it that quad's
            // second column and the row above.
            let next = if top == 0 {
                (rho & 3 != 0) as u32 | (rho >> 2 & 1) << 1 | (rho >> 3) << 2
            } else {
                ((rho & 0b1100 != 0) as u32) << 1
            };
            tables[top][i] =
                (entry & 7) | (entry >> 3 & 1) << 6 | next << 7 | (entry >> 4) << PATTERN;
            i += 1;
        }
        top += 1;
    }
    tables
}

/// The U-VLC prefixes of a pair of quads by the six bits they are found
/// in and, above those, whether the first quad has a residual and whether
/// the second has: the bits the two prefixes and their suffixes take, in
/// the entry's low six, which a shift takes as they are; from bit 8 in
/// threes, the bits the prefixes take, the bits of the first's suffix
/// and of the second's, and the two prefixes' values. The 64 entries past
/// the first 256 are a pair of the first row whose residuals are not both
/// above 2, where the second after a first above 2 is one bit.
static RESIDUALS: [u32; 320] = residuals();

const fn residuals() -> [u32; 320] {
    let mut table = [0u32; 320];
    let mut i = 0;
    while i < table.len() {
        let (head, first, second, short) = if i < 256 {
            (i & 63, i & 64 != 0, i & 128 != 0, false)
        } else {
            (i - 256, true, true, true)
        };
        let none = (0, 0, 0);
        let first = if first { PREFIX[head & 7] } else { none };
        let rest = head >> first.1;
        let second = if !second {
            none
        } else if short && first.0 > 2 {
            ((rest & 1) as u8 + 1, 1, 0)
        } else {
            PREFIX[rest & 7]
        };
        let prefixes = (first.1 + second.1) as u32;
        table[i] = (prefixes + (first.2 + second.2) as u32)
            | prefixes << 8
            | (first.2 as u32) << 11
            | (second.2 as u32) << 14
            | (first.0 as u32) << 17
            | (second.0 as u32) << 20;
        i += 1;
    }
    table
}

/// Decodes an HT set whose cleanup pass is at bit-plane `plane`: its
/// cleanup segment `d[..len]` and the `passes` after it, whose segment
/// lies where [`after`] says, in the bytes [`room`] counts. The
/// samples go to `rows`, the block's `w` by `h` row after row, with
/// `quads` to hold a word for each quad. Of `(widest, strict)`, `widest`
/// gives the most bits a cleanup magnitude may have, and it leaves a block
/// of a wider one to the generic decoder, which finds it damage, or in a
/// `strict` decode a fault. Gives whether it did, and where it did,
/// whether the set breaks a rule of T.814 that leaves it decodable: 0xFF
/// at the cleanup segment's byte Pcup-1 (7.1.1), or a byte after one of
/// 0xFF whose stuffed bit is set that the MagSgn or SigProp bit-stream
/// takes bits from (7.1.2, 7.1.5); or in a strict decode, a quad whose
/// exponent bound passes its predictor and every exponent of its samples
/// (7.3.2, 7.3.7), which the second sweep looks for; and whether the
/// cleanup segment holds a marker, 0xFF and a byte above 0x8F (7.1.1).
/// Where it did not, the rows hold nothing of use.
///
/// Of a lenient decode of a set whose cleanup pass no pass follows, the
/// samples go instead to `held` where it is given: `(samples, stride)`, a
/// strip's samples from the block's first, rows `stride` apart, each as
/// [`held_i16`](crate::transform::kernels::held_i16) holds it, which a
/// transfer of the rows would make of it. Gives too whether they went
/// there, where the rows then hold nothing of use; and where the block is
/// left to the generic decoder, `held` may hold some of them.
#[expect(
    clippy::too_many_arguments,
    reason = "a block's buffers, its segments and its shape, from one caller"
)]
pub(super) fn decode(
    level: Level,
    rows: &mut [u32],
    quads: &mut [u32],
    d: &mut [u8],
    len: usize,
    passes: &Refinement,
    w: usize,
    h: usize,
    plane: u32,
    most: (u32, bool),
    held: Option<(&mut [i16], usize)>,
) -> Option<(bool, bool, bool)> {
    let held = held.filter(|_| passes.passes == 0 && !most.1);
    let wrote = held.is_some();
    let (mut irregular, marker) = dispatch!(level, simd => decode_at(
        simd, rows, quads, d, len, passes, w, h, plane, most, held
    ))?;
    // The passes after the cleanup pass, in a kernel of their own, so that
    // what they are compiled to leaves the sweeps' code as it is.
    if passes.passes > 0 {
        irregular |= passes::refine_on(level, rows, &mut d[after(len)..], passes, w, h, plane - 1);
    }
    Some((irregular, marker, wrote))
}

#[expect(
    clippy::too_many_arguments,
    reason = "a block's buffers, its segments and its shape, from one caller"
)]
#[inline(always)]
fn decode_at<S: Simd>(
    simd: S,
    rows: &mut [u32],
    quads: &mut [u32],
    d: &mut [u8],
    len: usize,
    passes: &Refinement,
    w: usize,
    h: usize,
    plane: u32,
    (widest, strict): (u32, bool),
    strip: Option<(&mut [i16], usize)>,
) -> Option<(bool, bool)> {
    if w > SIDE || h > SIDE || d.len() < room(len, passes.len) {
        return None;
    }
    let (d, unstuffed) = d[..after(len)].split_at_mut(len + PAD);
    let prefix = len - suffix_len(&d[..len])?;
    // A marker (T.814 7.1.1): the unstuffers look at each byte of 0xFF of
    // the bytes they unstuff with the byte after it, which leaves the pair
    // across the MagSgn and VLC bytes and those of the last three bytes,
    // as they are before the suffix length's bits are set.
    let marker_at = |at: usize| d[at] == 0xFF && d[at + 1] > 0x8F;
    let mut marker =
        prefix > 0 && marker_at(prefix - 1) || len > 2 && marker_at(len - 3) || marker_at(len - 2);
    // The suffix length's bits read as ones (T.814 7.1.1, modDcup).
    d[len - 1] = 0xFF;
    d[len - 2] |= 15;
    let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
    let quads = &mut quads[..qw * qh];
    // The VLC bit-stream (T.814 7.1.4) begins with the high four bits
    // of the segment's last byte but one.
    let last = d[len - 2];
    let first = u64::from(last >> 4);
    let held = if first & 7 < 7 { 4 } else { 3 };
    let (limit, bits, vlc_marker) = unstuff_backward(
        &d[prefix..len - 2],
        last,
        first & ((1 << held) - 1),
        held,
        unstuffed,
    );
    marker |= vlc_marker;
    let codewords = Codewords {
        bits: Bits::new(unstuffed, limit),
        run: 0,
    };
    let mut mel = Mel::new(&d[..len], prefix);
    if first_sweep(codewords, &mut mel, quads, qw).is_none_or(|used| used > bits) {
        return None;
    }
    // A significant sample outside the block: in the second column of
    // the last quads of a block of odd width, and in the lower row of
    // those of one of odd height.
    let outside = |quad: &u32, samples: u32| quad >> PATTERN & samples != 0;
    if w % 2 == 1 && quads.chunks(qw).any(|row| outside(&row[qw - 1], 0b1100)) {
        return None;
    }
    if h % 2 == 1 && quads[(qh - 1) * qw..].iter().any(|q| outside(q, 0b1010)) {
        return None;
    }
    // The MagSgn bit-stream (T.814 7.1.2), where the VLC bit-stream was.
    // The quads' bounds, which a strict decode alone looks at, are looked
    // at in a sweep of its own, so that a lenient one pays nothing.
    let (limit, bits, unstuffed_at, magsgn_marker) = unstuff_forward(&d[..prefix], true, unstuffed);
    marker |= magsgn_marker;
    let shape = (w, h, plane, widest);
    let (used, reached) = if strict {
        second_sweep::<S, true>(simd, &mut Words { rows, w }, quads, unstuffed, limit, shape)
    } else if let Some((out, stride)) = strip {
        second_sweep::<S, false>(
            simd,
            &mut Held { out, stride },
            quads,
            unstuffed,
            limit,
            shape,
        )
    } else {
        second_sweep::<S, false>(simd, &mut Words { rows, w }, quads, unstuffed, limit, shape)
    }
    .filter(|&(used, _)| used <= bits)?;
    // A byte of 0xFF last before the suffix, which an encoder drops (T.814
    // 7.1.1), or a stuffed bit set in a byte the bit-stream was read from;
    // or in a strict decode, a bound not reached.
    let irregular = prefix > 0 && d[prefix - 1] == 0xFF || used > unstuffed_at || !reached;
    Some((irregular, marker))
}

/// Whether each quad of `quads` whose exponent bound U_q lies above its
/// predictor has a sample whose exponent reaches the bound, as T.814 7.3.2
/// has it there, and so a residual the least that holds the quad's
/// exponents (7.3.7): of a cleanup pass at bit-plane `plane` that the
/// second sweep decoded into `rows`, `w` by `h`, from the quads' words.
/// The rule as T.814 words it, a quad at a time, which the tests hold the
/// strict second sweep's to.
#[cfg(test)]
fn bounds_reached(rows: &[u32], quads: &[u32], w: usize, h: usize, plane: u32) -> bool {
    // A sample's exponent (T.814 7.3.2): the bits of twice its magnitude
    // less one, where a row holds twice it and one at the pass's plane.
    let exponent = |row: &[u32], x: usize| {
        let m = (row[x] & 0x7FFF_FFFF) >> plane;
        if m == 0 {
            0
        } else {
            32 - (m - 2).leading_zeros()
        }
    };
    let qw = w.div_ceil(2);
    for (qy, words) in quads.chunks(qw).enumerate() {
        let y = 2 * qy;
        let upper = &rows[y * w..][..w];
        let lower = (y + 1 < h).then(|| &rows[(y + 1) * w..][..w]);
        let above = qy.checked_sub(1).map(|_| &rows[(y - 1) * w..][..w]);
        for (qx, &word) in words.iter().enumerate() {
            let residual = word >> RESIDUAL;
            if residual == 0 {
                continue;
            }
            let x = 2 * qx;
            let most = (x..(x + 2).min(w))
                .map(|x| exponent(upper, x).max(lower.map_or(0, |row| exponent(row, x))))
                .max()
                .unwrap_or(0);
            // The predictor (T.814 Equation 5), as the second sweep has it.
            let rho = word >> PATTERN & 15;
            let predictor = match above {
                Some(row) if rho & (rho - 1) != 0 => (x.saturating_sub(1)..(x + 3).min(w))
                    .map(|x| exponent(row, x))
                    .max()
                    .unwrap_or(0)
                    .saturating_sub(1)
                    .max(1),
                _ => 1,
            };
            if most != predictor + residual {
                return false;
            }
        }
    }
    true
}

/// Unstuffs a bit-stream read backwards from the end of `bytes`, the VLC
/// and MagRef bit-streams (T.814 7.1.4, 7.1.6), into `out`: each byte's
/// bits from its lowest, a byte whose low seven bits are all set giving
/// seven where the byte read before it was above 0x8F. `last` is the byte
/// read before the first of them, and the `held` low bits of `hold` are
/// the stream's first. Gives the bytes the bits take, past which [`PAD`]
/// bytes are zeros, how many bits there are, and whether a byte of 0xFF
/// is followed by one above 0x8F, a marker (T.814 7.1.1), of the bytes
/// and `last` after them.
fn unstuff_backward(
    bytes: &[u8],
    mut last: u8,
    mut hold: u64,
    mut held: u32,
    out: &mut [u8],
) -> (usize, usize, bool) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    // `hold` is the bits not yet written, fewer than eight, from the
    // lowest.
    let (mut at, mut total) = (0usize, held as usize);
    let mut marker = false;
    let mut rest = bytes;
    while let Some((&byte, before)) = rest.split_last() {
        if let Some((before, eight)) = rest.split_last_chunk::<8>() {
            // The last byte first, which the stream's first bits are.
            let word = u64::from_be_bytes(*eight);
            // No byte of the eight has its low seven bits all set: they
            // are 64 bits as they are.
            let v = !(word | ONES << 7);
            if v.wrapping_sub(ONES) & !v & (ONES << 7) == 0 {
                out[at..at + 8].copy_from_slice(&(hold | word << held).to_le_bytes());
                hold = word.checked_shr(64 - held).unwrap_or(0);
                at += 8;
                total += 64;
                last = eight[0];
                rest = before;
                continue;
            }
        }
        let n = if last > 0x8F && byte & 0x7F == 0x7F {
            marker |= byte == 0xFF;
            7
        } else {
            8
        };
        hold |= u64::from(byte & (0xFF >> (8 - n))) << held;
        held += n;
        total += n as usize;
        last = byte;
        if held >= 8 {
            out[at] = hold as u8;
            at += 1;
            hold >>= 8;
            held -= 8;
        }
        rest = before;
    }
    if held > 0 {
        out[at] = hold as u8;
        at += 1;
    }
    out[at..at + PAD].fill(0);
    (at, total, marker)
}

/// Unstuffs a bit-stream read forwards from the start of `bytes`, the
/// MagSgn and SigProp bit-streams (T.814 7.1.2, 7.1.5), into `out`: each
/// byte's bits from its lowest, the byte after one of 0xFF giving seven;
/// then, where `ones` says so, the byte of 0xFF that an encoder may have
/// dropped from the end of the MagSgn bit-stream. Gives the bytes the
/// bits take, past which [`PAD`] bytes are zeros, how many bits there
/// are, the bit the first byte after one of 0xFF whose stuffed bit is
/// set begins at, or `usize::MAX`: a reader that reads past it reads that
/// byte, which T.814 takes for an error; and whether a byte of 0xFF is
/// followed by one above 0x8F, a marker (7.1.1).
fn unstuff_forward(bytes: &[u8], ones: bool, out: &mut [u8]) -> (usize, usize, usize, bool) {
    const ONES: u64 = 0x0101_0101_0101_0101;
    // The bits not yet written, fewer than eight, from the lowest.
    let (mut hold, mut held) = (0u64, 0u32);
    let (mut at, mut total) = (0usize, 0usize);
    let mut unstuffed = usize::MAX;
    let mut marker = false;
    let mut after_ff = false;
    let mut rest = bytes;
    while let Some((&byte, after)) = rest.split_first() {
        if !after_ff && let Some((eight, after)) = rest.split_first_chunk::<8>() {
            let word = u64::from_le_bytes(*eight);
            // No byte of the eight is 0xFF: they are 64 bits as they are.
            if (!word).wrapping_sub(ONES) & word & (ONES << 7) == 0 {
                out[at..at + 8].copy_from_slice(&(hold | word << held).to_le_bytes());
                hold = word.checked_shr(64 - held).unwrap_or(0);
                at += 8;
                total += 64;
                rest = after;
                continue;
            }
        }
        let n = if after_ff { 7 } else { 8 };
        if after_ff && byte > 0x7F {
            unstuffed = unstuffed.min(total);
            marker |= byte > 0x8F;
        }
        hold |= u64::from(byte & (0xFF >> (8 - n))) << held;
        held += n;
        total += n as usize;
        after_ff = byte == 0xFF;
        if held >= 8 {
            out[at] = hold as u8;
            at += 1;
            hold >>= 8;
            held -= 8;
        }
        rest = after;
    }
    if ones {
        let n = if after_ff { 7 } else { 8 };
        hold |= (0xFF >> (8 - n)) << held;
        held += n;
        total += n as usize;
    }
    while held > 0 {
        out[at] = hold as u8;
        at += 1;
        hold >>= 8;
        held = held.saturating_sub(8);
    }
    out[at..at + PAD].fill(0);
    (at, total, unstuffed, marker)
}

/// A bit-stream unstuffed ([`unstuff_forward`], [`unstuff_backward`]),
/// read from a word.
struct Bits<'a> {
    bytes: &'a [u8],
    /// The bytes its bits take.
    limit: usize,
    /// The byte the word's next bits come from.
    at: usize,
    /// The bits not yet read, the next the lowest, and how many of them
    /// are counted: the word may hold more, which the next fill gives it
    /// again.
    hold: u64,
    held: u32,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8], limit: usize) -> Self {
        Self {
            bytes,
            limit,
            at: 0,
            hold: 0,
            held: 0,
        }
    }

    /// Fills the word to 56 bits or more, with zeros past the stream's
    /// end. What it reads waits on no bit read since the fill before.
    #[inline(always)]
    fn fill(&mut self) {
        let at = self.at.min(self.limit);
        let (bytes, _) = self.bytes[at..]
            .split_first_chunk::<8>()
            .expect("eight bytes of zeros past the stream");
        self.hold |= u64::from_le_bytes(*bytes) << self.held;
        self.at += ((63 - self.held) >> 3) as usize;
        self.held |= 0x38;
    }

    /// [`fill`](Self::fill), of a word whose count of bits is the low six
    /// bits of `held`, as [`skip_entry`](Self::skip_entry) leaves it.
    #[inline(always)]
    fn fill_low(&mut self) {
        self.held &= 63;
        self.fill();
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.hold >>= n;
        self.held -= n;
    }

    /// Skips the bits that the low six bits of a table's `entry` count,
    /// which a shift takes from the entry as it is: of `held`, only the
    /// low six bits then count ([`fill_low`](Self::fill_low)).
    #[inline(always)]
    fn skip_entry(&mut self, entry: u32) {
        self.hold = self.hold.wrapping_shr(entry);
        self.held = self.held.wrapping_sub(entry);
    }

    /// The next `n` bits, of those the last fill left.
    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        let bits = self.hold & ((1 << n) - 1);
        self.skip(n);
        bits as u32
    }

    /// The bits read.
    fn read(&self) -> usize {
        8 * self.at - (self.held & 63) as usize
    }
}

/// The VLC and MEL bit-streams as the first sweep reads them: what it
/// reads at every quad, which is all of the VLC bit-stream and, of the
/// MEL bit-stream, the run it is in. The MEL decoder itself is apart
/// ([`Runs`]), so that nothing here has an address and all of it stays in
/// registers.
struct Codewords<'a> {
    /// The VLC bit-stream.
    bits: Bits<'a>,
    /// Twice the zeros left of the MEL decoder's run, and one more where
    /// a one ends it.
    run: u32,
}

impl Codewords<'_> {
    /// Whether the next symbol of the MEL bit-stream is a one, where
    /// `take` says to take one; and false where not. `FLAT` takes it with
    /// no branch on the symbol, for rows where runs are short and many.
    #[expect(
        clippy::needless_bitwise_bool,
        reason = "the flat form takes no branch on what it is to take"
    )]
    #[inline(always)]
    fn symbol<const FLAT: bool>(&mut self, runs: &mut Runs, take: bool) -> bool {
        if FLAT {
            self.run = runs.next_if(take & (self.run == 0), self.run);
            let one = self.run < 2;
            self.run = self.run.saturating_sub(2 * u32::from(take));
            take & one
        } else {
            if !take {
                return false;
            }
            if self.run == 0 {
                self.run = runs.next();
            }
            let one = self.run < 2;
            self.run = self.run.saturating_sub(2);
            one
        }
    }

    /// The codeword of a quad (T.814 7.3.5) whose context is `context`,
    /// as an index into `table` has it, found in the low seven bits of
    /// `bits`, which are those of the word; or none for a quad that the
    /// MEL bit-stream says has nothing significant.
    #[inline(always)]
    fn quad<const FLAT: bool>(
        &mut self,
        runs: &mut Runs,
        table: &[u32; 1024],
        context: u32,
        bits: u64,
    ) -> u32 {
        // A quad with nothing significant beside it has a MEL symbol: 0
        // where it has nothing significant itself.
        let take = context == 0;
        let entry = if FLAT {
            let one = self.symbol::<true>(runs, take);
            let keep = 0u32.wrapping_sub(u32::from(!take | one));
            table[(context as usize | (bits & 127) as usize) & 1023] & keep
        } else {
            if take && !self.symbol::<false>(runs, true) {
                return 0;
            }
            table[(context as usize | (bits & 127) as usize) & 1023]
        };
        self.bits.skip_entry(entry);
        entry
    }
}

/// The MEL decoder's runs, decoded a few at a time ahead of the first
/// sweep, each twice its zeros and one more where a one ends it: so many
/// are in the list that a pair of quads, which takes three at the most,
/// never finds it empty.
struct Runs<'a, 'b> {
    mel: &'a mut Mel<'b>,
    list: [u8; RUNS],
    /// The next run, and the runs in the list.
    at: usize,
    len: usize,
    /// The runs taken from the list before its last refill.
    taken: usize,
}

/// The most runs [`Runs`] holds, and how many a refill tops it up to:
/// few, since past the MEL bit-stream's end runs are read for nothing.
const RUNS: usize = 16;
const REFILL: usize = 8;

impl<'a, 'b> Runs<'a, 'b> {
    fn new(mel: &'a mut Mel<'b>) -> Self {
        Self {
            mel,
            list: [0; RUNS],
            at: 0,
            len: 0,
            taken: 0,
        }
    }

    /// Makes sure three runs are in the list.
    #[inline(always)]
    fn ensure(&mut self) {
        if self.len - self.at < 3 {
            self.refill();
        }
    }

    #[inline(never)]
    fn refill(&mut self) {
        self.list.copy_within(self.at..self.len, 0);
        self.taken += self.at;
        self.len -= self.at;
        self.at = 0;
        while self.len < REFILL {
            let (zeros, one) = self.mel.next_run();
            self.list[self.len] = (2 * zeros + u32::from(one)) as u8;
            self.len += 1;
        }
    }

    /// The runs taken so far.
    fn taken(&self) -> usize {
        self.taken + self.at
    }

    #[inline(always)]
    fn next(&mut self) -> u32 {
        let run = self.list[self.at % RUNS];
        self.at += 1;
        u32::from(run)
    }

    /// The next run where `need`, and `run` where not.
    #[inline(always)]
    fn next_if(&mut self, need: bool, run: u32) -> u32 {
        let next = u32::from(self.list[self.at % RUNS]);
        self.at += usize::from(need);
        std::hint::select_unpredictable(need, next, run)
    }
}

/// The first sweep (T.814 7.3.5, 7.3.6): each quad's word into `quads`,
/// rows of `qw`. Gives the bits of the VLC bit-stream it read, or nothing
/// where a residual is past any this decoder takes.
///
/// The sweep goes as fast as each codeword's length follows from the
/// bits before it: a pair of quads is two looks in [`CODEWORDS`] and one
/// in [`RESIDUALS`], each waiting on the one before. So that nothing else
/// waits, an entry has its length where a shift takes it as it is, with
/// no mask, and its part of the next quad's context where an index does;
/// a pair's first look reads the bits the pair before it left, so that
/// it waits on no fill; what the row above gives a context is made while
/// that row is read; and the MEL decoder is here a count of the zeros
/// left of its run. A row of quads where the row before took a MEL run
/// for every few pairs, whose symbols a branch would mispredict, is read
/// with no branch on a symbol ([`Codewords::quad`]).
#[inline(always)]
fn first_sweep(
    mut codewords: Codewords<'_>,
    mel: &mut Mel<'_>,
    quads: &mut [u32],
    qw: usize,
) -> Option<usize> {
    // What the row of quads above gives each quad's context (T.814
    // Equation 2), as an index into `CODEWORDS` has it: whether a sample
    // above the quad's first column or above and before it is
    // significant, and in the context's bit 2 whether one above its second
    // column or above and after it is. A quad's is one place on from its
    // own, and each row writes the next row's behind where it reads.
    let mut north = [0u16; QUADS + 3];
    let mut runs = Runs::new(mel);
    // The first pair's first look reads the bits filled here.
    codewords.bits.fill_low();
    let pairs = qw.div_ceil(2);
    let mut flat = false;
    for (qy, row) in quads.chunks_mut(qw).enumerate() {
        let top = qy == 0;
        let taken = runs.taken();
        if flat {
            sweep_row::<true>(&mut codewords, &mut runs, &mut north, row, top)?;
        } else {
            sweep_row::<false>(&mut codewords, &mut runs, &mut north, row, top)?;
        }
        // A run or more for every seven pairs.
        flat = 7 * (runs.taken() - taken) >= pairs;
    }
    Some(codewords.bits.read())
}

/// A row of quads of the first sweep ([`first_sweep`]), `FLAT` or not.
#[inline(always)]
fn sweep_row<const FLAT: bool>(
    codewords: &mut Codewords<'_>,
    runs: &mut Runs<'_, '_>,
    north: &mut [u16; QUADS + 3],
    row: &mut [u32],
    top: bool,
) -> Option<()> {
    let table = &CODEWORDS[usize::from(!top)];
    // A codeword's part in the row below's contexts: whether its quad's
    // lower samples are significant, the first column's and the second's.
    let lower = |codeword: u32| (codeword >> (PATTERN + 1) & 1, codeword >> (PATTERN + 3) & 1);
    // The part of the quad to the left in a context.
    let mut west = 0;
    // The context below the quad before a pair, but for the pair's part
    // in it, and whether that quad's last sample is significant.
    let (mut pending, mut before) = (0, 0);
    let mut x = 0;
    for pair in row.chunks_mut(2) {
        let (above, _) = north[x..].split_first_chunk_mut::<3>()?;
        runs.ensure();
        // A pair of quads takes 30 bits at most, so that the pair before
        // left 26 or more, of which the first look reads seven while the
        // word is filled.
        let left = codewords.bits.hold;
        codewords.bits.fill_low();
        let first = codewords.quad::<FLAT>(runs, table, u32::from(above[1]) | west, left);
        let second = if pair.len() == 2 {
            let context = u32::from(above[2]) | (first & NEXT);
            codewords.quad::<FLAT>(runs, table, context, codewords.bits.hold)
        } else {
            0
        };
        west = second & NEXT;
        // The residuals of the quads whose bound lies above its predictor
        // (T.814 7.3.6): both quads' prefixes, then their suffixes, then
        // their extensions. In the first row a MEL symbol says of two such
        // quads whether both residuals are above 2.
        let both = top && first & second & OFF != 0;
        let base = if codewords.symbol::<FLAT>(runs, both) {
            2
        } else {
            0
        };
        let head = (codewords.bits.hold & 63) as usize;
        let index = if both && base == 0 {
            256 + head
        } else {
            head | (first & OFF) as usize | ((second & OFF) << 1) as usize
        };
        let found = RESIDUALS[index];
        let suffixes = codewords.bits.hold >> (found >> 8 & 7);
        let one = suffixes & ((1 << (found >> 11 & 7)) - 1);
        let other = suffixes >> (found >> 11 & 7) & ((1 << (found >> 14 & 7)) - 1);
        // An extension follows a suffix of 28 or more, and the residual is
        // then past [`MAX_BOUND`].
        if one >= 28 || other >= 28 {
            return None;
        }
        codewords.bits.skip_entry(found);
        pair[0] = first | (base + (found >> 17 & 7) + one as u32) << RESIDUAL;
        if let Some(quad) = pair.get_mut(1) {
            *quad = second | (base + (found >> 20 & 7) + other as u32) << RESIDUAL;
        }
        let ((left, right), (after, last)) = (lower(first), lower(second));
        above[0] = ((pending | left << 2) << 7) as u16;
        above[1] = ((before | left | (right | after) << 2) << 7) as u16;
        pending = right | after | last << 2;
        before = last;
        x += 2;
    }
    north[x] = (pending << 7) as u16;
    Some(())
}

/// The ones of each lane of `of`, numbers below 16, from `ones`, which
/// has the ones of each such number. A function, as [`sixteen`] is, since
/// a closure is not always compiled with the instructions its caller
/// has.
#[inline(always)]
fn count<S: Simd>(ones: u8x16<S>, of: u32x4<S>) -> u32x4<S> {
    let index: u8x16<S> = of.bitcast();
    ones.swizzle_dyn_within_blocks(index).bitcast()
}

/// The sixteen bytes of `d` from byte `at`.
#[inline(always)]
fn sixteen<S: Simd>(simd: S, d: &[u8], at: u32) -> u8x16<S> {
    let at = at as usize;
    u8x16::from_slice(simd, &d[at..at + 16])
}

/// Where the second sweep puts a block's samples, the specialised
/// decoder's rows ([`Words`]) or a strip's ([`Held`]): eight of a row at a
/// time, and of the row after it.
trait Out<S: Simd> {
    /// The first `columns` of the eight samples of row `y` from column
    /// `x0`, `upper`, and where `lower`, of the row after it, `under`.
    fn put(
        &mut self,
        simd: S,
        at: (usize, usize, usize),
        upper: u32x8<S>,
        under: u32x8<S>,
        lower: bool,
    );

    /// Zeros in their place.
    fn zero(&mut self, at: (usize, usize, usize), lower: bool);
}

/// The specialised decoder's rows of a block `w` samples wide.
struct Words<'a> {
    rows: &'a mut [u32],
    w: usize,
}

impl<S: Simd> Out<S> for Words<'_> {
    #[inline(always)]
    fn put(
        &mut self,
        _: S,
        (y, x0, columns): (usize, usize, usize),
        upper: u32x8<S>,
        under: u32x8<S>,
        lower: bool,
    ) {
        let w = self.w;
        if columns == 8 {
            upper.store_slice(&mut self.rows[y * w + x0..][..8]);
            if lower {
                under.store_slice(&mut self.rows[(y + 1) * w + x0..][..8]);
            }
        } else {
            let mut line = [0u32; 8];
            upper.store_slice(&mut line);
            self.rows[y * w + x0..][..columns].copy_from_slice(&line[..columns]);
            if lower {
                under.store_slice(&mut line);
                self.rows[(y + 1) * w + x0..][..columns].copy_from_slice(&line[..columns]);
            }
        }
    }

    #[inline(always)]
    fn zero(&mut self, (y, x0, columns): (usize, usize, usize), lower: bool) {
        let w = self.w;
        self.rows[y * w + x0..][..columns].fill(0);
        if lower {
            self.rows[(y + 1) * w + x0..][..columns].fill(0);
        }
    }
}

/// Eight of the rows' samples as [`Held`] holds them, in the low 16 bits
/// of each lane: the sign in bit 15, the magnitude's low 15 bits below. A
/// function, as [`count`] is, since a closure is not always compiled with
/// the instructions its caller has.
#[inline(always)]
fn held8<S: Simd>(simd: S, m: u32x8<S>) -> i32x8<S> {
    let m: i32x8<S> = m.bitcast();
    ((m >> 31) & i32x8::splat(simd, -0x8000)) | (m & i32x8::splat(simd, 0x7FFF))
}

/// A strip's samples from a block's first, its rows `stride` apart, each
/// in 16 bits as [`held_i16`](crate::transform::kernels::held_i16) holds
/// one of the rows' samples: the magnitude's low 15 bits, and the sign.
struct Held<'a> {
    out: &'a mut [i16],
    stride: usize,
}

impl<S: Simd> Out<S> for Held<'_> {
    #[inline(always)]
    fn put(
        &mut self,
        simd: S,
        (y, x0, columns): (usize, usize, usize),
        upper: u32x8<S>,
        under: u32x8<S>,
        lower: bool,
    ) {
        // The narrowing keeps each lane's low 16 bits.
        let both = held8(simd, upper).narrow(held8(simd, under));
        let stride = self.stride;
        if columns == 8 {
            let (first, second) = both.split();
            first.store_slice(&mut self.out[y * stride + x0..][..8]);
            if lower {
                second.store_slice(&mut self.out[(y + 1) * stride + x0..][..8]);
            }
        } else {
            let mut line = [0i16; 16];
            both.store_slice(&mut line);
            self.out[y * stride + x0..][..columns].copy_from_slice(&line[..columns]);
            if lower {
                self.out[(y + 1) * stride + x0..][..columns].copy_from_slice(&line[8..8 + columns]);
            }
        }
    }

    #[inline(always)]
    fn zero(&mut self, (y, x0, columns): (usize, usize, usize), lower: bool) {
        let stride = self.stride;
        self.out[y * stride + x0..][..columns].fill(0);
        if lower {
            self.out[(y + 1) * stride + x0..][..columns].fill(0);
        }
    }
}

/// The second sweep (T.814 7.3.7, 7.3.8): the samples' magnitudes and
/// signs at bit-plane `plane` into `out`, from the quads' words and the
/// MagSgn bit-stream unstuffed in `d`, whose bits take `limit` bytes with
/// [`PAD`] of zeros after them, of a block `w` by `h`. Gives the bits it
/// read, and whether each quad whose exponent bound lies above its
/// predictor has a sample whose exponent reaches it (T.814 7.3.2, 7.3.7),
/// which it looks at only where `STRICT`; or nothing where a quad's
/// samples take more than [`MAX_BOUND`] or a magnitude is wider than a
/// row's samples hold or has more than `widest` bits.
///
/// Nothing a group of quads is made from goes through a scalar but the
/// four places its bytes are read from: a vector read back from scalars
/// just written waits for them to reach memory.
///
/// In line only where debug assertions are off: an unoptimised build
/// gives the decode's frame the stack of every copy put in line, and the
/// decode takes three.
#[cfg_attr(not(debug_assertions), inline(always))]
fn second_sweep<S: Simd, const STRICT: bool>(
    simd: S,
    out: &mut impl Out<S>,
    quads: &[u32],
    d: &[u8],
    limit: usize,
    (w, h, plane, widest): (usize, usize, u32, u32),
) -> Option<(usize, bool)> {
    let qw = w.div_ceil(2);
    // The bits of twice a magnitude and one, from which none may be set:
    // past the 29 planes of a row's samples, or the bits the sub-band or
    // a strict decode allows a magnitude.
    let cap = (30 - plane).min(widest.saturating_add(1));
    let d = &d[..limit + PAD];
    // A vector of quads, a lane each: the ones of a number below 16 in
    // its lowest byte, and a vector's last lane in every lane.
    let none = u32x4::splat(simd, 0);
    let ones = u8x16::from_fn(simd, |i| i.count_ones() as u8);
    let last = u8x16::from_fn(simd, |i| 12 + (i % 4) as u8);
    let end = u32x4::splat(simd, limit as u32);
    // A vector of samples, four quads' in its sixteen lanes, a quad's
    // four down its first column and then its second, as a codeword's
    // bits number them.
    let of_sample = |from: u32| u32x16::from_fn(simd, |i| from + (i % 4) as u32);
    let significant = of_sample(PATTERN);
    let (told, told_one) = (of_sample(PATTERN + 4), of_sample(PATTERN + 8));
    let zero = u32x16::splat(simd, 0);
    let one = u32x16::splat(simd, 1);
    let seven = u32x16::splat(simd, 7);
    // A lane's low byte in each of its four, and the four bytes from it.
    let spread = u8x64::from_fn(simd, |i| ((i % 16) & !3) as u8);
    let step = u8x64::from_fn(simd, |i| (i % 4) as u8);
    // The largest bound of any quad, and the largest value of any sample
    // in each of eight lanes, twice its magnitude less one: whether a
    // magnitude has bits above those a row's samples hold is looked at
    // once, of the largest.
    let mut widest = none;
    let mut largest = u32x8::splat(simd, 0);
    // In a strict decode, each quad that has a residual and no sample
    // whose exponent reaches its bound.
    let mut short = mask32x8::splat(simd, false);
    // The exponents of the row of samples above a row of quads and of its
    // own lower samples, a column of none before the first and after the
    // last.
    let mut exponents = [[0u32; SIDE + 12]; 2];
    // The bit of the bit-stream the next group of quads begins at.
    let mut pos = none;
    for (qy, row) in quads.chunks(qw).enumerate() {
        let y = 2 * qy;
        let lower = y + 1 < h;
        let [first, second] = &mut exponents;
        let (above, below) = if qy % 2 == 0 {
            (&*first, second)
        } else {
            (&*second, first)
        };
        for (group, words) in row.chunks(4).enumerate() {
            let x0 = 8 * group;
            let columns = (w - x0).min(8);
            if words.iter().all(|word| word & 15 << PATTERN == 0) {
                Out::<S>::zero(out, (y, x0, columns), lower);
                below[x0 + 1..x0 + 9].fill(0);
                continue;
            }
            let q = if let Some(four) = words.first_chunk::<4>() {
                u32x4::from_slice(simd, four)
            } else {
                let mut four = [0u32; 4];
                four[..words.len()].copy_from_slice(words);
                u32x4::from_slice(simd, &four)
            };
            let rho = (q >> PATTERN) & 15;
            // The predictor (T.814 Equation 5): 1 in the first row, whose
            // samples have none above, and for a quad of one significant
            // sample, otherwise one less than the largest exponent among
            // the four samples above the quad and to either side of it.
            let near = u32x8::from_slice(simd, &above[x0..x0 + 8])
                .max(u32x8::from_slice(simd, &above[x0 + 2..x0 + 10]));
            let (left, right) = near.split();
            let (even, odd) = left.deinterleave(right);
            let most = even.max(odd).max(u32x4::splat(simd, 2)) - 1;
            let several = (rho & (rho - 1)).simd_ne(none);
            let residual = q >> RESIDUAL;
            let bound = several.select(most, u32x4::splat(simd, 1)) + residual;
            widest = widest.max(bound);
            // In a strict decode, what the OR of a quad's values is to
            // reach where it has a residual, its bound's top bit, and
            // where it has none, nothing; a quad a pair of lanes, the
            // second none, as the values of its two columns are ORed.
            let reach = if STRICT {
                let one = u32x4::splat(simd, 1);
                let reach = residual.min(one) << (bound - one);
                reach.zip_low(none).combine(reach.zip_high(none))
            } else {
                u32x8::splat(simd, 0)
            };
            // The bits a quad's samples have: the bound for each that is
            // significant, less one where the codeword told its top bit.
            let bits = bound * count(ones, rho) - count(ones, (q >> (PATTERN + 4)) & rho);
            // The bit each quad begins at, and the next group.
            let two = bits + none.slide_within_blocks::<3>(bits);
            let through = pos + two + none.slide_within_blocks::<2>(two);
            let from = through - bits;
            let whole: u8x16<S> = through.bitcast();
            pos = whole.swizzle_dyn_within_blocks(last).bitcast();
            // The sixteen bytes from the byte each begins in.
            let at = (from >> 3).min(end);
            let bytes = [
                sixteen(simd, d, at[0]),
                sixteen(simd, d, at[1]),
                sixteen(simd, d, at[2]),
                sixteen(simd, d, at[3]),
            ];
            let stream = bytes[0]
                .combine(bytes[1])
                .combine(bytes[2].combine(bytes[3]));
            // Each quad's codeword, with the bound below it and the bit
            // of a byte it begins at above that, in its four samples'
            // lanes.
            let p = (q & (0xFFF << PATTERN)) | bound | ((from & 7) << 7);
            let (left, right) = (p.zip_low(p), p.zip_high(p));
            let p = left
                .zip_low(left)
                .combine(left.zip_high(left))
                .combine(right.zip_low(right).combine(right.zip_high(right)));
            // All ones where the sample is significant.
            let on = zero - ((p >> significant) & one);
            let each = p & u32x16::splat(simd, 31);
            // The bits the sample has in the MagSgn bit-stream, and the
            // bits its quad's samples before it have.
            let taken = (each - ((p >> told) & one)) & on;
            let pairs = taken + zero.slide_within_blocks::<3>(taken);
            let before = pairs + zero.slide_within_blocks::<2>(pairs) - taken;
            // The bit of the sixteen bytes it begins at.
            let from = before + ((p >> 7) & seven);
            let bytes: u8x64<S> = (from >> 3).bitcast();
            let index = bytes.swizzle_dyn_within_blocks(spread) + step;
            // The four bytes it begins in, from its first bit, and of
            // those the bits it has: less the bits above them.
            let four: u32x16<S> = stream.swizzle_dyn_within_blocks(index).bitcast();
            let read = four >> (from & seven);
            let read = read - ((read >> taken) << taken);
            // The value read, with the top bit the codeword told: twice
            // the magnitude less one, and the sign.
            let v = read | (((p >> told_one) & one) << taken);
            // Twice the magnitude and one.
            let doubled = (v | one) + u32x16::splat(simd, 2);
            let sample = ((doubled << plane) | ((v & one) << 31)) & on;
            // A quad's samples run down its first column and then its
            // second: the even ones are the upper row's, the odd ones the
            // lower row's.
            let (left, right) = sample.split();
            let (upper, under) = left.deinterleave(right);
            // The exponents of the lower samples (T.814 7.3.2), the bits
            // of twice the magnitude less one: the exponent of the number
            // as a float, of a number that keeps its top bit and rounds
            // to no power of two above it.
            let values = (v | one) & on;
            let (left, right) = values.split();
            let value = left.unzip_high(right);
            largest = largest.max(left.max(right));
            if STRICT {
                // The largest exponent of a quad's samples, the bits of the
                // OR of their values, is at most its bound, and reaches it
                // where that OR reaches the bound's top bit: looked at from
                // the OR of the upper samples' values and the lower ones',
                // a column a lane, and of a quad's two columns, in the
                // first lane of each pair. Values are below 2^25.
                let column = left.unzip_low(right) | value;
                let pairs: u64x4<S> = column.bitcast();
                let next: u32x8<S> = (pairs >> 32).bitcast();
                let any: i32x8<S> = (column | next).bitcast();
                let reach: i32x8<S> = reach.bitcast();
                short |= reach.simd_gt(any);
            }
            let top: i32x8<S> = (value & !(value >> 1)).bitcast();
            let float: u32x8<S> = f32x8::float_from(top).bitcast();
            let bias = u32x8::splat(simd, 126);
            ((float >> 23).max(bias) - bias).store_slice(&mut below[x0 + 1..x0 + 9]);
            out.put(simd, (y, x0, columns), upper, under, lower);
        }
    }
    // A magnitude wider than a row's samples hold, the 29 planes of the
    // specialised decoder's, or than a strict decode allows: twice it and
    // one has a bit from `cap` on, so that its value, odd, is 2^cap - 1 or
    // more.
    let wide = (largest + u32x8::splat(simd, 1)) >> cap;
    let over = widest.simd_gt(u32x4::splat(simd, MAX_BOUND)).any_true()
        || wide.simd_ne(u32x8::splat(simd, 0)).any_true();
    let reached = !STRICT || !short.any_true();
    (!over).then_some((pos[0] as usize, reached))
}
