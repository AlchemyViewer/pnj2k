//! The MQ arithmetic encoder (T.800 Annex C.2), the raw bits of selective
//! arithmetic coding bypass (D.6), and the least number of bytes a decoder
//! needs to decode each coding pass (T.800 D.4.3; Taubman and Marcellin,
//! section 12.3.2).
//!
//! The block coder groups passes into MQ or raw codeword segments according
//! to the coding style (D.4, D.6). For each MQ segment, this module records
//! the encoder registers after every pass. Once the segment is flushed,
//! each snapshot determines the shortest byte prefix that decodes all
//! passes up to that point, with the decoder supplying 1 bits beyond the
//! prefix as D.4.1 specifies. Raw segments record byte-count marks instead.

use std::hint::select_unpredictable;

use crate::tier1::fast::Cx;

/// For each context state, 2^32 over its Qe, rounded up: the room above
/// 0x8000 that `A` has, less than 2^15, times this, over 2^32, is the
/// room over Qe rounded down, exactly, for any Qe below 2^17. 0 for an
/// index past the states, which has no Qe and takes no decisions
/// together.
static PER_QE: [u64; 256] = {
    let mut per = [0; 256];
    let mut state = 0;
    while state < 256 {
        let qe = Cx::of(state as u8).qe() as u64;
        if qe != 0 {
            per[state] = (1u64 << 32).div_ceil(qe);
        }
        state += 1;
    }
    per
};

/// The encoder's registers at the end of a coding pass.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Snapshot {
    /// Bytes output, the byte in hand not counted.
    out: u32,
    /// Whether the byte in hand is one of the codeword's, rather than the
    /// one before the first.
    started: bool,
    b: u32,
    c: u32,
    a: u32,
    ct: u32,
}

/// The MQ encoder, writing into a caller's buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MqEncoder {
    a: u32,
    c: u32,
    ct: u32,
    b: u32,
    started: bool,
    /// Where this codeword starts in `out`.
    base: usize,
}

impl MqEncoder {
    /// Starts a codeword at the end of `out` (INITENC).
    pub(crate) fn new(out: &[u8]) -> Self {
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            b: 0,
            started: false,
            base: out.len(),
        }
    }

    /// The registers now, to find a pass's length once the codeword is
    /// flushed.
    pub(crate) fn snapshot(&self, out: &[u8]) -> Snapshot {
        Snapshot {
            out: (out.len() - self.base) as u32,
            started: self.started,
            b: self.b,
            c: self.c,
            a: self.a,
            ct: self.ct,
        }
    }

    /// Codes decision `d` in the context `cx` (ENCODE), without a branch on
    /// the symbol, on the exchange or on whether it renormalises: in a
    /// block coded at a high rate half the decisions renormalise and a
    /// symbol is close to a coin's toss, so that no branch on either is
    /// predicted. The one branch left is on whether the shift fills the
    /// byte in hand.
    ///
    /// A context holds its state's Qe beside the state, as the decoder's
    /// do, so that a decision starts from the context alone and the lookup
    /// of the states that may follow runs beside it.
    #[inline(always)]
    pub(crate) fn encode(&mut self, out: &mut Vec<u8>, cx: &mut Cx, d: u32) {
        let was = *cx;
        let qe = was.qe();
        let next = was.next();
        let a = self.a - qe;
        let lps = (d ^ was.mps()) & 1 != 0;
        // The upper sub-interval, which leaves Qe below it in C, is the
        // more probable symbol's unless it is the smaller of the two, when
        // the symbols are exchanged (CODEMPS, CODELPS).
        let upper = lps == (a < qe);
        self.a = select_unpredictable(upper, a, qe);
        self.c += select_unpredictable(upper, qe, 0);
        // A more probable symbol that leaves A at 0x8000 or above keeps the
        // state; one that does not takes the next, and a less probable
        // symbol the one that follows it.
        let mps = select_unpredictable(a < 0x8000, next[0], was);
        *cx = select_unpredictable(lps, next[1], mps);
        let n = (self.a << 16).leading_zeros();
        if n < self.ct {
            self.a <<= n;
            self.c <<= n;
            self.ct -= n;
        } else {
            self.renormalise(out);
        }
    }

    /// Codes `n` decisions of 0 in the context `cx`, to what
    /// [`encode`](Self::encode) makes of them one after another.
    ///
    /// While 0 is the context's more probable symbol, a decision that
    /// leaves `A` at 0x8000 or above takes Qe from `A`, gives it to `C` and
    /// changes nothing else (CODEMPS with no renormalisation, C.2.5). As
    /// many as do are taken together, that many times Qe at once: all that
    /// `A` has above 0x8000 holds. The one after them renormalises, and is
    /// coded alone.
    #[inline(always)]
    pub(crate) fn encode_zeros(&mut self, out: &mut Vec<u8>, cx: &mut Cx, mut n: u32) {
        while n > 0 {
            if cx.mps() == 0 {
                let qe = cx.qe();
                // How many Qe the room above 0x8000 holds, by a
                // multiplication rather than a division, which keeps the
                // next decision waiting several times as long.
                let room = u64::from(self.a - 0x8000);
                let k = ((room * PER_QE[usize::from(cx.state())]) >> 32) as u32;
                let k = k.min(n);
                self.a -= k * qe;
                self.c += k * qe;
                n -= k;
                if n == 0 {
                    break;
                }
            }
            self.encode(out, cx, 0);
            n -= 1;
        }
    }

    #[inline(always)]
    fn renormalise(&mut self, out: &mut Vec<u8>) {
        let mut n = (self.a << 16).leading_zeros();
        while n > 0 {
            let s = n.min(self.ct);
            self.a <<= s;
            self.c <<= s;
            self.ct -= s;
            n -= s;
            if self.ct == 0 {
                self.byte_out(out);
            }
        }
    }

    /// BYTEOUT: hands on the byte in hand, with a carry where `c` has one,
    /// and takes the next from `c`; a byte after 0xFF holds 7 bits.
    fn byte_out(&mut self, out: &mut Vec<u8>) {
        if self.b == 0xFF {
            self.push(out);
            self.b = self.c >> 20;
            self.c &= 0xF_FFFF;
            self.ct = 7;
        } else if self.c < 0x800_0000 {
            self.push(out);
            self.b = self.c >> 19;
            self.c &= 0x7_FFFF;
            self.ct = 8;
        } else {
            self.b += 1;
            if self.b == 0xFF {
                self.c &= 0x7FF_FFFF;
                self.push(out);
                self.b = self.c >> 20;
                self.c &= 0xF_FFFF;
                self.ct = 7;
            } else {
                self.push(out);
                // The carry is in the byte handed on, not this one.
                self.b = self.c >> 19 & 0xFF;
                self.c &= 0x7_FFFF;
                self.ct = 8;
            }
        }
    }

    fn push(&mut self, out: &mut Vec<u8>) {
        if self.started {
            out.push(self.b as u8);
        }
        self.started = true;
    }

    /// Flushes the codeword (C.2.9), leaving it at the end of `out`.
    pub(crate) fn flush(mut self, out: &mut Vec<u8>) {
        let temp = self.c + self.a;
        self.c |= 0xFFFF;
        if self.c >= temp {
            self.c -= 0x8000;
        }
        self.c <<= self.ct;
        self.byte_out(out);
        self.c <<= self.ct;
        self.byte_out(out);
        if self.b != 0xFF {
            self.push(out);
        }
    }

    /// Flushes the codeword by predictable termination (D.4.2): the bits of
    /// `c` that a decoder needs, pushed out byte by byte, and the byte in
    /// hand unless it is 0xFF.
    pub(crate) fn flush_predictable(mut self, out: &mut Vec<u8>) {
        let mut k = 11 - self.ct as i32 + 1;
        while k > 0 {
            self.c <<= self.ct;
            self.ct = 0;
            self.byte_out(out);
            k -= self.ct as i32;
        }
        if self.b != 0xFF {
            self.push(out);
        }
    }
}

/// Raw bits (selective arithmetic coding bypass, D.6), written into a
/// caller's buffer most significant first: a byte after 0xFF holds 7 bits
/// under a stuffed 0, so that no two bytes make a marker.
#[derive(Debug)]
pub(crate) struct RawEncoder {
    c: u32,
    /// Bits the byte in hand still takes, and the bits it takes in all.
    ct: u32,
    cap: u32,
    /// Where this segment starts in `out`.
    base: usize,
}

impl RawEncoder {
    /// Starts a segment at the end of `out`.
    pub(crate) fn new(out: &[u8]) -> Self {
        Self {
            c: 0,
            ct: 8,
            cap: 8,
            base: out.len(),
        }
    }

    #[inline(always)]
    pub(crate) fn put(&mut self, out: &mut Vec<u8>, bit: u32) {
        self.c = self.c << 1 | bit;
        self.ct -= 1;
        if self.ct == 0 {
            out.push(self.c as u8);
            self.cap = if self.c == 0xFF { 7 } else { 8 };
            self.ct = self.cap;
            self.c = 0;
        }
    }

    /// The bytes of the segment that hold every bit so far: those output,
    /// and the byte in hand where it holds a bit.
    pub(crate) fn mark(&self, out: &[u8]) -> u32 {
        (out.len() - self.base) as u32 + u32::from(self.ct < self.cap)
    }

    /// Ends the segment, the byte in hand padded with zero bits.
    pub(crate) fn flush(self, out: &mut Vec<u8>) {
        if self.ct < self.cap {
            out.push((self.c << self.ct) as u8);
        }
    }

    /// Ends the segment by predictable termination (D.6): the byte in hand
    /// filled with alternating bits from a 0, and after an 0xFF, the byte
    /// its stuffed bit begins filled the same way, so that the segment
    /// never ends with 0xFF.
    pub(crate) fn flush_predictable(mut self, out: &mut Vec<u8>) {
        if self.ct < self.cap || self.cap == 7 {
            for i in 0..self.ct {
                self.put(out, i & 1);
            }
        }
    }
}

/// Writes each raw pass's required byte count to `lens`, using the end
/// positions in `marks`. Trailing 0xFF bytes are omitted because the
/// decoder supplies those 1 bits past the end of the segment.
pub(crate) fn raw_lengths(segment: &[u8], marks: &[u32], lens: &mut Vec<u32>) {
    lens.clear();
    let mut prev = 0;
    for &mark in marks {
        let mut len = mark;
        while len > prev && segment[len as usize - 1] == 0xFF {
            len -= 1;
        }
        lens.push(len);
        prev = len;
    }
}

/// The bytes of a flushed codeword that a decoder needs to decode each
/// pass, for passes whose registers were `snaps`, written into `lens`.
///
/// A decoder given a prefix reads 1 bits past it (an 0xFF 0xFF sentinel,
/// a marker), so a prefix decodes a pass correctly when its value, with
/// those 1 bits after it, lies in the interval the encoder held at the end
/// of the pass: above its bottom, and at most its top, since the decoder's
/// finite registers see a value below it by any amount however small.
/// Lengths are tried upward from the last pass's, around the byte the
/// encoder held. A prefix's value does not always fall as it grows: a
/// carry into the byte after an 0xFF lands in its stuffed bit, which the 1
/// bits after a prefix ending at the 0xFF do not reach. Trailing 0xFF
/// bytes, and 0xFF 0x7F pairs, never count: the 1 bits they hold are what
/// the decoder reads anyway. The search starts eight bytes below the byte
/// held, and a run of such bytes may reach further down than that, so
/// what it finds is cut back past them ([`trim_ones`]): a terminated
/// segment never ends with 0xFF (T.800 D.4.2).
pub(crate) fn pass_lengths(codeword: &[u8], snaps: &[Snapshot], lens: &mut Vec<u32>) {
    lens.clear();
    // Byte `at`'s least significant bit, as a power of two below one,
    // `2^-p`: a byte after 0xFF holds 7 bits, its top bit the stuffed one.
    // The passes' bytes in hand only move on, and so does this.
    let (mut at, mut p) = (0usize, 8u32);
    let mut prev = 0usize;
    for s in snaps {
        let n = s.out as usize;
        let (lo, hi) = if s.started {
            (prev.max(n.saturating_sub(8)), (n + 9).min(codeword.len()))
        } else {
            (prev, 9.min(codeword.len()))
        };
        let mut len = codeword.len();
        if lo <= hi {
            // The bits of the bytes the lengths tried and the byte in hand
            // take: from the one before the byte nine below it.
            let base = if s.started { n.saturating_sub(9) } else { 0 };
            let skipped = &codeword[at..base];
            p += 8 * skipped.len() as u32 - ones(skipped);
            at = base;
            let mut pos = [0; WINDOW];
            let mut q = p;
            for (slot, &byte) in pos.iter_mut().zip(&codeword[base..]) {
                *slot = q;
                q += if byte == 0xFF { 7 } else { 8 };
            }
            if let Some(l) = first_fit(codeword, &pos, base, s, lo, hi) {
                len = l;
            }
        }
        let len = trim_ones(codeword, len, prev);
        lens.push(len as u32);
        prev = len;
    }
}

/// The bytes of `bytes` that are 0xFF, eight at a time: in a word's
/// complement, the bytes of 0 are those whose low seven bits do not carry
/// into their top bit, and whose top bit is clear; a multiplication sums
/// the flags, a bit in each byte, into the top byte.
fn ones(bytes: &[u8]) -> u32 {
    const LOW: u64 = 0x7F7F_7F7F_7F7F_7F7F;
    let (words, rest) = bytes.as_chunks::<8>();
    let mut n = 0;
    for &word in words {
        let x = !u64::from_le_bytes(word);
        let flags = !(((x & LOW) + LOW) | x | LOW) >> 7;
        n += (flags.wrapping_mul(0x0101_0101_0101_0101) >> 56) as u32;
    }
    n + rest.iter().map(|&b| u32::from(b == 0xFF)).sum::<u32>()
}

/// The bytes whose bits [`first_fit`] takes: from nine below the byte in
/// hand to eight above it.
const WINDOW: usize = 18;

/// The least length from `lo` up to `hi` whose bytes of `cw`, followed by
/// 1 bits, decode every pass up to the one whose registers were `s`, if
/// any; `pos` has the least significant bit of each byte from `base`, as a
/// power of two below one. Only lengths within eight bytes of the byte the
/// encoder held are asked about, which keeps every term inside 128 bits.
///
/// Above the bytes already output, the encoder held the interval
/// [B x 2^f + C, B x 2^f + C + A), in units of the byte in hand's least
/// significant bit, 2^-(pn + f), with which the register C's bit (27 - ct)
/// lines up. A length fits where the room from its value, the 1 bits after
/// it included, up to the top is at least 0 and less than A. For lengths
/// up to the byte in hand, the bytes from the length to it count toward
/// the top, and a length one more takes one of them away. For lengths past
/// it, the bytes from it to the length count against the value, all in
/// units of the last one's least significant bit, which scales the room
/// and A alike, and a length one more adds one.
#[expect(
    clippy::needless_range_loop,
    reason = "a length indexes the window of bits as well as the codeword"
)]
fn first_fit(
    cw: &[u8],
    pos: &[u32; WINDOW],
    base: usize,
    s: &Snapshot,
    lo: usize,
    hi: usize,
) -> Option<usize> {
    let bit = |i: usize| pos[i - base];
    // The byte in hand: index n, least significant bit at 2^-pn. Before the
    // first byte, the encoder holds a byte before the codeword's, at 2^0,
    // and no byte of the codeword counts toward the top.
    let (n, pn) = if s.started {
        let n = s.out as usize;
        let pn = if n == 0 {
            8
        } else {
            bit(n - 1) + if cw[n - 1] == 0xFF { 7 } else { 8 }
        };
        (n, pn)
    } else {
        (0, 0)
    };
    let f = 27 - s.ct;
    let z = pn + f;
    let top = (i128::from(s.b) << f) + i128::from(s.c) + i128::from(s.a);
    let width = i128::from(s.a);
    if s.started && n > 0 && lo <= n.min(hi) && width < 1i128 << (z - bit(n - 1)) {
        // The lengths up to the byte in hand, in units of the last output
        // byte's least significant bit, U = 2^k, more than A. The room of
        // a length is top - U (1 + G), G the sum over the bytes from it to
        // the byte in hand of what each lacks of its largest value, 2^b - 1
        // for b bits, times U's of its least significant bit: with the 1
        // bits after them, those bytes reach one of the byte before's least
        // significant bits less that, their largest values telescoping. A
        // carry into a stuffed bit gives a byte more than its largest
        // value, and a term below 0. The room is at least 0 and less than A
        // where U (1 + G) lies in (top - A, top], which, shorter than U,
        // holds one multiple of U at most: where top mod U is less than A,
        // floor(top / U) U. So a length fits where G is floor(top / U) - 1.
        // From the byte in hand down, each byte adds its term, and the
        // terms of the bytes before byte i are multiples of U's of byte
        // i - 1's least significant bit: where G differs from what a fit
        // needs below that, no shorter length fits. A fit needs the bytes
        // below the byte in hand all but full, so that most passes look no
        // further than one byte, and most at none.
        let k = z - bit(n - 1);
        if top & ((1i128 << k) - 1) < width {
            let want = (top >> k) - 1;
            let (mut g, mut len, mut fit) = (0i128, n, None);
            loop {
                if g == want && len <= hi {
                    fit = Some(len);
                }
                if len == lo {
                    break;
                }
                len -= 1;
                // A byte after 0xFF holds 7 bits.
                let b = if len > 0 && cw[len - 1] == 0xFF { 7 } else { 8 };
                let d = bit(n - 1) - bit(len);
                g += ((1i128 << b) - 1 - i128::from(cw[len])) << d;
                if (g - want) & ((1i128 << (d + b)) - 1) != 0 {
                    break;
                }
            }
            if fit.is_some() {
                return fit;
            }
        }
    } else if lo <= n.min(hi) {
        // The bytes from the length up to the one in hand, toward the top.
        let mut held: i128 = (lo..n).map(|i| i128::from(cw[i]) << (z - bit(i))).sum();
        for len in lo..=n.min(hi) {
            let last = if len == 0 { 0 } else { bit(len - 1) };
            let room = top + held - (1i128 << (z - last));
            if (0..width).contains(&room) {
                return Some(len);
            }
            if len < n {
                held -= i128::from(cw[len]) << (z - bit(len));
            }
        }
    }
    let mut from = lo.max(n + 1);
    if s.started && from == n + 1 && from <= hi {
        // The first two lengths past the byte in hand, where most passes
        // fit, in units of 2^-z, of which the least significant bits of
        // the byte in hand and the one after it are whole multiples: the
        // byte in hand's is 2^f, and the next 2^(f - 7) or 2^(f - 8), f
        // being 15 at least. Their terms are below 2^40.
        let (top, width) = (top as i64, width as i64);
        let unit = 1i64 << (z - bit(n));
        let value = i64::from(cw[n]) * unit;
        if (0..width).contains(&(top - value - unit)) {
            return Some(n + 1);
        }
        if n + 2 <= hi {
            let next = 1i64 << (z - bit(n + 1));
            let value = value + i64::from(cw[n + 1]) * next;
            if (0..width).contains(&(top - value - next)) {
                return Some(n + 2);
            }
        }
        from = n + 3;
    }
    if from <= hi {
        let y = z.max(bit(hi - 1));
        let (top, width) = (top << (y - z), width << (y - z));
        // The bytes from the one in hand up to the length, against it.
        let mut value: i128 = (n..from).map(|i| i128::from(cw[i]) << (y - bit(i))).sum();
        for len in from..=hi {
            let room = top - value - (1i128 << (y - bit(len - 1)));
            if (0..width).contains(&room) {
                return Some(len);
            }
            if len < hi {
                value += i128::from(cw[len]) << (y - bit(len));
            }
        }
    }
    None
}

/// `len` less the bytes at its end, down to `floor`, that hold 1 bits
/// alone: 0xFF, and 0x7F after it, whose top bit is the stuffed 0. A
/// decoder reads 1 bits past a prefix (T.800 D.4.1), so a prefix without
/// them decodes all it did with them. `floor` is the last pass's length,
/// itself trimmed, so the length is no less than it and ends with no
/// 0xFF.
fn trim_ones(cw: &[u8], mut len: usize, floor: usize) -> usize {
    while len > floor {
        match cw[len - 1] {
            0xFF => len -= 1,
            0x7F if len - 1 > floor && cw[len - 2] == 0xFF => len -= 2,
            _ => break,
        }
    }
    len
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier1::mq::{Context, Mq};
    use proptest::prelude::*;

    /// Whether the first `len` bytes of `cw`, followed by 1 bits, decode every
    /// pass up to the one whose registers were `s`. Only lengths within eight
    /// bytes of the byte the encoder held are asked about, which keeps every
    /// term inside 128 bits.
    fn fits(cw: &[u8], pos: &[u32], s: &Snapshot, len: usize) -> bool {
        // The byte in hand: index n, least significant bit at 2^-pn. Before the
        // first byte, the encoder holds a byte before the codeword's, at 2^0.
        let (n, pn) = if s.started {
            let n = s.out as usize;
            let pn = if n == 0 {
                8
            } else {
                pos[n - 1] + if cw[n - 1] == 0xFF { 7 } else { 8 }
            };
            (n as isize, pn)
        } else {
            (-1, 0)
        };
        // The register C's bit (27 - ct) lines up with the byte in hand's least
        // significant bit, so the interval, above the bytes already output, is
        // [B x 2^f + C, B x 2^f + C + A) in units of 2^-(pn + f).
        let f = 27 - s.ct;
        let top = (u128::from(s.b) << f) + u128::from(s.c) + u128::from(s.a);
        let last = if len == 0 { 0 } else { pos[len - 1] };
        // Everything in units of 2^-z.
        let z = (pn + f).max(last);
        let at = |i: usize| -> i128 { i128::from(cw[i]) << (z - pos[i]) };
        let start = (n.max(0) as usize).min(len);
        // Room = top - value: the bytes from `start` up to the one in hand count
        // toward the top, those from `start` up to `len` against the value.
        let mut room: i128 = (top << (z - pn - f)) as i128;
        if n >= 0 {
            for i in start..n as usize {
                room += at(i);
            }
        }
        for i in start..len {
            room -= at(i);
        }
        room -= 1i128 << (z - last);
        let width = (i128::from(s.a)) << (z - pn - f);
        (0..width).contains(&room)
    }

    /// The lengths [`pass_lengths`] finds, as it found them before it
    /// counted the bits of a window of bytes and took the room of each
    /// length from the last: every length from the least asked about
    /// through [`fits`] in turn.
    fn pass_lengths_plain(codeword: &[u8], snaps: &[Snapshot]) -> Vec<u32> {
        let mut lens = Vec::new();
        let mut pos = Vec::with_capacity(codeword.len());
        let mut p = 8u32;
        for &byte in codeword {
            pos.push(p);
            p += if byte == 0xFF { 7 } else { 8 };
        }
        let mut prev = 0usize;
        for s in snaps {
            let n = s.out as usize;
            let lo = if s.started {
                prev.max(n.saturating_sub(8))
            } else {
                prev
            };
            let hi = (if s.started { n + 9 } else { 9 }).min(codeword.len());
            let mut len = codeword.len();
            for l in lo..=hi {
                if fits(codeword, &pos, s, l) {
                    len = l;
                    break;
                }
            }
            let len = trim_ones(codeword, len, prev);
            lens.push(len as u32);
            prev = len;
        }
        lens
    }

    /// Encodes `symbols` in contexts, a snapshot after each run of
    /// `run` symbols, giving the codeword and the snapshots.
    fn encode(symbols: &[(usize, bool)], run: usize) -> (Vec<u8>, Vec<Snapshot>, Vec<usize>) {
        let mut out = Vec::new();
        let mut enc = MqEncoder::new(&out);
        let mut cx = [0u8, 3 << 1, 46 << 1, 4 << 1].map(Cx::of);
        let mut snaps = Vec::new();
        let mut ends = Vec::new();
        for (i, &(k, d)) in symbols.iter().enumerate() {
            enc.encode(&mut out, &mut cx[k], u32::from(d));
            if (i + 1) % run == 0 || i + 1 == symbols.len() {
                snaps.push(enc.snapshot(&out));
                ends.push(i + 1);
            }
        }
        enc.flush(&mut out);
        (out, snaps, ends)
    }

    fn decodes(prefix: &[u8], symbols: &[(usize, bool)]) -> bool {
        let mut data = prefix.to_vec();
        data.extend_from_slice(&[0xFF, 0xFF]);
        let mut dec = Mq::new(&data);
        let mut cx = [
            Context::new(0),
            Context::new(3),
            Context::new(46),
            Context::new(4),
        ];
        symbols
            .iter()
            .all(|&(k, d)| dec.decode(&mut cx[k]) == u32::from(d))
    }

    /// The decisions of Tables J.22 and J.23 code to bytes that decode to
    /// them however the codeword is ended, to the example's own bytes under
    /// predictable termination (D.4.2), and to all of those but the last,
    /// which the flush settles, under a flush (C.2.9).
    #[test]
    fn the_worked_example_codes_to_its_bytes() {
        use crate::tier1::mq::spec;
        for block in &spec::EXAMPLE {
            let code = |predictable: bool| {
                let mut out = Vec::new();
                let mut enc = MqEncoder::new(&out);
                let mut cx = spec::initial().map(|c| Cx::of(c.state << 1 | c.mps));
                for &(label, bit) in block.decisions {
                    enc.encode(&mut out, &mut cx[label], bit);
                }
                if predictable {
                    enc.flush_predictable(&mut out);
                } else {
                    enc.flush(&mut out);
                }
                out
            };
            let settled = block.bytes.len() - 1;
            assert_eq!(code(true), block.bytes);
            assert_eq!(code(false)[..settled], block.bytes[..settled]);
            for predictable in [false, true] {
                let mut data = code(predictable);
                data.extend_from_slice(&[0xFF, 0xFF]);
                let mut dec = Mq::new(&data);
                let mut cx = spec::initial();
                for (i, &(label, bit)) in block.decisions.iter().enumerate() {
                    assert_eq!(dec.decode(&mut cx[label]), bit, "decision {i}");
                }
            }
        }
    }

    /// Decisions that each take the upper sub-interval leave the top of the
    /// interval where it was, so the codeword runs on in 1 bits: 0xFF, and
    /// 0x7F after it. A pass that ends far into the run needs no byte of
    /// it, since a decoder reads 1 bits past a prefix (D.4.1), and is given
    /// a length that never ends with 0xFF, which a terminated segment does
    /// not send (D.4.2), however far below the byte the encoder held the
    /// run begins.
    #[test]
    fn a_run_of_ones_leaves_no_length_ending_with_ff() {
        let mut out = Vec::new();
        let mut enc = MqEncoder::new(&out);
        // The uniform context, which keeps its state.
        let mut cx = Cx::of(46 << 1);
        let (mut symbols, mut snaps, mut ends) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..800 {
            let upper = enc.a - cx.qe() >= cx.qe();
            let d = cx.mps() ^ u32::from(!upper);
            enc.encode(&mut out, &mut cx, d);
            symbols.push((2, d == 1));
            if i % 7 == 6 {
                snaps.push(enc.snapshot(&out));
                ends.push(i + 1);
            }
        }
        enc.flush(&mut out);
        let ones = out.windows(2).filter(|w| w == &[0xFF, 0x7F]).count();
        assert!(
            ones > 40,
            "{ones} pairs of 0xFF 0x7F in {} bytes",
            out.len()
        );
        let mut lens = Vec::new();
        pass_lengths(&out, &snaps, &mut lens);
        assert_eq!(lens, pass_lengths_plain(&out, &snaps));
        for (k, (&len, &end)) in lens.iter().zip(&ends).enumerate() {
            let len = len as usize;
            assert!(len == 0 || out[len - 1] != 0xFF, "pass {k} of {len} bytes");
            assert!(decodes(&out[..len], &symbols[..end]), "pass {k} at {len}");
        }
    }

    /// The room `A` has above 0x8000 over each state's Qe, by the
    /// multiplication [`MqEncoder::encode_zeros`] takes it by, is the
    /// quotient, for every room there may be; and none for an index past
    /// the states.
    #[test]
    fn rooms_over_qe_are_the_quotients() {
        for state in 0..=255u8 {
            let qe = Cx::of(state).qe();
            for room in 0..0x8000u32 {
                let k = ((u64::from(room) * PER_QE[usize::from(state)]) >> 32) as u32;
                assert_eq!(
                    k,
                    room.checked_div(qe).unwrap_or(0),
                    "state {state}, room {room}"
                );
            }
        }
    }

    proptest! {
        /// The bytes of 0xFF counted eight at a time are those a plain
        /// count finds, among bytes of 0xFF, 0x7F and 0xFE and any.
        #[test]
        fn ones_are_counted(
            bytes in proptest::collection::vec(
                prop_oneof![Just(0xFFu8), Just(0x7F), Just(0xFE), any::<u8>()],
                0..80,
            ),
        ) {
            let plain: usize = bytes.iter().map(|&b| usize::from(b == 0xFF)).sum();
            prop_assert_eq!(ones(&bytes) as usize, plain);
        }

        /// The lengths found from a window of bytes are those the plain
        /// search finds, for passes of every length and codewords with
        /// runs of 0xFF and 0x7F in them: some of the symbols are chosen to
        /// take the upper sub-interval, which leaves the codeword running
        /// on in 1 bits.
        #[test]
        fn pass_lengths_are_the_plain_search(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.3)), 1..3000),
            run in 1usize..120,
            upper in 0usize..5,
        ) {
            let mut out = Vec::new();
            let mut enc = MqEncoder::new(&out);
            let mut cx = [0u8, 3 << 1, 46 << 1, 4 << 1].map(Cx::of);
            let mut snaps = Vec::new();
            for (i, &(k, d)) in symbols.iter().enumerate() {
                let d = if i % 4 < upper {
                    let c = &cx[k];
                    c.mps() ^ u32::from(enc.a - c.qe() < c.qe())
                } else {
                    u32::from(d)
                };
                enc.encode(&mut out, &mut cx[k], d);
                if (i + 1) % run == 0 || i + 1 == symbols.len() {
                    snaps.push(enc.snapshot(&out));
                }
            }
            enc.flush(&mut out);
            let mut lens = Vec::new();
            pass_lengths(&out, &snaps, &mut lens);
            prop_assert_eq!(lens, pass_lengths_plain(&out, &snaps));
        }

        #[test]
        fn each_pass_decodes_from_its_length_and_no_shorter(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.3)), 1..2000),
            run in 8usize..200,
        ) {
            let (cw, snaps, ends) = encode(&symbols, run);
            let mut lens = Vec::new();
            pass_lengths(&cw, &snaps, &mut lens);
            for (k, (&len, &end)) in lens.iter().zip(&ends).enumerate() {
                let len = len as usize;
                prop_assert!(len <= cw.len());
                prop_assert!(decodes(&cw[..len], &symbols[..end]), "pass {k} at {len}");
                // No shorter prefix decodes the pass, as near as the search
                // looks: the shortest is never far below the byte in hand.
                for shorter in len.saturating_sub(12)..len {
                    prop_assert!(!decodes(&cw[..shorter], &symbols[..end]), "pass {k} at {shorter}");
                }
                if k > 0 {
                    prop_assert!(len >= lens[k - 1] as usize);
                }
            }
            // The codeword never ends with bytes the decoder reads anyway.
            if let Some(&last) = lens.last() {
                let last = last as usize;
                prop_assert!(last == 0 || cw[last - 1] != 0xFF);
            }
        }

        /// Raw bits, mostly 1 so that bytes of 0xFF and the stuffed bit
        /// after them are common, read back from the bytes found for each
        /// run of them, none of which ends with 0xFF.
        #[test]
        fn raw_bits_decode_from_their_lengths(
            bits in proptest::collection::vec(proptest::bool::weighted(0.9), 0..2000),
            run in 1usize..100,
        ) {
            use crate::tier1::mq::Raw;
            let mut out = Vec::new();
            let mut enc = RawEncoder::new(&out);
            let (mut marks, mut ends) = (Vec::new(), Vec::new());
            for (i, &b) in bits.iter().enumerate() {
                enc.put(&mut out, u32::from(b));
                if (i + 1) % run == 0 || i + 1 == bits.len() {
                    marks.push(enc.mark(&out));
                    ends.push(i + 1);
                }
            }
            enc.flush(&mut out);
            let mut lens = Vec::new();
            raw_lengths(&out, &marks, &mut lens);
            for (k, (&len, &end)) in lens.iter().zip(&ends).enumerate() {
                let len = len as usize;
                prop_assert!(len == 0 || out[len - 1] != 0xFF, "run {} ends with 0xFF", k);
                let mut data = out[..len].to_vec();
                data.extend_from_slice(&[0xFF, 0xFF]);
                let mut raw = Raw::new(&data);
                for (i, &b) in bits[..end].iter().enumerate() {
                    prop_assert_eq!(raw.bit(), u32::from(b), "run {} bit {}", k, i);
                }
            }
        }

        /// A codeword flushed by predictable termination decodes every
        /// symbol, whole, never ends with 0xFF, and ends as the decoder's
        /// strict check (`Mq::ends_predictably`, a decoder that watches)
        /// holds that D.4.2 ends one.
        #[test]
        fn a_predictably_terminated_codeword_decodes(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.3)), 0..2000),
        ) {
            let mut out = Vec::new();
            let mut enc = MqEncoder::new(&out);
            let mut cx = [0u8, 3 << 1, 46 << 1, 4 << 1].map(Cx::of);
            for &(k, d) in &symbols {
                enc.encode(&mut out, &mut cx[k], u32::from(d));
            }
            enc.flush_predictable(&mut out);
            prop_assert!(out.last() != Some(&0xFF));
            prop_assert!(decodes(&out, &symbols));
            let mut data = out.clone();
            data.extend_from_slice(&[0xFF, 0xFF]);
            let mut dec = Mq::<true>::start(&data);
            let mut cx = [0, 3, 46, 4].map(Context::new);
            for &(k, _) in &symbols {
                dec.decode(&mut cx[k]);
            }
            prop_assert!(dec.ends_predictably(), "{:02X?}", out);
        }

        /// Raw bits ended by predictable termination: the last byte filled
        /// with alternating bits from a 0, a byte after a final 0xFF its
        /// stuffed bit and seven such, every bit reading back, and the
        /// segment, its bits read, ending as the decoder's strict check
        /// (`Raw::ends_predictably`) holds that D.6 ends one.
        #[test]
        fn raw_bits_end_predictably(
            bits in proptest::collection::vec(proptest::bool::weighted(0.9), 0..400),
        ) {
            use crate::tier1::mq::Raw;
            let mut out = Vec::new();
            let mut enc = RawEncoder::new(&out);
            for &b in &bits {
                enc.put(&mut out, u32::from(b));
            }
            // The bits the last byte has room for, after those it holds.
            let (held, room) = (enc.cap - enc.ct, enc.ct);
            let after_ff = enc.cap == 7;
            enc.flush_predictable(&mut out);
            prop_assert!(out.last() != Some(&0xFF));
            if held > 0 || after_ff {
                let last = *out.last().unwrap();
                let fill: u8 = (0..room).fold(0, |v, i| v << 1 | (i & 1) as u8);
                prop_assert_eq!(last & ((1u16 << room) - 1) as u8, fill);
            }
            let mut data = out.clone();
            data.extend_from_slice(&[0xFF, 0xFF]);
            let mut raw = Raw::new(&data);
            for (i, &b) in bits.iter().enumerate() {
                prop_assert_eq!(raw.bit(), u32::from(b), "bit {}", i);
            }
            prop_assert!(raw.ends_predictably(), "{:02X?}", out);
        }

        /// Runs of zeros coded together leave the bytes, the contexts and
        /// the registers that coding them one at a time leaves, whatever
        /// was coded before and whichever symbol a context has come to
        /// hold the more probable.
        #[test]
        fn zeros_coded_together_are_zeros_coded_in_turn(
            before in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.3)), 0..300),
            runs in proptest::collection::vec((0usize..4, 0u32..300, any::<bool>()), 1..24),
        ) {
            let code = |together: bool| {
                let mut out = Vec::new();
                let mut enc = MqEncoder::new(&out);
                let mut cx = [0u8, 3 << 1, 46 << 1, 4 << 1].map(Cx::of);
                for &(k, d) in &before {
                    enc.encode(&mut out, &mut cx[k], u32::from(d));
                }
                for &(k, n, one) in &runs {
                    if together {
                        enc.encode_zeros(&mut out, &mut cx[k], n);
                    } else {
                        for _ in 0..n {
                            enc.encode(&mut out, &mut cx[k], 0);
                        }
                    }
                    // A 1 after some runs, so that a context comes to hold
                    // 1 the more probable now and then.
                    if one {
                        enc.encode(&mut out, &mut cx[k], 1);
                    }
                }
                let s = enc.snapshot(&out);
                enc.flush(&mut out);
                (out, cx, (s.a, s.c, s.ct, s.b, s.started))
            };
            prop_assert_eq!(code(true), code(false));
        }

        #[test]
        fn decodes_what_the_test_encoder_writes(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.2)), 0..3000)
        ) {
            use crate::tier1::mq::encoder::MqEncoder as Reference;
            let mut reference = Reference::new();
            let mut cx = [Context::new(0), Context::new(3), Context::new(46), Context::new(4)];
            for &(k, d) in &symbols {
                reference.encode(&mut cx[k], u32::from(d));
            }
            let mut out = Vec::new();
            let mut enc = MqEncoder::new(&out);
            let mut states = [0u8, 3 << 1, 46 << 1, 4 << 1].map(Cx::of);
            for &(k, d) in &symbols {
                enc.encode(&mut out, &mut states[k], u32::from(d));
            }
            enc.flush(&mut out);
            prop_assert_eq!(out, reference.finish());
        }
    }
}
