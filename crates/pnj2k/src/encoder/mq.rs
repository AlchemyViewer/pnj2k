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

use crate::tier1::fast::{QE, TABLE};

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
#[derive(Debug)]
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

    /// Codes decision `d` in the context whose state, with its most
    /// probable symbol in bit 0, is `cx` (ENCODE). The common case, the
    /// most probable symbol with no renormalisation, is one comparison.
    #[inline(always)]
    pub(crate) fn encode(&mut self, out: &mut Vec<u8>, cx: &mut u8, d: u32) {
        let e = TABLE[usize::from(*cx)];
        let qe = ((e & QE) >> 48) as u32;
        let a = self.a - qe;
        let lps = (d ^ u32::from(*cx & 1)) & 1;
        // A less probable symbol takes the comparison below 0x8000.
        if (a as i32) - ((lps as i32) << 16) >= 0x8000 {
            self.a = a;
            self.c += qe;
            return;
        }
        if lps == 0 {
            if a < qe {
                self.a = qe;
            } else {
                self.a = a;
                self.c += qe;
            }
            *cx = e as u8;
        } else {
            if a < qe {
                self.a = a;
                self.c += qe;
            } else {
                self.a = qe;
            }
            *cx = (e >> 8) as u8;
        }
        self.renormalise(out);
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
/// the decoder reads anyway.
pub(crate) fn pass_lengths(codeword: &[u8], snaps: &[Snapshot], lens: &mut Vec<u32>) {
    lens.clear();
    // Each byte's least significant bit, as a power of two below one: a
    // byte after 0xFF holds 7 bits, its top bit the stuffed one.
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
        lens.push(len as u32);
        prev = len;
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier1::mq::{Context, Mq};
    use proptest::prelude::*;

    /// Encodes `symbols` in contexts, a snapshot after each run of
    /// `run` symbols, giving the codeword and the snapshots.
    fn encode(symbols: &[(usize, bool)], run: usize) -> (Vec<u8>, Vec<Snapshot>, Vec<usize>) {
        let mut out = Vec::new();
        let mut enc = MqEncoder::new(&out);
        let mut cx = [0u8, 3 << 1, 46 << 1, 4 << 1];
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
                let mut cx = spec::initial().map(|c| c.state << 1 | c.mps);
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

    proptest! {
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
        /// symbol, whole, and never ends with 0xFF.
        #[test]
        fn a_predictably_terminated_codeword_decodes(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.3)), 0..2000),
        ) {
            let mut out = Vec::new();
            let mut enc = MqEncoder::new(&out);
            let mut cx = [0u8, 3 << 1, 46 << 1, 4 << 1];
            for &(k, d) in &symbols {
                enc.encode(&mut out, &mut cx[k], u32::from(d));
            }
            enc.flush_predictable(&mut out);
            prop_assert!(out.last() != Some(&0xFF));
            prop_assert!(decodes(&out, &symbols));
        }

        /// Raw bits ended by predictable termination: the last byte filled
        /// with alternating bits from a 0, a byte after a final 0xFF its
        /// stuffed bit and seven such, and every bit reading back.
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
            let mut states = [0u8, 3 << 1, 46 << 1, 4 << 1];
            for &(k, d) in &symbols {
                enc.encode(&mut out, &mut states[k], u32::from(d));
            }
            enc.flush(&mut out);
            prop_assert_eq!(out, reference.finish());
        }
    }
}
