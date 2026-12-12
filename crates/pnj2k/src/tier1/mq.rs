//! The MQ arithmetic decoder (T.800 Annex C) and the raw bit reader that
//! selective arithmetic coding bypass uses (D.6).
//!
//! The caller appends a synthetic 0xFF 0xFF sentinel to each segment;
//! these bytes are not part of the codestream. A byte above 0x8F following
//! 0xFF is treated as a marker and is never consumed, so both readers
//! supply 1 bits at the segment's end, as T.800 D.4.1 expects, without
//! reading past the sentinel.

/// Probability estimation (T.800 Table C.2): Qe, the next state after a
/// most probable symbol, the next state after a least probable symbol, and
/// whether the latter switches the most probable symbol.
pub(crate) const STATES: [(u32, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),
    (0x3401, 2, 6, false),
    (0x1801, 3, 9, false),
    (0x0AC1, 4, 12, false),
    (0x0521, 5, 29, false),
    (0x0221, 38, 33, false),
    (0x5601, 7, 6, true),
    (0x5401, 8, 14, false),
    (0x4801, 9, 14, false),
    (0x3801, 10, 14, false),
    (0x3001, 11, 17, false),
    (0x2401, 12, 18, false),
    (0x1C01, 13, 20, false),
    (0x1601, 29, 21, false),
    (0x5601, 15, 14, true),
    (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),
    (0x4801, 18, 16, false),
    (0x3801, 19, 17, false),
    (0x3401, 20, 18, false),
    (0x3001, 21, 19, false),
    (0x2801, 22, 19, false),
    (0x2401, 23, 20, false),
    (0x2201, 24, 21, false),
    (0x1C01, 25, 22, false),
    (0x1801, 26, 23, false),
    (0x1601, 27, 24, false),
    (0x1401, 28, 25, false),
    (0x1201, 29, 26, false),
    (0x1101, 30, 27, false),
    (0x0AC1, 31, 28, false),
    (0x09C1, 32, 29, false),
    (0x08A1, 33, 30, false),
    (0x0521, 34, 31, false),
    (0x0441, 35, 32, false),
    (0x02A1, 36, 33, false),
    (0x0221, 37, 34, false),
    (0x0141, 38, 35, false),
    (0x0111, 39, 36, false),
    (0x0085, 40, 37, false),
    (0x0049, 41, 38, false),
    (0x0025, 42, 39, false),
    (0x0015, 43, 40, false),
    (0x0009, 44, 41, false),
    (0x0005, 45, 42, false),
    (0x0001, 45, 43, false),
    (0x5601, 46, 46, false),
];

/// A context: its probability state and its most probable symbol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Context {
    pub(crate) state: u8,
    pub(crate) mps: u8,
}

impl Context {
    pub(crate) const fn new(state: u8) -> Self {
        Self { state, mps: 0 }
    }
}

/// The MQ decoder over one codeword segment.
///
/// One that `CHECK`s, as a strict decode's does under predictable
/// termination, watches the code value for
/// [`ends_predictably`](Self::ends_predictably); one that does not, every
/// other, keeps no watch, and its decoding is the same code without it.
pub(crate) struct Mq<'a, const CHECK: bool = false> {
    data: &'a [u8],
    pos: usize,
    c: u32,
    a: u32,
    ct: u32,
    /// The bytes of 0xFF fed past the marker that ends the data (C.3.4).
    past: u32,
    /// Where `CHECK`, whether the code value has stood at or above the
    /// interval's top, which no encoder's codeword puts it: the code
    /// register at or above the interval register, which a shift may then
    /// take the excess out of, leaving no trace in either.
    above: bool,
}

#[cfg(test)]
impl<'a> Mq<'a> {
    /// Starts decoding `data`, which must end with 0xFF 0xFF (INITDEC),
    /// keeping no watch. The decoder starts its own with
    /// [`start`](Mq::start); tests name the unwatched one by this.
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self::start(data)
    }
}

impl<'a, const CHECK: bool> Mq<'a, CHECK> {
    /// Starts decoding `data`, which must end with 0xFF 0xFF (INITDEC),
    /// and where `CHECK` keeps watch on the code value.
    pub(crate) fn start(data: &'a [u8]) -> Self {
        debug_assert!(
            data.ends_with(&[0xFF, 0xFF]),
            "a codeword segment of {} bytes without the 0xFF 0xFF that ends it",
            data.len()
        );
        let mut mq = Self {
            data,
            pos: 0,
            c: u32::from(data[0]) << 16,
            a: 0x8000,
            ct: 0,
            past: 0,
            above: false,
        };
        mq.byte_in();
        mq.c <<= 7;
        mq.ct -= 7;
        mq
    }

    /// Whether every bit the decisions so far can have read is one of the
    /// segment's own, before the 0xFF 0xFF that ends it: none of the 1
    /// bits fed past them, the first 0xFF where it was read as a byte and
    /// those fed after the marker the two make, has been shifted into the
    /// code register's upper half, which a decision reads alone. Of the
    /// byte read last, `ct` bits are still below it, and every byte before
    /// it is in.
    ///
    /// The specialised decoder asks the same of its registers
    /// (`fast::Mq::exact`), and as both shift the same bits into the
    /// upper half at the same decisions, the two agree pass for pass.
    pub(crate) fn exact(&self) -> bool {
        let own = self.data.len() - 2;
        let fed = self.past + u32::from(self.pos >= own);
        fed == 0 || fed == 1 && self.ct == 8
    }

    fn byte_in(&mut self) {
        if self.data[self.pos] == 0xFF {
            let next = self.data[self.pos + 1];
            if next > 0x8F {
                self.c = self.c.wrapping_add(0xFF00);
                self.ct = 8;
                self.past += 1;
            } else {
                self.pos += 1;
                self.c = self.c.wrapping_add(u32::from(next) << 9);
                self.ct = 7;
            }
        } else {
            self.pos += 1;
            self.c = self.c.wrapping_add(u32::from(self.data[self.pos]) << 8);
            self.ct = 8;
        }
    }

    fn renormalise(&mut self) {
        loop {
            if self.ct == 0 {
                self.byte_in();
            }
            // Within the interval the code register stays below the
            // interval register. Past its top, the 32-bit register can
            // shift the excess out, or an add carry it out, and then
            // decode as from within it: a strict decode's watch.
            if CHECK {
                self.above |= self.c >> 16 >= self.a;
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.a & 0x8000 != 0 {
                break;
            }
        }
    }

    /// Whether the segment, its passes decoded, ends as T.800 D.4.2's
    /// predictable termination leaves one: the procedure pushes out the
    /// code register's bits down to the top of the interval register's,
    /// in whole bytes, and the last byte unless it is 0xFF, which the
    /// decoder's 0xFF bytes past a segment's end (D.4.1) stand in for.
    ///
    /// So the decoder has read every byte of the segment, and as many of
    /// the 0xFF bytes after it as put the last byte the procedure pushes
    /// at the first byte boundary of the code register below its top 8
    /// bits, or one more where that byte was 0xFF and is left off. The
    /// code value lies within the interval, which its bits from there up
    /// are the base of, and the 1 bits below, from the 0xFF bytes, less
    /// than a unit above it: the register, the code value less the
    /// interval's base, holds none of them. It has lain within every
    /// interval before, each holding the next: a codeword whose value has
    /// stood above one, whose excess the register can have lost, ends
    /// otherwise, though it decode the same decisions and leave the same
    /// registers.
    ///
    /// Only a decoder that `CHECK`s keeps the watch that last needs.
    pub(crate) fn ends_predictably(&self) -> bool {
        debug_assert!(CHECK, "a predictable end asked of an unwatched decoder");
        // The segment's own bytes, before the 0xFF 0xFF that end it.
        let len = self.data.len() - 2;
        if self.above || self.pos != len {
            return false;
        }
        // The bytes of 0xFF fed: the first after the segment, then those
        // past the marker it makes with the second.
        let fed = 1 + self.past;
        // The last byte read sits from bit 16 - CT; the procedure's last
        // at the boundary from bit 24 to 31 above it.
        let (bottom, least) = if self.ct == 0 {
            (24, 1)
        } else {
            (32 - self.ct, 2)
        };
        (fed == least || fed == least + 1) && self.c >> bottom == 0
    }

    /// Decodes one decision in context `cx` (DECODE).
    #[inline]
    pub(crate) fn decode(&mut self, cx: &mut Context) -> u32 {
        let (qe, nmps, nlps, switch) = STATES[usize::from(cx.state)];
        self.a -= qe;
        let d;
        if self.c >> 16 < qe {
            // The lower sub-interval: the less probable symbol, unless the
            // intervals are exchanged.
            if self.a < qe {
                d = cx.mps;
                cx.state = nmps;
            } else {
                d = cx.mps ^ 1;
                cx.mps ^= u8::from(switch);
                cx.state = nlps;
            }
            self.a = qe;
            self.renormalise();
        } else {
            self.c -= qe << 16;
            if self.a & 0x8000 != 0 {
                return u32::from(cx.mps);
            }
            if self.a < qe {
                d = cx.mps ^ 1;
                cx.mps ^= u8::from(switch);
                cx.state = nlps;
            } else {
                d = cx.mps;
                cx.state = nmps;
            }
            self.renormalise();
        }
        u32::from(d)
    }
}

/// Raw (bypass) bits over one codeword segment.
pub(crate) struct Raw<'a> {
    data: &'a [u8],
    pos: usize,
    c: u32,
    ct: u32,
}

impl<'a> Raw<'a> {
    /// Starts reading `data`, which must end with 0xFF 0xFF.
    pub(crate) fn new(data: &'a [u8]) -> Self {
        debug_assert!(
            data.ends_with(&[0xFF, 0xFF]),
            "a codeword segment of {} bytes without the 0xFF 0xFF that ends it",
            data.len()
        );
        Self {
            data,
            pos: 0,
            c: 0,
            ct: 0,
        }
    }

    /// Whether the segment, its passes read, ends as T.800 D.6 has a raw
    /// segment end under predictable termination: the bits after the last
    /// read fill its last byte with 0s and 1s in turn, and where that byte
    /// is 0xFF, which a last byte must not be, a byte follows that holds
    /// the bit stuffed after it and seven such bits, 0x2A or 0x55.
    ///
    /// D.6 says the padding "should start with a 0": a recommendation,
    /// which pnj2k's encoder follows, so padding that starts with a 1 ends
    /// a segment as well. Its last byte is 0xFF where the passes' bits
    /// before the one bit of padding are all 1s, and the stuffed byte
    /// follows it.
    pub(crate) fn ends_predictably(&self) -> bool {
        // The segment's own bytes, before the 0xFF 0xFF that end it.
        let len = self.data.len() - 2;
        let stuffed = |b: u8| b == 0x2A || b == 0x55;
        // The byte in hand is 0xFF, all of it read or the last bit a 1 of
        // padding. (After a marker, which the reader never passes, it is
        // 0xFF as well, but the byte at `pos` is then the marker's.)
        if self.c == 0xFF && self.ct <= 1 {
            return self.pos + 1 == len && stuffed(self.data[self.pos]);
        }
        let mask = (1 << self.ct) - 1;
        let from_zero = 0x55 >> (8 - self.ct);
        let padding = self.c & mask;
        self.pos == len && (padding == from_zero || padding == from_zero ^ mask)
    }

    #[inline]
    pub(crate) fn bit(&mut self) -> u32 {
        if self.ct == 0 {
            let b = self.data[self.pos];
            if self.c == 0xFF {
                if b > 0x8F {
                    self.ct = 8;
                } else {
                    self.c = u32::from(b);
                    self.pos += 1;
                    self.ct = 7;
                }
            } else {
                self.c = u32::from(b);
                self.pos += 1;
                self.ct = 8;
            }
        }
        self.ct -= 1;
        self.c >> self.ct & 1
    }
}

#[cfg(test)]
pub(crate) mod encoder {
    //! The MQ encoder (T.800 Annex C.2), for tests. Its probability states
    //! are Table C.2 as [`spec`](super::spec) transcribes it, not the
    //! decoders' tables, so that a test of a decoder against it does not
    //! take a mistake in those for the standard.

    use super::Context;
    use super::spec::TABLE_C2;

    pub(crate) struct MqEncoder {
        a: u32,
        c: u32,
        ct: u32,
        b: i32,
        /// Whether `b` is a byte of the output rather than the one
        /// before it.
        started: bool,
        out: Vec<u8>,
        /// Renormalisation shifts so far, which a decoder makes at the same
        /// decisions (C.3.3): each takes one more bit of the codeword into
        /// its code register's upper half, which holds 15 after INITDEC.
        shifts: u64,
    }

    impl MqEncoder {
        pub(crate) fn new() -> Self {
            Self {
                a: 0x8000,
                c: 0,
                ct: 12,
                b: 0,
                started: false,
                out: Vec::new(),
                shifts: 0,
            }
        }

        /// The bits of the codeword a decoder has taken into its code
        /// register's upper half once it has decoded every decision so far:
        /// 15 after INITDEC, then one a renormalisation shift.
        pub(crate) fn taken(&self) -> u64 {
            15 + self.shifts
        }

        fn byte_out(&mut self) {
            if self.b == 0xFF {
                self.push();
                self.b = (self.c >> 20) as i32;
                self.c &= 0xFFFFF;
                self.ct = 7;
            } else if self.c < 0x800_0000 {
                self.push();
                self.b = (self.c >> 19) as i32;
                self.c &= 0x7FFFF;
                self.ct = 8;
            } else {
                self.b += 1;
                if self.b == 0xFF {
                    self.c &= 0x7FF_FFFF;
                    self.push();
                    self.b = (self.c >> 20) as i32;
                    self.c &= 0xFFFFF;
                    self.ct = 7;
                } else {
                    self.push();
                    self.b = (self.c >> 19) as i32;
                    self.c &= 0x7FFFF;
                    self.ct = 8;
                }
            }
        }

        fn push(&mut self) {
            if self.started {
                self.out.push(self.b as u8);
            }
            self.started = true;
        }

        fn renormalise(&mut self) {
            loop {
                self.a <<= 1;
                self.c <<= 1;
                self.ct -= 1;
                self.shifts += 1;
                if self.ct == 0 {
                    self.byte_out();
                }
                if self.a & 0x8000 != 0 {
                    break;
                }
            }
        }

        pub(crate) fn encode(&mut self, cx: &mut Context, d: u32) {
            let (qe, nmps, nlps, switch) = TABLE_C2[usize::from(cx.state)];
            if d == u32::from(cx.mps) {
                self.a -= qe;
                if self.a & 0x8000 == 0 {
                    if self.a < qe {
                        self.a = qe;
                    } else {
                        self.c += qe;
                    }
                    cx.state = nmps;
                    self.renormalise();
                } else {
                    self.c += qe;
                }
            } else {
                self.a -= qe;
                if self.a < qe {
                    self.c += qe;
                } else {
                    self.a = qe;
                }
                if switch == 1 {
                    cx.mps ^= 1;
                }
                cx.state = nlps;
                self.renormalise();
            }
        }

        /// Flushes (C.2.9) and gives the codeword.
        pub(crate) fn finish(mut self) -> Vec<u8> {
            let temp = self.c + self.a;
            self.c |= 0xFFFF;
            if self.c >= temp {
                self.c -= 0x8000;
            }
            self.c <<= self.ct;
            self.byte_out();
            self.c <<= self.ct;
            self.byte_out();
            if self.b != 0xFF {
                self.push();
            }
            self.out
        }

        /// Terminates as predictable termination has it (D.4.2) and gives
        /// the codeword: the bits of the code register that the decoder
        /// needs pushed out through the byte buffer, and the buffer pushed
        /// out unless it holds 0xFF, which the decoder supplies itself.
        pub(crate) fn finish_predictable(mut self) -> Vec<u8> {
            let mut k = 12 - self.ct as i32;
            while k > 0 {
                self.c <<= self.ct;
                self.ct = 0;
                self.byte_out();
                k -= self.ct as i32;
            }
            if self.b != 0xFF {
                self.push();
            }
            self.out
        }
    }
}

#[cfg(test)]
pub(crate) mod spec {
    //! Values transcribed from T.800 for known-answer tests: Table C.2,
    //! Table D.7 and the worked decoding example of J.10.

    use super::Context;
    use crate::tile::Orient;

    /// Table C.2: Qe, NMPS, NLPS and SWITCH for each index.
    pub(crate) const TABLE_C2: [(u32, u8, u8, u8); 47] = [
        (0x5601, 1, 1, 1),
        (0x3401, 2, 6, 0),
        (0x1801, 3, 9, 0),
        (0x0AC1, 4, 12, 0),
        (0x0521, 5, 29, 0),
        (0x0221, 38, 33, 0),
        (0x5601, 7, 6, 1),
        (0x5401, 8, 14, 0),
        (0x4801, 9, 14, 0),
        (0x3801, 10, 14, 0),
        (0x3001, 11, 17, 0),
        (0x2401, 12, 18, 0),
        (0x1C01, 13, 20, 0),
        (0x1601, 29, 21, 0),
        (0x5601, 15, 14, 1),
        (0x5401, 16, 14, 0),
        (0x5101, 17, 15, 0),
        (0x4801, 18, 16, 0),
        (0x3801, 19, 17, 0),
        (0x3401, 20, 18, 0),
        (0x3001, 21, 19, 0),
        (0x2801, 22, 19, 0),
        (0x2401, 23, 20, 0),
        (0x2201, 24, 21, 0),
        (0x1C01, 25, 22, 0),
        (0x1801, 26, 23, 0),
        (0x1601, 27, 24, 0),
        (0x1401, 28, 25, 0),
        (0x1201, 29, 26, 0),
        (0x1101, 30, 27, 0),
        (0x0AC1, 31, 28, 0),
        (0x09C1, 32, 29, 0),
        (0x08A1, 33, 30, 0),
        (0x0521, 34, 31, 0),
        (0x0441, 35, 32, 0),
        (0x02A1, 36, 33, 0),
        (0x0221, 37, 34, 0),
        (0x0141, 38, 35, 0),
        (0x0111, 39, 36, 0),
        (0x0085, 40, 37, 0),
        (0x0049, 41, 38, 0),
        (0x0025, 42, 39, 0),
        (0x0015, 43, 40, 0),
        (0x0009, 44, 41, 0),
        (0x0005, 45, 42, 0),
        (0x0001, 45, 43, 0),
        (0x5601, 46, 46, 0),
    ];

    /// Table D.7: each context label's initial index, the most probable
    /// symbol 0.
    pub(crate) fn initial() -> [Context; 19] {
        std::array::from_fn(|label| {
            Context::new(match label {
                18 => 46,
                17 => 3,
                0 => 4,
                _ => 0,
            })
        })
    }

    /// A code-block of J.10, one sample wide.
    pub(crate) struct CodeBlock {
        pub(crate) orient: Orient,
        /// Bit-planes coded: the subband's, less the zero bit-planes of
        /// Tables J.20 and J.21.
        pub(crate) planes: u32,
        pub(crate) passes: u16,
        pub(crate) bytes: &'static [u8],
        /// Tables J.22 and J.23: each context label and the bit decoded.
        pub(crate) decisions: &'static [(usize, u32)],
        pub(crate) coefficients: &'static [i32],
    }

    pub(crate) const EXAMPLE: [CodeBlock; 2] = [
        CodeBlock {
            orient: Orient::Ll,
            planes: 9 - 3,
            passes: 16,
            bytes: &[0x01, 0x8F, 0x0D, 0xC8, 0x75, 0x5D],
            decisions: &[
                (17, 1),
                (18, 1),
                (18, 1),
                (9, 1),
                (3, 0),
                (3, 1),
                (10, 0),
                (3, 1),
                (10, 0),
                (15, 0),
                (0, 1),
                (9, 1),
                (4, 1),
                (10, 0),
                (15, 1),
                (15, 0),
                (15, 1),
                (16, 0),
                (15, 0),
                (16, 0),
                (16, 1),
                (16, 1),
                (16, 0),
                (16, 0),
                (16, 1),
                (16, 1),
                (16, 1),
                (16, 0),
                (16, 1),
                (16, 0),
                (16, 0),
                (16, 0),
                (16, 0),
                (16, 1),
            ],
            coefficients: &[-26, -22, -30, -32, -19],
        },
        CodeBlock {
            orient: Orient::Lh,
            planes: 10 - 7,
            passes: 7,
            bytes: &[0x0F, 0xB1, 0x76],
            decisions: &[
                (17, 1),
                (18, 0),
                (18, 1),
                (9, 0),
                (3, 0),
                (0, 0),
                (3, 0),
                (3, 0),
                (14, 0),
                (0, 0),
                (3, 1),
                (10, 0),
                (3, 1),
                (10, 0),
                (3, 0),
                (16, 1),
            ],
            coefficients: &[1, 5, 1, 0],
        },
    ];
}

#[cfg(test)]
mod tests {
    use super::encoder::MqEncoder;
    use super::*;
    use proptest::prelude::*;

    fn with_sentinel(mut v: Vec<u8>) -> Vec<u8> {
        v.extend_from_slice(&[0xFF, 0xFF]);
        v
    }

    proptest! {
        #[test]
        fn decodes_what_the_encoder_wrote(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.2)), 0..3000)
        ) {
            let init = [Context::new(0), Context::new(3), Context::new(46), Context::new(4)];
            let mut enc = MqEncoder::new();
            let mut cx = init;
            for &(k, d) in &symbols {
                enc.encode(&mut cx[k], u32::from(d));
            }
            let data = with_sentinel(enc.finish());
            let mut dec = Mq::new(&data);
            let mut cx = init;
            for &(k, d) in &symbols {
                prop_assert_eq!(dec.decode(&mut cx[k]), u32::from(d));
            }
        }

        /// And what it wrote under predictable termination (D.4.2), which
        /// never ends with 0xFF: the decoder feeds one in its place. A
        /// decoder that watches finds that it ends predictably.
        #[test]
        fn decodes_what_predictable_termination_wrote(
            symbols in proptest::collection::vec((0usize..4, proptest::bool::weighted(0.3)), 0..400)
        ) {
            let init = [Context::new(0), Context::new(3), Context::new(46), Context::new(4)];
            let mut enc = MqEncoder::new();
            let mut cx = init;
            for &(k, d) in &symbols {
                enc.encode(&mut cx[k], u32::from(d));
            }
            let bytes = enc.finish_predictable();
            prop_assert!(bytes.last() != Some(&0xFF));
            let data = with_sentinel(bytes);
            let mut dec = Mq::<true>::start(&data);
            let mut cx = init;
            for &(k, d) in &symbols {
                prop_assert_eq!(dec.decode(&mut cx[k]), u32::from(d));
            }
            prop_assert!(dec.ends_predictably());
        }

        #[test]
        fn decoding_any_bytes_stays_inside_them(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            let data = with_sentinel(bytes);
            let mut dec = Mq::new(&data);
            let mut cx = [Context::new(0); 19];
            for i in 0..2000 {
                dec.decode(&mut cx[i % 19]);
            }
            let mut raw = Raw::new(&data);
            for _ in 0..1000 {
                raw.bit();
            }
        }
    }

    /// D.6: the first bit after 0xFF is dropped, whatever it is; a byte
    /// above 0x8F after 0xFF is a marker, never read.
    #[test]
    fn raw_bits_skip_the_stuffed_bit_and_stop_at_markers() {
        let data = with_sentinel(vec![0xFF, 0x7F, 0xFF, 0x0F, 0xA5, 0xFF, 0x8F, 0xFF, 0x90]);
        let mut raw = Raw::new(&data);
        let want = concat!(
            "11111111", "1111111", "11111111", "0001111", "10100101", "11111111", "0001111",
            "11111111",
        );
        for (i, bit) in want.bytes().enumerate() {
            assert_eq!(raw.bit(), u32::from(bit - b'0'), "bit {i}");
        }
        assert_eq!(raw.pos, 8);
        assert!((0..40).all(|_| raw.bit() == 1));
        assert_eq!(raw.pos, 8);
    }

    /// D.6 under predictable termination: the bits of a raw segment's
    /// last byte past those read alternate, from 0 as D.6 says they should
    /// or from 1, and a last byte of 0xFF, of bits read or made so by one
    /// bit of padding, is followed by the byte its stuffing begins: the
    /// stuffed 0 and seven bits alternating. Anything else ends otherwise,
    /// as does a byte more.
    #[test]
    fn raw_padding_alternates_from_either_bit() {
        let ends = |bytes: &[u8], read: usize| {
            let data = with_sentinel(bytes.to_vec());
            let mut raw = Raw::new(&data);
            for _ in 0..read {
                raw.bit();
            }
            raw.ends_predictably()
        };
        // One bit read and seven of padding: from 0, from 1, neither.
        assert!(ends(&[0xAA], 1));
        assert!(ends(&[0xD5], 1));
        assert!(!ends(&[0xD4], 1));
        assert!(!ends(&[0xAB], 1));
        // Six read and two of padding.
        assert!(ends(&[0x01], 6));
        assert!(ends(&[0x02], 6));
        assert!(!ends(&[0x00], 6));
        assert!(!ends(&[0x03], 6));
        // Seven read and one of padding, either bit; but a byte of 0xFF
        // must not be the last.
        assert!(ends(&[0xFE], 7));
        assert!(!ends(&[0xFF], 7));
        assert!(ends(&[0xFF, 0x2A], 7));
        assert!(ends(&[0xFF, 0x55], 7));
        assert!(!ends(&[0xFF, 0x2B], 7));
        // A byte of 0xFF read whole.
        assert!(ends(&[0xFF, 0x2A], 8));
        assert!(ends(&[0xFF, 0x55], 8));
        assert!(!ends(&[0xFF, 0x54], 8));
        assert!(!ends(&[0xFF, 0x2A, 0x00], 8));
        assert!(!ends(&[0xFF], 8));
        // A byte after 0xFF holds seven bits: three read, four of padding.
        assert!(ends(&[0xFF, 0x65], 11));
        assert!(ends(&[0xFF, 0x6A], 11));
        assert!(!ends(&[0xFF, 0x66], 11));
        // A byte read whole, and nothing after it.
        assert!(ends(&[0x12], 8));
        assert!(!ends(&[0x12, 0x34], 8));
        // The 1 bits fed at a marker are not padding.
        assert!(!ends(&[0xFF, 0x90], 9));
        assert!(!ends(&[0xFF, 0x90], 15));
        assert!(!ends(&[0xFF, 0x90], 16));
    }

    /// Under predictable termination a codeword is D.4.2's, whose value
    /// lies within every interval decoding takes it through. Nine decisions
    /// in the UNIFORM context, 1 1 1 1 1 0 1 0 0, terminate as 0xFF 0x69.
    /// 0xFF 0x89, the second byte's carry bit set, decodes the same
    /// decisions and leaves the same registers, the value's excess over the
    /// interval's top shifted out of the 32-bit code register: it does not
    /// end predictably.
    #[test]
    fn a_codeword_above_its_interval_does_not_end_predictably() {
        let decisions = [1, 1, 1, 1, 1, 0, 1, 0, 0];
        let uniform = spec::initial()[18];
        let mut enc = MqEncoder::new();
        let mut cx = uniform;
        for &d in &decisions {
            enc.encode(&mut cx, d);
        }
        assert_eq!(enc.finish_predictable(), [0xFF, 0x69]);
        let decode = |bytes: &[u8]| {
            let data = with_sentinel(bytes.to_vec());
            let mut mq = Mq::<true>::start(&data);
            let mut cx = uniform;
            let got: Vec<u32> = decisions.iter().map(|_| mq.decode(&mut cx)).collect();
            let registers = (mq.a, mq.c, mq.ct, mq.past, mq.pos);
            (got, registers, mq.ends_predictably())
        };
        let (got, registers, ends) = decode(&[0xFF, 0x69]);
        assert_eq!((got, ends), (decisions.to_vec(), true));
        let (got, twin, ends) = decode(&[0xFF, 0x89]);
        assert_eq!((got, ends), (decisions.to_vec(), false));
        assert_eq!(twin, registers);
    }

    /// Every run of up to 13 decisions in the UNIFORM context terminates
    /// predictably (D.4.2) to a codeword that ends predictably; and where
    /// that codeword's last byte follows 0xFF, no other byte in its place
    /// that decodes the same decisions does: among them 26 that would but
    /// for the watch, whose value passes the interval's top.
    #[test]
    fn no_other_last_byte_after_ff_ends_predictably() {
        let uniform = spec::initial()[18];
        let mut unwatched = 0;
        for len in 0..=13 {
            for bits in 0..1u32 << len {
                let decisions: Vec<u32> = (0..len).rev().map(|i| bits >> i & 1).collect();
                let mut enc = MqEncoder::new();
                let mut cx = uniform;
                for &d in &decisions {
                    enc.encode(&mut cx, d);
                }
                let bytes = enc.finish_predictable();
                let decode = |bytes: &[u8]| {
                    let data = with_sentinel(bytes.to_vec());
                    let mut mq = Mq::<true>::start(&data);
                    let mut cx = uniform;
                    let same = decisions.iter().all(|&d| mq.decode(&mut cx) == d);
                    let ends = mq.ends_predictably();
                    // As the decoder would have it with no watch.
                    mq.above = false;
                    (same, ends, mq.ends_predictably())
                };
                assert_eq!(decode(&bytes), (true, true, true), "{decisions:?}");
                let n = bytes.len();
                if n < 2 || bytes[n - 2] != 0xFF {
                    continue;
                }
                for b in (0..=0x8F).filter(|&b| b != bytes[n - 1]) {
                    let mut other = bytes.clone();
                    other[n - 1] = b;
                    let (same, ends, unwatched_ends) = decode(&other);
                    assert!(!(same && ends), "{decisions:?}: {bytes:02X?}, {other:02X?}");
                    unwatched += u32::from(same && unwatched_ends);
                }
            }
        }
        assert_eq!(unwatched, 26);
    }

    #[test]
    fn states_follow_table_c2() {
        for (i, &(qe, nmps, nlps, switch)) in spec::TABLE_C2.iter().enumerate() {
            assert_eq!(STATES[i], (qe, nmps, nlps, switch == 1), "index {i}");
        }
    }

    /// INITDEC and BYTEIN (C.3.4, C.3.5): a byte enters above the low eight
    /// bits; one after 0xFF enters a bit higher and holds 7 bits where it is
    /// at most 0x8F, and is a marker otherwise, left unread with 0xFF00
    /// added in its place.
    #[test]
    fn the_byte_after_ff_holds_seven_bits_or_is_a_marker() {
        let registers = |bytes: &[u8]| {
            let data = with_sentinel(bytes.to_vec());
            let mq = Mq::new(&data);
            (mq.c, mq.ct, mq.pos)
        };
        assert_eq!(registers(&[0x12, 0x34]), (0x091A_0000, 1, 1));
        assert_eq!(registers(&[0xFF, 0x8F]), (0x800F_0000, 0, 1));
        assert_eq!(registers(&[0xFF, 0x90]), (0x7FFF_8000, 1, 0));
    }

    /// DECODE and RENORMD at a marker (Figures C.15, C.16 and C.18), from
    /// index 0: the upper sub-interval, the smaller, gives the less
    /// probable symbol, and the two shifts that follow take 0xFF00 in.
    #[test]
    fn a_decision_at_a_marker_shifts_in_one_bits() {
        let data = with_sentinel(vec![0xFF, 0x90]);
        let mut mq = Mq::new(&data);
        let mut cx = Context::new(0);
        assert_eq!(mq.decode(&mut cx), 1);
        assert_eq!(cx, Context { state: 1, mps: 1 });
        assert_eq!((mq.a, mq.c, mq.ct, mq.pos), (0xA7FC, 0xA7FB_FE00, 7, 0));
    }

    /// Tables J.22 and J.23.
    #[test]
    fn the_worked_example_decodes_to_its_decisions() {
        for block in &spec::EXAMPLE {
            let data = with_sentinel(block.bytes.to_vec());
            let mut mq = Mq::new(&data);
            let mut cx = spec::initial();
            for (i, &(label, bit)) in block.decisions.iter().enumerate() {
                assert_eq!(mq.decode(&mut cx[label]), bit, "decision {i}");
            }
        }
    }

    /// The decisions of Tables J.22 and J.23, coded and flushed (C.2.9),
    /// give the example's bytes up to the last, which the flush settles,
    /// and decode to the decisions.
    #[test]
    fn the_worked_example_codes_to_bytes_that_decode() {
        for block in &spec::EXAMPLE {
            let mut enc = MqEncoder::new();
            let mut cx = spec::initial();
            for &(label, bit) in block.decisions {
                enc.encode(&mut cx[label], bit);
            }
            let bytes = enc.finish();
            let settled = block.bytes.len() - 1;
            assert_eq!(bytes.len(), block.bytes.len());
            assert_eq!(bytes[..settled], block.bytes[..settled]);
            let data = with_sentinel(bytes);
            let mut mq = Mq::new(&data);
            let mut cx = spec::initial();
            for (i, &(label, bit)) in block.decisions.iter().enumerate() {
                assert_eq!(mq.decode(&mut cx[label]), bit, "decision {i}");
            }
        }
    }
}
