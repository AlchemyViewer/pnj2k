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
pub(crate) struct Mq<'a> {
    data: &'a [u8],
    pos: usize,
    c: u32,
    a: u32,
    ct: u32,
}

impl<'a> Mq<'a> {
    /// Starts decoding `data`, which must end with 0xFF 0xFF (INITDEC).
    pub(crate) fn new(data: &'a [u8]) -> Self {
        debug_assert!(data.ends_with(&[0xFF, 0xFF]));
        let mut mq = Self {
            data,
            pos: 0,
            c: u32::from(data[0]) << 16,
            a: 0x8000,
            ct: 0,
        };
        mq.byte_in();
        mq.c <<= 7;
        mq.ct -= 7;
        mq
    }

    fn byte_in(&mut self) {
        if self.data[self.pos] == 0xFF {
            let next = self.data[self.pos + 1];
            if next > 0x8F {
                self.c = self.c.wrapping_add(0xFF00);
                self.ct = 8;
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
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.a & 0x8000 != 0 {
                break;
            }
        }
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
        debug_assert!(data.ends_with(&[0xFF, 0xFF]));
        Self {
            data,
            pos: 0,
            c: 0,
            ct: 0,
        }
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
    //! The MQ encoder (T.800 Annex C.2), for tests.

    use super::{Context, STATES};

    pub(crate) struct MqEncoder {
        a: u32,
        c: u32,
        ct: u32,
        b: i32,
        /// Whether `b` is a byte of the output rather than the one
        /// before it.
        started: bool,
        out: Vec<u8>,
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
            }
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
                if self.ct == 0 {
                    self.byte_out();
                }
                if self.a & 0x8000 != 0 {
                    break;
                }
            }
        }

        pub(crate) fn encode(&mut self, cx: &mut Context, d: u32) {
            let (qe, nmps, nlps, switch) = STATES[usize::from(cx.state)];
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
                if switch {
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
    }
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

    #[test]
    fn raw_bits_skip_the_stuffed_bit_and_stop_at_markers() {
        let data = with_sentinel(vec![0xFF, 0x7F, 0xFF, 0x90]);
        let mut raw = Raw::new(&data);
        let bits: Vec<u32> = (0..8 + 7 + 8 + 8).map(|_| raw.bit()).collect();
        assert!(bits[..8].iter().all(|&b| b == 1));
        assert!(bits[8..15].iter().all(|&b| b == 1));
        // 0xFF then a marker: ones from then on, the marker never read.
        assert!(bits[15..].iter().all(|&b| b == 1));
        assert_eq!(raw.pos, 3);
    }
}
