//! HT code-blocks (T.814 clause 7): High-Throughput JPEG 2000's block
//! coder, decoded here into the generic decoder's coefficients, and by
//! the specialised decoder ([`fast`]) into its rows where a block is one
//! it takes.
//!
//! An HT code-block's passes come in HT sets of three (T.814 Annex B). A
//! set's cleanup pass codes every sample's magnitude down to its bit-plane
//! at once, and its sign; the significance propagation and magnitude
//! refinement passes after it code the plane below as Part 1's do under
//! selective arithmetic coding bypass. A decoder takes one set, the last
//! that has a cleanup pass, since each set codes the block over again; and
//! where that set's cleanup segment is damaged, the last before it that is
//! not.
//!
//! The cleanup pass's bytes hold three bit-streams. Samples are taken in
//! quads of two by two. For each quad, the VLC bit-stream, read backwards
//! from the segment's end, gives which samples are significant and a bound
//! on the bits their magnitudes take, coded against the quads above; the
//! MEL bit-stream, an adaptive run-length code read forwards from the
//! middle, says of a quad with nothing significant beside it whether it
//! has anything significant itself; and the MagSgn bit-stream, read
//! forwards from the start, holds the magnitude and sign bits.
//!
//! The VLC and MEL bit-streams depend on no magnitude, so the pass is
//! decoded in two sweeps: the first reads them into a word for each quad,
//! and the second reads the magnitudes, each quad's bound predicted from
//! the magnitudes of the row above it. A quad's word waits in the place of
//! its top left sample's magnitude, which the second sweep then writes
//! over, so the decoder holds nothing but the generic decoder's buffers.
//!
//! Damage T.814 gives no meaning to (a segment whose lengths are
//! impossible, a VLC or MagSgn bit-stream that runs out) leaves the
//! block's coefficients all zero, where no earlier set decodes, and so
//! does a magnitude that reaches past the [`MAX_PLANES`] bit-planes a
//! decoder holds, counted from the lowest it keeps. The other bit-streams
//! it gives bits past their bytes, and those are no damage: the MEL
//! bit-stream ones, and a refinement segment's two zeros (7.1.3, 7.1.5,
//! 7.1.6).
//!
//! A cleanup pass's magnitudes may reach above the block's bit-planes,
//! into its zero bit-planes: T.814 counts those among the bit-planes an HT
//! set skips (S_blk, B.3) and gives them the magnitude's high bits (7.6),
//! and T.803's HTJ2K codestreams, which count the planes above a block's
//! first set with its zero bit-planes, have such magnitudes. Only bits
//! above the sub-band's Mb and its region-of-interest shift
//! ([`Block::top`]), which 7.6 gives no place, are wrong. A set whose
//! magnitudes have them is damaged, as one past [`MAX_PLANES`] is, so
//! that no coefficient passes the bit-planes its sub-band declares, by
//! which the decoder sizes the samples it synthesises. A strict decode
//! also finds a fault of the block in a magnitude past the bound its
//! codestream's CAP marker segment declares ([`Strict::magb`]), and in a
//! quad's exponent bound U_q that lies above its predictor and above
//! every exponent of its samples: where the bound passes the predictor,
//! T.814 has it the largest of them (7.3.2), its residual the least that
//! holds them (7.3.7), and no decoder needs either.
//!
//! A block of more bit-planes than a magnitude holds keeps its
//! [`MAX_PLANES`] most significant, as the generic decoder does. A cleanup
//! pass codes every plane down to its own together, so one that lies below
//! the planes kept is read whole, its magnitudes in 128 bits, and each is
//! cut to the planes kept as it is stored; the exponents the row below
//! predicts from, which the cut magnitudes no longer tell, wait in the
//! high bits of the samples' flags.

mod fast;
#[cfg(test)]
mod reference;
pub(crate) mod tables;

use std::ops::Range;

use super::{
    Block, Decoder, Faults, MAX_PLANES, NEG, NEIGHBOURS, SIG, Strict, VISITED, grow, holds_marker,
};
use crate::codestream::block_style;
use crate::tile::Contribution;
use tables::DECODE;

/// The most bytes of an HT cleanup segment that its MEL and VLC
/// byte-streams take together, Scup (T.814 7.1.1).
const MAX_SUFFIX: usize = 4079;

/// Whether an HT cleanup segment may be `len` bytes long, Lcup (T.814
/// 7.1.1: 2 <= Lcup < 65535).
const fn cleanup_length(len: usize) -> bool {
    2 <= len && len < 65535
}

/// The bytes the MEL and VLC byte-streams take together at the end of the
/// HT cleanup segment `d`, Scup, which its last two bytes give; or `None`
/// where they give a length no HT cleanup segment has, or `d` is of a
/// length none is (T.814 7.1.1: 2 <= Scup <= min(Lcup, 4079)). Both
/// decoders, and Tier-2 telling a code-block's kind, take it from here.
pub(crate) fn suffix_len(d: &[u8]) -> Option<usize> {
    let len = d.len();
    if !cleanup_length(len) {
        return None;
    }
    let suffix = 16 * usize::from(d[len - 1]) + usize::from(d[len - 2] & 15);
    (2..=len.min(MAX_SUFFIX))
        .contains(&suffix)
        .then_some(suffix)
}

/// The most bytes an HT refinement segment has (T.814 7.1.1: Lref <
/// 2047).
const MAX_REFINEMENT: usize = 2046;

/// Whether the HT cleanup segment `d` breaks the rule of T.814 7.1.1 that
/// leaves one decodable: where its suffix leaves the MagSgn byte-stream
/// bytes, the last of them, byte Pcup-1, is not 0xFF, which an encoder
/// drops and a decoder puts back.
fn cleanup_irregular(d: &[u8]) -> bool {
    suffix_len(d).is_some_and(|suffix| suffix < d.len() && d[d.len() - suffix - 1] == 0xFF)
}

/// Whether the HT refinement segment `d` breaks a rule of T.814 7.1.1,
/// none of which keeps it from being decoded: it is shorter than 2047
/// bytes, and its last byte is not 0xFF.
fn refinement_irregular(d: &[u8]) -> bool {
    d.len() > MAX_REFINEMENT || d.last() == Some(&0xFF)
}

/// The first byte of the MagSgn or SigProp byte-stream `d` that follows
/// one of 0xFF and has its top bit set. That bit is stuffed, and a
/// decoder that takes the byte for its bits finds an error there (T.814
/// 7.1.2, 7.1.5); one it takes no bits from, such as padding after the
/// last it reads, is no error.
fn first_unstuffed(d: &[u8]) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    let unstuffed = |p: &[u8]| p[0] == 0xFF && p[1] > 0x7F;
    let (chunks, _) = d.as_chunks::<8>();
    let mut base = 0;
    // Eight bytes at a time, looking closer only where one is 0xFF.
    for chunk in chunks {
        let v = !u64::from_le_bytes(*chunk);
        if v.wrapping_sub(ONES) & !v & (ONES << 7) != 0 {
            let end = (base + 9).min(d.len());
            if let Some(i) = d[base..end].windows(2).position(unstuffed) {
                return Some(base + i + 1);
            }
        }
        base += 8;
    }
    let i = d[base..].windows(2).position(unstuffed)?;
    Some(base + i + 1)
}

/// Where a sample's magnitude exponent waits in its flags, above the bits
/// the passes use, while a cleanup pass below the planes kept is decoded.
const EXPONENT: u32 = 16;

/// The MEL code's exponents (T.814 Table 2).
pub(crate) const MEL_E: [u32; 13] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 5];

/// The HT set of a code-block that a decoder takes (T.814 B.3): the last
/// whose cleanup segment holds bytes.
#[derive(Debug, PartialEq, Eq)]
struct Set {
    /// The sets of three passes before it, placeholder passes among them:
    /// its cleanup pass codes down to that many bit-planes below the first
    /// the block codes.
    index: u32,
    /// The contributions that hold its cleanup segment.
    cleanup: Range<usize>,
    /// Those that hold its refinement segment, and the passes they hold.
    refinement: Range<usize>,
    refinement_passes: u32,
    /// Whether contributions before set `below` but outside this one hold
    /// bytes: those of sets it supersedes, or a refinement segment of a set
    /// whose cleanup segment holds none ([`outside_faults`]).
    outside: bool,
}

impl Set {
    /// The passes of the set a decoder decodes, Z_blk (T.814 B.3), where
    /// its cleanup pass codes bit-plane `plane` of the block's
    /// `contributions`: the cleanup pass, and the refinement passes after
    /// it where their segment holds bytes and a bit-plane lies below for
    /// them to code. Gives too whether the headers gave refinement passes
    /// where none does.
    fn passes(&self, contributions: &[Contribution], plane: u32) -> (u32, bool) {
        if self.refinement_passes == 0 {
            return (1, false);
        }
        // The refinement passes code the plane below, which is none.
        if plane == 0 {
            return (1, true);
        }
        // The passes of a refinement segment that holds nothing are not
        // decoded.
        let refinement = &contributions[self.refinement.clone()];
        if refinement.iter().all(|c| c.len == 0) {
            return (1, false);
        }
        (1 + self.refinement_passes.min(2), false)
    }
}

/// Finds the HT set to decode among a code-block's contributions: the
/// last of those before set `below` whose cleanup segment holds bytes, or
/// none where there is none.
///
/// The passes before the first cleanup pass are placeholders, three for
/// each bit-plane skipped, and hold no bytes (T.814 B.1); the first
/// codeword segment that holds any ends with the first cleanup pass. From
/// there a cleanup pass is a segment of its own, and the two passes after
/// it share the next (B.2).
///
/// # Errors
///
/// Where the first segment that holds bytes does not end where a cleanup
/// pass can lie.
fn find_set(contributions: &[Contribution], below: u32) -> Result<Option<Set>, ()> {
    let mut set: Option<Set> = None;
    let mut outside = false;
    let mut started = false;
    // Passes before the segment.
    let mut before = 0u32;
    let mut i = 0;
    while i < contributions.len() {
        let mut j = i + 1;
        while j < contributions.len() && !contributions[j].new_segment {
            j += 1;
        }
        let segment = &contributions[i..j];
        let passes = segment
            .iter()
            .fold(0u32, |n, c| n.saturating_add(c.passes.into()));
        let holds_bytes = segment.iter().any(|c| c.len > 0);
        let end = before.saturating_add(passes);
        if !started {
            if holds_bytes {
                if passes == 0 || !(end - 1).is_multiple_of(3) {
                    return Err(());
                }
                started = true;
                if (end - 1) / 3 >= below {
                    break;
                }
                set = Some(Set {
                    index: (end - 1) / 3,
                    cleanup: i..j,
                    refinement: j..j,
                    refinement_passes: 0,
                    outside: false,
                });
            }
        } else if before.is_multiple_of(3) {
            // A set whose cleanup segment is empty skips a bit-plane, and
            // its refinement segment is empty with it.
            if holds_bytes {
                if before / 3 >= below {
                    break;
                }
                // It supersedes the set before it.
                outside = true;
                set = Some(Set {
                    index: before / 3,
                    cleanup: i..j,
                    refinement: j..j,
                    refinement_passes: 0,
                    outside: false,
                });
            }
        } else if let Some(s) = &mut set
            && s.index == before / 3
        {
            if s.refinement_passes == 0 {
                s.refinement.start = i;
            }
            s.refinement.end = j;
            s.refinement_passes += passes;
        } else {
            // A refinement segment of a set of no cleanup bytes, which
            // should hold none either (T.814 B.3).
            outside |= holds_bytes;
        }
        before = end;
        i = j;
    }
    if let Some(s) = &mut set {
        s.outside = outside;
    }
    Ok(set)
}

/// Adds to `faults` what T.814's rules for an HT code-block's segments
/// find in its `contributions` outside the `taken` ones, the set a decoder
/// takes, the last: the sets before it, which it supersedes and a decode
/// of fewer layers takes, and the refinement segments of sets after it,
/// of no cleanup bytes ([`Set::outside`]). A marker in any of them is one
/// in the block's data (7.1.1). A refinement segment that holds bytes
/// where its set's cleanup segment holds none (B.3), a cleanup segment of
/// an impossible length or with 0xFF at byte Pcup-1, and a refinement
/// segment of 2047 bytes or more or that ends with 0xFF (7.1.1), are
/// irregular. The segments are read as [`find_set`] reads them, and `buf`
/// holds each one's bytes in turn.
#[cold]
fn outside_faults(
    faults: &mut Faults,
    buf: &mut Vec<u8>,
    data: &[u8],
    contributions: &[Contribution],
    taken: &Range<usize>,
) {
    // The last set so far whose cleanup segment holds bytes.
    let mut last = None;
    // Passes before the segment.
    let mut before = 0u32;
    let mut i = 0;
    while i < contributions.len() {
        let mut j = i + 1;
        while j < contributions.len() && !contributions[j].new_segment {
            j += 1;
        }
        let segment = &contributions[i..j];
        let passes = segment
            .iter()
            .fold(0u32, |n, c| n.saturating_add(c.passes.into()));
        let end = before.saturating_add(passes);
        if segment.iter().any(|c| c.len > 0) {
            // The first segment that holds bytes ends with a cleanup pass,
            // and from there one in a cleanup pass's place is one.
            let cleanup = last.is_none() || before.is_multiple_of(3);
            if last.is_none() {
                last = Some(end.saturating_sub(1) / 3);
            } else if cleanup {
                last = Some(before / 3);
            } else if last != Some(before / 3) {
                faults.irregular = true;
            }
            if !taken.contains(&i) {
                buf.clear();
                for c in segment {
                    buf.extend_from_slice(&data[c.range()]);
                }
                faults.marker |= holds_marker(buf);
                faults.irregular |= if cleanup {
                    suffix_len(buf).is_none() || cleanup_irregular(buf)
                } else {
                    refinement_irregular(buf)
                };
            }
        }
        before = end;
        i = j;
    }
}

/// A bit-stream read forwards, each byte's lowest bit first, where the
/// byte after one of 0xFF holds seven bits: the MagSgn and SigProp
/// bit-streams (T.814 7.1.2 and 7.1.5).
struct Forward<'a> {
    data: &'a [u8],
    pos: usize,
    /// The bits taken from the bytes and not yet read, the next the
    /// lowest, and how many they are.
    hold: u64,
    bits: u32,
    /// How many of them, the last, come from past the end of the data.
    absent: u32,
    after_ff: bool,
    /// Whether the data is followed by one byte of 0xFF, as the MagSgn
    /// byte-stream is.
    ones: bool,
    /// Whether a bit was read from past the end of the data.
    overrun: bool,
}

impl<'a> Forward<'a> {
    /// The MagSgn bit-stream of the bytes before a cleanup segment's
    /// suffix: a byte of 0xFF may follow them, which an encoder drops.
    fn magsgn(data: &'a [u8]) -> Self {
        Self::new(data, true)
    }

    /// The SigProp bit-stream of a refinement segment, with zeros past
    /// its end.
    fn sigprop(data: &'a [u8]) -> Self {
        Self::new(data, false)
    }

    fn new(data: &'a [u8], ones: bool) -> Self {
        Self {
            data,
            pos: 0,
            hold: 0,
            bits: 0,
            absent: 0,
            after_ff: false,
            ones,
            overrun: false,
        }
    }

    #[inline]
    fn fill(&mut self) {
        while self.bits <= 56 {
            let n = if self.after_ff { 7 } else { 8 };
            let byte = match self.data.get(self.pos) {
                Some(&b) => b,
                None if self.ones && self.pos == self.data.len() => 0xFF,
                None => {
                    self.absent += n;
                    0
                }
            };
            self.pos += 1;
            self.hold |= u64::from(byte & (0xFF >> (8 - n))) << self.bits;
            self.bits += n;
            self.after_ff = byte == 0xFF;
        }
    }

    /// The next `n` bits, at most 32, the first the lowest.
    #[inline]
    fn take(&mut self, n: u32) -> u64 {
        self.fill();
        let v = self.hold & ((1 << n) - 1);
        self.hold >>= n;
        self.bits -= n;
        if self.bits < self.absent {
            self.overrun = true;
            self.absent = self.bits;
        }
        v
    }

    /// The next `n` bits, at most 64.
    #[inline]
    fn read(&mut self, n: u32) -> u64 {
        if n <= 32 {
            self.take(n)
        } else {
            let low = self.take(32);
            low | self.take(n - 32) << 32
        }
    }

    /// Whether any bit of byte `at` of the data was read: whether the
    /// bits taken from it and the bytes after it are more than those not
    /// yet read.
    fn took(&self, at: usize) -> bool {
        let byte = |k: usize| match self.data.get(k) {
            Some(&b) => b,
            None if self.ones && k == self.data.len() => 0xFF,
            None => 0,
        };
        let taken: u32 = (at..self.pos)
            .map(|k| if k > 0 && byte(k - 1) == 0xFF { 7 } else { 8 })
            .sum();
        taken > self.bits
    }
}

/// A bit-stream read backwards from the end of its bytes, each byte's
/// lowest bit first, where a byte whose low seven bits are all set holds
/// seven if the byte read before it was above 0x8F: the VLC and MagRef
/// bit-streams (T.814 7.1.4 and 7.1.6).
struct Backward<'a> {
    data: &'a [u8],
    /// The bytes left to take are `data[first..pos]`, the last first.
    pos: usize,
    first: usize,
    hold: u64,
    bits: u32,
    absent: u32,
    last: u8,
    overrun: bool,
}

impl<'a> Backward<'a> {
    /// The VLC bit-stream of a cleanup segment whose last two bytes have
    /// had the suffix length's bits set, which ends before byte `prefix`.
    /// It starts with the high four bits of the second-last byte.
    fn vlc(data: &'a [u8], prefix: usize) -> Self {
        let last = data[data.len() - 2];
        let hold = u64::from(last >> 4);
        let bits = if hold & 7 < 7 { 4 } else { 3 };
        Self {
            data,
            pos: data.len() - 2,
            first: prefix,
            hold: hold & ((1 << bits) - 1),
            bits,
            absent: 0,
            last,
            overrun: false,
        }
    }

    /// The MagRef bit-stream of a refinement segment, with zeros before
    /// its start.
    fn magref(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: data.len(),
            first: 0,
            hold: 0,
            bits: 0,
            absent: 0,
            last: 0xFF,
            overrun: false,
        }
    }

    #[inline]
    fn fill(&mut self) {
        while self.bits <= 56 {
            let byte = if self.pos > self.first {
                self.pos -= 1;
                self.data[self.pos]
            } else {
                self.absent += 8;
                0
            };
            let n = if self.last > 0x8F && byte & 0x7F == 0x7F {
                7
            } else {
                8
            };
            self.hold |= u64::from(byte & (0xFF >> (8 - n))) << self.bits;
            self.bits += n;
            self.last = byte;
        }
    }

    /// The next `n` bits, at most 32, without reading them.
    #[inline]
    fn peek(&mut self, n: u32) -> u32 {
        self.fill();
        (self.hold & ((1 << n) - 1)) as u32
    }

    #[inline]
    fn skip(&mut self, n: u32) {
        self.hold >>= n;
        self.bits -= n;
        if self.bits < self.absent {
            self.overrun = true;
            self.absent = self.bits;
        }
    }

    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.skip(n);
        v
    }

    /// A U-VLC prefix (T.814 Table 3): 1, 2, 3 or 5.
    #[inline]
    fn prefix(&mut self) -> u32 {
        let b = self.peek(3);
        let (value, len) = if b & 1 != 0 {
            (1, 1)
        } else if b & 2 != 0 {
            (2, 2)
        } else if b & 4 != 0 {
            (3, 3)
        } else {
            (5, 3)
        };
        self.skip(len);
        value
    }

    /// The U-VLC suffix that follows `prefix`: a bit after 3, five after 5.
    #[inline]
    fn suffix(&mut self, prefix: u32) -> u32 {
        match prefix {
            3 => self.take(1),
            5 => self.take(5),
            _ => 0,
        }
    }

    /// The U-VLC extension that follows `suffix`: four bits after 28 or
    /// more.
    #[inline]
    fn extension(&mut self, suffix: u32) -> u32 {
        if suffix >= 28 { self.take(4) } else { 0 }
    }
}

/// The MEL decoder (T.814 7.1.3 and 7.3.3) over a cleanup segment whose
/// last two bytes have had the suffix length's bits set: bits read
/// forwards from the suffix's start, each byte's highest first, and ones
/// past the segment's end.
struct Mel<'a> {
    data: &'a [u8],
    /// The byte the word's next bits come from.
    pos: usize,
    /// The bits not yet read, the next the highest, and how many of them
    /// are counted: below those the word may hold the bits that follow,
    /// which the next fill gives it again.
    word: u64,
    held: u32,
    /// Whether the last byte counted is 0xFF, so that the next has seven
    /// bits.
    after_ff: bool,
    k: usize,
    run: u32,
    one: bool,
}

impl<'a> Mel<'a> {
    fn new(data: &'a [u8], prefix: usize) -> Self {
        Self {
            data,
            pos: prefix,
            word: 0,
            held: 0,
            after_ff: false,
            k: 0,
            run: 0,
            one: false,
        }
    }

    /// Fills the word to 57 bits or more: eight bytes at once where none
    /// of them, nor the byte before them, is 0xFF, and otherwise a byte at
    /// a time.
    #[inline]
    fn fill(&mut self) {
        const ONES: u64 = 0x0101_0101_0101_0101;
        if !self.after_ff
            && let Some(eight) = self.data.get(self.pos..).and_then(|d| d.first_chunk::<8>())
        {
            let word = u64::from_be_bytes(*eight);
            // No byte of the eight is 0xFF: they are 64 bits as they are.
            if (!word).wrapping_sub(ONES) & word & (ONES << 7) == 0 {
                self.word |= word >> self.held;
                self.pos += ((63 - self.held) >> 3) as usize;
                self.held |= 0x38;
                return;
            }
        }
        while self.held <= 56 {
            let n = if self.after_ff { 7 } else { 8 };
            let byte = self.data.get(self.pos).map_or(0xFF, |&b| b);
            self.pos += 1;
            self.word |= u64::from(byte & (0xFF >> (8 - n))) << (64 - n - self.held);
            self.held += n;
            self.after_ff = byte == 0xFF;
        }
    }

    /// The next run of MEL symbols: the zeros it has, and whether a one
    /// ends it.
    fn next_run(&mut self) -> (u32, bool) {
        // A run takes six bits at the most.
        if self.held < 6 {
            self.fill();
        }
        let e = MEL_E[self.k];
        if self.word >> 63 == 1 {
            self.k = (self.k + 1).min(12);
            self.word <<= 1;
            self.held -= 1;
            (1 << e, false)
        } else {
            let run = (self.word << 1 >> 1 >> (63 - e)) as u32;
            self.word <<= 1 + e;
            self.held -= 1 + e;
            self.k = self.k.saturating_sub(1);
            (run, true)
        }
    }

    /// The next MEL symbol.
    #[inline]
    fn symbol(&mut self) -> u32 {
        if self.run == 0 && !self.one {
            (self.run, self.one) = self.next_run();
        }
        if self.run > 0 {
            self.run -= 1;
            0
        } else {
            self.one = false;
            1
        }
    }
}

/// The magnitude exponent (T.814 7.3.2) of a coefficient the cleanup pass
/// at bit-plane `plane` stored as `m`: twice its magnitude and one, at
/// that plane.
#[inline]
fn exponent(m: u64, plane: u32) -> u32 {
    if m == 0 {
        0
    } else {
        64 - ((m >> plane) - 2).leading_zeros()
    }
}

/// The most bits a magnitude of the HT cleanup pass at bit-plane `plane` of
/// `blk` may have: up to the sub-band's Mb and its region-of-interest
/// shift, S_blk + 1 of them (T.814 7.6), past which a set is damaged.
#[inline]
fn widest(blk: &Block<'_>, plane: u32) -> u32 {
    blk.top.saturating_sub(plane)
}

/// The most bits a magnitude of the HT cleanup pass at bit-plane `plane` of
/// `blk` may have where a strict decode looks ([`Strict`]): within
/// [`widest`] and the magnitude bound the codestream declares (A.3.7). A
/// lenient decode allows any.
#[inline]
fn declared(blk: &Block<'_>, plane: u32) -> Option<u32> {
    blk.strict.map(|s: Strict| widest(blk, plane).min(s.magb))
}

/// Whether the specialised decoder takes an HT code-block of this size
/// and depth, as it takes Part 1's: its rows hold so many bit-planes, and
/// a decoder has room for a block of such sides.
pub(crate) fn goes_fast(width: u32, height: u32, planes: u32) -> bool {
    width <= super::fast::MAX_SIDE
        && height <= super::fast::MAX_SIDE
        && planes <= super::fast::MAX_PLANES
}

/// The bytes a decoder's copy of an HT code-block's codewords takes, of a
/// block whose contributions hold `bytes`: the specialised decoder's copy
/// of a cleanup segment, which is the longer.
pub(crate) const fn copy_room(bytes: usize) -> usize {
    // Every byte counted as the segment that takes the most of each.
    fast::room(bytes, bytes).saturating_sub(bytes.saturating_mul(2))
}

impl Decoder {
    /// Decodes an HT code-block: the passes of one HT set. Its
    /// coefficients are then read as either Part 1 decoder's are, the
    /// specialised one's where [`fast_used`](Self::fast_used) says so.
    pub(super) fn decode_ht(&mut self, data: &[u8], blk: &Block<'_>) -> Faults {
        if let Some((faults, _)) = self.decode_ht_fast(data, blk, None) {
            self.fast_used = true;
            self.dropped = 0;
            return faults;
        }
        self.decode_ht_generic(data, blk)
    }

    /// [`decode_ht`](Self::decode_ht), where the specialised decoder writes
    /// a block's samples itself to `held`, `(samples, stride)`, a strip's
    /// from the block's first, rows `stride` apart, held as
    /// [`held_i16`](crate::transform::kernels::held_i16) holds them, where
    /// it can: a block it takes whose set has a cleanup pass alone, in a
    /// lenient decode. Gives too whether it did, where its rows then hold
    /// nothing of use; where it did not, `held` may hold some of them.
    pub(crate) fn decode_ht_held(
        &mut self,
        data: &[u8],
        blk: &Block<'_>,
        held: Option<(&mut [i16], usize)>,
    ) -> (Faults, bool) {
        if let Some(decoded) = self.decode_ht_fast(data, blk, held) {
            self.fast_used = true;
            self.dropped = 0;
            return decoded;
        }
        (self.decode_ht_generic(data, blk), false)
    }

    /// Decodes an HT code-block into the specialised decoder's rows, or
    /// where it can into `held` ([`fast::decode`]), where it is one that
    /// decoder takes ([`goes_fast`]) and its last set decodes there; and
    /// otherwise gives nothing, and leaves the block to
    /// [`decode_ht_generic`](Self::decode_ht_generic).
    fn decode_ht_fast(
        &mut self,
        data: &[u8],
        blk: &Block<'_>,
        strip: Option<(&mut [i16], usize)>,
    ) -> Option<(Faults, bool)> {
        if !goes_fast(blk.width, blk.height, blk.planes) || blk.width == 0 || blk.height == 0 {
            return None;
        }
        let set = find_set(blk.contributions, u32::MAX).ok()??;
        let plane = (blk.planes.checked_sub(1)?).checked_sub(set.index)?;
        let (passes, too_many_passes) = set.passes(blk.contributions, plane);
        let mut faults = Faults {
            too_many_passes,
            ..Faults::default()
        };
        let refinement = &blk.contributions[set.refinement.clone()];
        // Segments the decoder does not take, or too long for a copy of
        // them to be held, are left before any is copied.
        let held = |range: &Range<usize>| {
            let lens = blk.contributions[range.clone()].iter();
            lens.fold(0usize, |sum, c| sum.saturating_add(c.len as usize))
        };
        let cleanup = held(&set.cleanup);
        let most = held(&set.refinement);
        if !cleanup_length(cleanup) || fast::room(cleanup, most) > isize::MAX as usize {
            return None;
        }
        let mut buf = std::mem::take(&mut self.buf);
        if set.outside {
            let taken = set.cleanup.start..set.refinement.end;
            outside_faults(&mut faults, &mut buf, data, blk.contributions, &taken);
        }
        // Each segment's bytes, with room after them for their bit-streams
        // unstuffed. What the room holds from an earlier block is never
        // read: each bit-stream is unstuffed into it, with the zeros after
        // it that a reader takes, before it is read. A marker in the
        // cleanup segment the specialised decoder finds as it unstuffs
        // it. The refinement segment's bytes are held to T.814's rules
        // whether or not its passes are decoded.
        let room = fast::room(cleanup, most);
        if buf.len() < room {
            buf.resize(room, 0);
        }
        let copy = |buf: &mut [u8], at: usize, range: Range<usize>| {
            let mut at = at;
            for c in &blk.contributions[range] {
                buf[at..at + c.len as usize].copy_from_slice(&data[c.range()]);
                at += c.len as usize;
            }
        };
        copy(&mut buf, 0, set.cleanup);
        let start = fast::after(cleanup);
        if !refinement.is_empty() {
            copy(&mut buf, start, set.refinement.clone());
            let bytes = &buf[start..start + most];
            faults.marker |= holds_marker(bytes);
            faults.irregular |= refinement_irregular(bytes);
        }
        let after = fast::Refinement {
            len: most,
            passes: passes - 1,
            vcausal: blk.style & block_style::VCAUSAL != 0,
        };
        let (w, h) = (blk.width as usize, blk.height as usize);
        let (rows, quads) = self.fast.lend(w, h);
        let strict = declared(blk, plane);
        let most = strict.unwrap_or_else(|| widest(blk, plane));
        let decoded = fast::decode(
            self.level,
            rows,
            quads,
            &mut buf,
            cleanup,
            &after,
            w,
            h,
            plane,
            (most, strict.is_some()),
            strip,
        );
        self.buf = buf;
        let (irregular, marker, wrote) = decoded?;
        faults.irregular |= irregular;
        faults.marker |= marker;
        Some((faults, wrote))
    }

    /// The generic HT decoder: every size and depth, every set where the
    /// last does not decode, into the generic decoder's coefficients.
    pub(crate) fn decode_ht_generic(&mut self, data: &[u8], blk: &Block<'_>) -> Faults {
        self.fast_used = false;
        // Of more bit-planes than a magnitude holds, the most significant
        // are kept, as the generic decoder keeps them.
        let dropped = blk.planes.saturating_sub(MAX_PLANES);
        self.dropped = dropped;
        let (w, h) = (blk.width as usize, blk.height as usize);
        self.width = w;
        self.height = h;
        self.stride = w + 2;
        self.flags.clear();
        grow(&mut self.flags, self.stride * (h + 2));
        self.mags.clear();
        grow(&mut self.mags, w * h);
        let mut faults = Faults::default();
        if blk.planes == 0 || w == 0 || h == 0 {
            return faults;
        }
        let mut buf = std::mem::take(&mut self.buf);
        // The last set that has a cleanup pass, and while that one does
        // not decode, the last before it.
        let mut below = u32::MAX;
        loop {
            let set = match find_set(blk.contributions, below) {
                Ok(Some(set)) => set,
                Ok(None) => break,
                Err(()) => {
                    faults.damaged = true;
                    break;
                }
            };
            if below == u32::MAX && set.outside {
                let taken = set.cleanup.start..set.refinement.end;
                outside_faults(&mut faults, &mut buf, data, blk.contributions, &taken);
            }
            below = set.index;
            // The cleanup pass's bit-plane, counted from the lowest: Part
            // 1's cleanup pass of the same place among the passes codes it.
            let Some(plane) = (blk.planes - 1).checked_sub(set.index) else {
                faults.too_many_passes = true;
                continue;
            };
            // Where it lies among the planes kept, or how far below them.
            let (kept, cut) = match plane.checked_sub(dropped) {
                Some(kept) => (kept, 0),
                None => (0, dropped - plane),
            };
            let (mut passes, too_many_passes) = set.passes(blk.contributions, plane);
            faults.too_many_passes |= too_many_passes;
            // The refinement passes code the plane below, which is one not
            // kept.
            if kept == 0 {
                passes = 1;
            }
            // The refinement segment's bytes are held to T.814's rules
            // whether or not its passes are decoded.
            buf.clear();
            for c in &blk.contributions[set.cleanup] {
                buf.extend_from_slice(&data[c.range()]);
            }
            let cleanup = buf.len();
            for c in &blk.contributions[set.refinement] {
                buf.extend_from_slice(&data[c.range()]);
            }
            let (cup, refinement) = buf.split_at_mut(cleanup);
            faults.marker |= holds_marker(cup) || holds_marker(refinement);
            faults.irregular |= refinement_irregular(refinement);
            let most = (widest(blk, plane), declared(blk, plane));
            if let Some(irregular) = self.ht_cleanup(cup, kept, passes > 1, cut, most) {
                faults.irregular |= irregular;
                if passes > 1 {
                    let vcausal = blk.style & block_style::VCAUSAL != 0;
                    faults.irregular |= self.ht_significance(refinement, kept - 1, vcausal);
                }
                if passes > 2 {
                    self.ht_refinement(refinement, kept - 1);
                }
                break;
            }
            faults.damaged = true;
            self.flags.fill(0);
            self.mags.fill(0);
        }
        self.buf = buf;
        faults
    }

    /// Decodes the HT cleanup pass (T.814 7.3) of the segment `d`, telling
    /// each significant sample's neighbours of it where `neighbours` says
    /// passes follow that ask. The pass's bit-plane is `plane` of those
    /// the block keeps, or lies `cut` planes below the lowest of them.
    /// A magnitude may have `widest` bits at the most ([`widest`]), and in a
    /// strict decode `strict` ([`declared`]).
    ///
    /// Gives whether the segment decoded, which it did not where a
    /// magnitude has more than `widest` bits, and where it did, whether it
    /// breaks a rule of T.814 that leaves it decodable: 0xFF at byte
    /// Pcup-1 (7.1.1), or a byte whose stuffed bit is set that the MagSgn
    /// bit-stream takes bits from ([`first_unstuffed`]); and in a strict
    /// decode, a magnitude of more than `strict` bits, or a quad whose
    /// exponent bound passes its predictor and every exponent of its
    /// samples ([`Strict`]). Where it did not, the coefficients are left
    /// part written.
    fn ht_cleanup(
        &mut self,
        d: &mut [u8],
        plane: u32,
        neighbours: bool,
        cut: u32,
        (widest, strict): (u32, Option<u32>),
    ) -> Option<bool> {
        let len = d.len();
        let suffix = suffix_len(d)?;
        let prefix = len - suffix;
        let dropped = prefix > 0 && d[prefix - 1] == 0xFF;
        let unstuffed = first_unstuffed(&d[..prefix]);
        // The suffix length's bits read as ones (T.814 7.1.1, modDcup).
        d[len - 1] = 0xFF;
        d[len - 2] |= 15;
        let d = &*d;
        let mut mel = Mel::new(d, prefix);
        let mut vlc = Backward::vlc(d, prefix);
        let mut magsgn = Forward::magsgn(&d[..prefix]);

        let (w, h) = (self.width, self.height);
        let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
        // The first sweep: each quad's codeword and residual, kept where
        // its top left sample's magnitude goes, the residual above the
        // codeword's sixteen bits.
        for qy in 0..qh {
            let table = &DECODE[usize::from(qy > 0)];
            let row = 2 * qy * w;
            let pattern = |mags: &[u64], at: usize| (mags[at] >> 4) as u32 & 15;
            // The significance pattern of the quad to the left.
            let mut west = 0;
            let mut qx = 0;
            while qx < qw {
                let pair = (qw - qx).min(2);
                let mut entries = [0u16; 2];
                for (i, entry) in entries.iter_mut().enumerate().take(pair) {
                    let x = qx + i;
                    // T.814 Equations 1 and 2: in the first row from the
                    // quad to the left, below it from that quad's right
                    // column and the samples above this one.
                    let context = if qy == 0 {
                        u32::from(west & 3 != 0) | (west >> 2 & 1) << 1 | (west >> 3) << 2
                    } else {
                        let above = row - 2 * w;
                        let north = pattern(&self.mags, above + 2 * x);
                        let north_west = if x > 0 {
                            pattern(&self.mags, above + 2 * x - 2)
                        } else {
                            0
                        };
                        let north_far = if x + 1 < qw {
                            pattern(&self.mags, above + 2 * x + 2)
                        } else {
                            0
                        };
                        (north_west >> 3 | north >> 1) & 1
                            | u32::from(west & 0b1100 != 0) << 1
                            | ((north >> 3 | north_far >> 1) & 1) << 2
                    };
                    // A quad with nothing significant beside it has a MEL
                    // symbol: 0 where it has nothing significant itself.
                    if context != 0 || mel.symbol() == 1 {
                        *entry = table[context as usize][vlc.peek(7) as usize];
                        vlc.skip(u32::from(*entry & 7));
                    }
                    west = u32::from(*entry >> 4 & 15);
                }
                // The residuals of the quads whose bound lies above its
                // predictor (T.814 7.3.6): both quads' prefixes, then their
                // suffixes, then their extensions.
                let off = [entries[0] & 8 != 0, entries[1] & 8 != 0];
                // In the first row a MEL symbol says of two such quads
                // whether both residuals are above 2.
                let both = qy == 0 && off[0] && off[1];
                let base = if both && mel.symbol() == 1 { 2 } else { 0 };
                let first = if off[0] { vlc.prefix() } else { 0 };
                let second = if !off[1] {
                    0
                } else if both && base == 0 && first > 2 {
                    // After a first residual above 2, the second is 1 or 2.
                    vlc.take(1) + 1
                } else {
                    vlc.prefix()
                };
                let suffixes = [vlc.suffix(first), vlc.suffix(second)];
                let extensions = [vlc.extension(suffixes[0]), vlc.extension(suffixes[1])];
                for i in 0..pair {
                    let prefix = if i == 0 { first } else { second };
                    let u = base + prefix + suffixes[i] + 4 * extensions[i];
                    self.mags[row + 2 * (qx + i)] = u64::from(entries[i]) | u64::from(u) << 16;
                }
                qx += 2;
            }
        }
        let decoded = |magsgn: &Forward<'_>| {
            (!magsgn.overrun).then(|| dropped || unstuffed.is_some_and(|at| magsgn.took(at)))
        };
        if vlc.overrun {
            return None;
        }
        if cut > 0 {
            let over = self.ht_wide_magnitudes(&mut magsgn, cut, (widest, strict))?;
            return decoded(&magsgn).map(|irregular| irregular || over);
        }

        // Twice a magnitude and one is below `limit`: within a `u64` once
        // at the pass's bit-plane, and within the sub-band's bit-planes.
        let limit = 1u64 << 63u32.saturating_sub(plane).min(widest.saturating_add(1));
        // The bits of it that a strict decode looks for none of.
        let (declared, exact) = (strict.unwrap_or(u32::MAX), strict.is_some());
        let past = if declared < 63 {
            u64::MAX << (declared + 1)
        } else {
            0
        };
        let mut over = false;
        // The second sweep: the samples' magnitudes and signs.
        for qy in 0..qh {
            for qx in 0..qw {
                let at = 2 * qy * w + 2 * qx;
                let word = std::mem::take(&mut self.mags[at]);
                let rho = (word >> 4) as u32 & 15;
                if rho == 0 {
                    continue;
                }
                let (known, known_one) = ((word >> 8) as u32 & 15, (word >> 12) as u32 & 15);
                let residual = (word >> 16) as u32;
                // The predictor (T.814 Equation 5): 1 in the first row and
                // for a quad of one significant sample, otherwise one less
                // than the largest exponent among the four samples above
                // the quad and to either side of it.
                let predictor = if qy > 0 && rho & (rho - 1) != 0 {
                    let above = (2 * qy - 1) * w;
                    let x = 2 * qx;
                    let from = x.saturating_sub(1);
                    let to = (x + 3).min(w);
                    let most = self.mags[above + from..above + to]
                        .iter()
                        .map(|&m| exponent(m, plane))
                        .max()
                        .unwrap_or(0);
                    most.saturating_sub(1).max(1)
                } else {
                    1
                };
                let bound = predictor + residual;
                if bound > 63 {
                    return None;
                }
                // Twice the largest magnitude less one: its bits are the
                // largest exponent.
                let mut reached = 0;
                for j in 0..4 {
                    if rho >> j & 1 == 0 {
                        continue;
                    }
                    // The bits the sample has in the MagSgn bit-stream: the
                    // bound, less one where the codeword told its top bit.
                    let m = bound - (known >> j & 1);
                    let v = magsgn.read(m) | u64::from(known_one >> j & 1) << m;
                    let (x, y) = (2 * qx + (j >> 1), 2 * qy + (j & 1));
                    // Twice the magnitude and one: the magnitude is half
                    // the value read and one more, and the value's low bit
                    // its sign.
                    let double = (v | 1) + 2;
                    if x >= w || y >= h || double >= limit {
                        return None;
                    }
                    over |= double & past != 0;
                    reached |= v | 1;
                    self.mags[y * w + x] = double << plane;
                    let negative = v & 1 != 0;
                    if neighbours {
                        self.set_significant(x, y, negative);
                    } else if negative {
                        let i = self.index(x, y);
                        self.flags[i] |= NEG;
                    }
                }
                over |= exact && residual > 0 && reached >> (bound - 1) == 0;
            }
        }
        decoded(&magsgn).map(|irregular| irregular || over)
    }

    /// The cleanup pass's second sweep where the pass lies `cut` planes
    /// below those the block keeps: each magnitude is read whole and
    /// stored without its `cut` lowest bits, at the half bit of the lowest
    /// plane kept, or not at all where it has no bit above them. A
    /// sample's exponent, which its stored magnitude no longer tells,
    /// waits in its flags for the row below. Gives whether the magnitudes
    /// decoded, and where they did, whether a strict decode finds what
    /// [`ht_cleanup`](Self::ht_cleanup) does of them, of magnitudes of the
    /// bits it takes.
    #[cold]
    fn ht_wide_magnitudes(
        &mut self,
        magsgn: &mut Forward<'_>,
        cut: u32,
        (widest, strict): (u32, Option<u32>),
    ) -> Option<bool> {
        // The bits of twice a magnitude and one past the sub-band's, and
        // past those a strict decode allows.
        let beyond = |bits: u32| {
            if bits < 127 {
                u128::MAX << (bits + 1)
            } else {
                0
            }
        };
        let (damage, exact) = (beyond(widest), strict.is_some());
        let past = beyond(strict.unwrap_or(u32::MAX));
        let mut over = false;
        let (w, h) = (self.width, self.height);
        let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
        for qy in 0..qh {
            for qx in 0..qw {
                let at = 2 * qy * w + 2 * qx;
                let word = std::mem::take(&mut self.mags[at]);
                let rho = (word >> 4) as u32 & 15;
                if rho == 0 {
                    continue;
                }
                let (known, known_one) = ((word >> 8) as u32 & 15, (word >> 12) as u32 & 15);
                let residual = (word >> 16) as u32;
                let predictor = if qy > 0 && rho & (rho - 1) != 0 {
                    let x = 2 * qx;
                    let most = (x.saturating_sub(1)..(x + 3).min(w))
                        .map(|x| self.flags[self.index(x, 2 * qy - 1)] >> EXPONENT)
                        .max()
                        .unwrap_or(0);
                    most.saturating_sub(1).max(1)
                } else {
                    1
                };
                let bound = predictor + residual;
                if bound > 126 {
                    return None;
                }
                let mut reached = 0;
                for j in 0..4 {
                    if rho >> j & 1 == 0 {
                        continue;
                    }
                    let m = bound - (known >> j & 1);
                    let low = u128::from(magsgn.read(m.min(64)));
                    let high = u128::from(magsgn.read(m.saturating_sub(64)));
                    let v = low | high << 64 | u128::from(known_one >> j & 1) << m;
                    let (x, y) = (2 * qx + (j >> 1), 2 * qy + (j & 1));
                    // Twice the magnitude and one, as the sweep of a pass
                    // among the planes kept has it.
                    let double = (v | 1) + 2;
                    let above = double.checked_shr(cut + 1).unwrap_or(0);
                    if x >= w || y >= h || above >> MAX_PLANES != 0 || double & damage != 0 {
                        return None;
                    }
                    over |= double & past != 0;
                    reached |= v | 1;
                    let i = self.index(x, y);
                    self.flags[i] |= (128 - (double - 2).leading_zeros()) << EXPONENT;
                    if above != 0 {
                        self.mags[y * w + x] = (above as u64) << 1 | 1;
                        if v & 1 != 0 {
                            self.flags[i] |= NEG;
                        }
                    }
                }
                over |= exact && residual > 0 && reached >> (bound - 1) == 0;
            }
        }
        for f in &mut self.flags {
            *f &= (1 << EXPONENT) - 1;
        }
        Some(over)
    }

    /// Decodes the HT significance propagation pass (T.814 7.4) at
    /// bit-plane `plane` from the refinement segment `d`: Part 1's pass
    /// under bypass, but that the signs of a group of four columns follow
    /// the group's significance bits. Gives whether it took bits from a
    /// byte whose stuffed bit is set ([`first_unstuffed`]).
    fn ht_significance(&mut self, d: &[u8], plane: u32, vcausal: bool) -> bool {
        let unstuffed = first_unstuffed(d);
        let mut bits = Forward::sigprop(d);
        let (w, h) = (self.width, self.height);
        let mag = 3u64 << plane;
        for y0 in (0..h).step_by(4) {
            for x0 in (0..w).step_by(4) {
                let mut found = [0usize; 16];
                let mut count = 0;
                for x in x0..(x0 + 4).min(w) {
                    for y in y0..(y0 + 4).min(h) {
                        let i = self.index(x, y);
                        let f = self.neighbourhood(i, y, vcausal);
                        if f & SIG != 0 || f & NEIGHBOURS == 0 {
                            continue;
                        }
                        self.flags[i] |= VISITED;
                        if bits.take(1) == 1 {
                            self.mags[y * w + x] = mag;
                            self.set_significant(x, y, false);
                            found[count] = i;
                            count += 1;
                        }
                    }
                }
                for &i in &found[..count] {
                    if bits.take(1) == 1 {
                        self.flags[i] |= NEG;
                    }
                }
            }
        }
        unstuffed.is_some_and(|at| bits.took(at))
    }

    /// Decodes the HT magnitude refinement pass (T.814 7.5) at bit-plane
    /// `plane` from the refinement segment `d`: a bit for each sample the
    /// cleanup pass found significant.
    fn ht_refinement(&mut self, d: &[u8], plane: u32) {
        let mut bits = Backward::magref(d);
        let (w, h) = (self.width, self.height);
        let step = 1u64 << plane;
        for y0 in (0..h).step_by(4) {
            for x in 0..w {
                for y in y0..(y0 + 4).min(h) {
                    let i = self.index(x, y);
                    if self.flags[i] & (SIG | VISITED) != SIG {
                        continue;
                    }
                    let m = &mut self.mags[y * w + x];
                    if bits.take(1) == 1 {
                        *m += step;
                    } else {
                        *m -= step;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
