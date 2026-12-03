//! Packet header bits (T.800 B.10.1): most significant bit first, with a
//! zero bit stuffed after every 0xFF byte.

/// Why a packet header could not be read on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bad {
    /// The header's bytes end before the bits it needs.
    Short,
    /// The header holds values that cannot be right, or runs into a marker.
    Invalid,
}

/// Whether none of the eight bytes of `word` is 0xFF: none of the bytes of
/// its complement is zero.
fn no_ff(word: u64) -> bool {
    let ones = !word;
    ones.wrapping_sub(0x0101_0101_0101_0101) & !ones & 0x8080_8080_8080_8080 == 0
}

/// Reads a packet header's bits from a byte slice.
///
/// The bits are taken from a 64-bit buffer that holds those of the next
/// bytes with their stuffed bits already taken out, most significant
/// first, refilled to at least 57 bits where the data holds as many: a bit
/// is a shift, and a field of up to 32 bits one shift and a mask, rather
/// than a step a bit. A refill stops at the data's end and at a byte with
/// a set MSB after 0xFF, and a read fails only where it needs a bit past
/// them, as one bit after another would: [`Bad::Short`] at the end and
/// [`Bad::Invalid`] at such a byte.
#[derive(Clone, Debug)]
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    /// The next byte a refill takes.
    pos: usize,
    /// The unread bits, the next in the most significant place.
    buf: u64,
    /// How many bits of `buf` are unread.
    count: u32,
    /// Whether every byte taken has given eight bits, none following
    /// 0xFF: the bytes none of whose bits has been read are then the
    /// whole bytes the unread bits make, and [`consumed`](Self::consumed)
    /// counts them without stepping back through the data.
    plain: bool,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut bits = Self {
            data,
            pos: 0,
            buf: 0,
            count: 0,
            plain: true,
        };
        // Filled at once, as a first refill would fill it, where the first
        // eight bytes hold no 0xFF: most headers then need no refill.
        if let Some(&first) = data.first_chunk::<8>() {
            let word = u64::from_be_bytes(first);
            if no_ff(word) {
                (bits.buf, bits.count, bits.pos) = (word, 64, 8);
            }
        }
        bits
    }

    /// The bits byte `i` holds: seven after 0xFF, whose stuffed MSB is no
    /// part of the header, and otherwise eight.
    fn width(&self, i: usize) -> u32 {
        if i > 0 && self.data[i - 1] == 0xFF {
            7
        } else {
            8
        }
    }

    /// Takes bytes into the buffer while there is room for a whole one and
    /// the data has one that can be taken.
    #[cold]
    #[inline(never)]
    fn refill(&mut self) {
        if self.count > 56 {
            return;
        }
        // Where the next eight bytes, and the byte before them, hold no
        // 0xFF, each byte gives eight bits: as many whole bytes as there
        // is room for are taken at once.
        if let Some(&next) = self.data[self.pos..].first_chunk::<8>() {
            let word = u64::from_be_bytes(next);
            let before = self.pos.checked_sub(1).map_or(0, |i| self.data[i]);
            if before != 0xFF && no_ff(word) {
                // The bits past the last whole byte there is room for.
                let past = (64 - self.count) % 8;
                self.buf |= (word >> self.count) >> past << past;
                self.pos += ((64 - self.count) / 8) as usize;
                self.count = 64 - past;
                return;
            }
        }
        while self.count <= 56 {
            let Some(&byte) = self.data.get(self.pos) else {
                return;
            };
            let width = self.width(self.pos);
            if width == 7 {
                if byte >= 0x80 {
                    return;
                }
                self.plain = false;
            }
            let payload = u64::from(byte) & ((1 << width) - 1);
            self.buf |= payload << (64 - self.count - width);
            self.count += width;
            self.pos += 1;
        }
    }

    /// Why no more bits could be taken: the end of the data, or a byte
    /// after 0xFF with a set MSB, whether a marker's or damage.
    fn why(&self) -> Bad {
        if self.pos < self.data.len() {
            Bad::Invalid
        } else {
            Bad::Short
        }
    }

    /// Bytes consumed so far: every byte any of whose bits has been read.
    /// The buffer's unread bits are the rest of such a byte, if any, and
    /// the bytes after it whole.
    pub(crate) fn consumed(&self) -> usize {
        if self.plain {
            return self.pos - (self.count / 8) as usize;
        }
        let (mut unread, mut at) = (self.count, self.pos);
        while unread > 0 {
            let width = self.width(at - 1);
            if unread < width {
                break;
            }
            unread -= width;
            at -= 1;
        }
        at
    }

    /// Reads one bit. After 0xFF, the next byte's MSB must be a stuffed
    /// zero, leaving seven payload bits (T.800 B.10.1). A set MSB makes
    /// the header invalid, whether it belongs to a marker or damaged data.
    #[inline(always)]
    pub(crate) fn bit(&mut self) -> Result<u32, Bad> {
        if self.count == 0 {
            self.refill();
            if self.count == 0 {
                return Err(self.why());
            }
        }
        let bit = (self.buf >> 63) as u32;
        self.buf <<= 1;
        self.count -= 1;
        Ok(bit)
    }

    /// Reads `n` bits, at most 32, as an unsigned value.
    #[inline(always)]
    pub(crate) fn bits(&mut self, n: u32) -> Result<u32, Bad> {
        debug_assert!(n <= 32, "{n} bits at once");
        if n == 0 {
            return Ok(0);
        }
        if self.count < n {
            self.refill();
            if self.count < n {
                return Err(self.why());
            }
        }
        let v = (self.buf >> (64 - n)) as u32;
        self.buf <<= n;
        self.count -= n;
        Ok(v)
    }

    /// Reads a length field of `n` bits (T.800 B.10.7.1), which may be
    /// more than the length needs (its NOTE 2: any number is valid). Past
    /// 32 bits, those above the last 32 must be zero: no tile-part holds a
    /// longer one, which is [`Bad::Invalid`].
    #[inline(always)]
    pub(crate) fn length(&mut self, n: u32) -> Result<u32, Bad> {
        if n <= 32 {
            self.bits(n)
        } else {
            self.long_length(n)
        }
    }

    /// [`length`](Self::length) of more than 32 bits: its high bits one at
    /// a time, so that the first set one is found as it is read.
    #[cold]
    #[inline(never)]
    fn long_length(&mut self, n: u32) -> Result<u32, Bad> {
        for _ in 32..n {
            if self.bit()? != 0 {
                return Err(Bad::Invalid);
            }
        }
        self.bits(32)
    }

    /// Ends the header on a byte boundary: after a final 0xFF, the stuffed
    /// byte that follows it belongs to the header too.
    pub(crate) fn align(&mut self) -> Result<(), Bad> {
        let at = self.consumed();
        (self.pos, self.buf, self.count) = (at, 0, 0);
        if at > 0 && self.data[at - 1] == 0xFF {
            match self.data.get(at) {
                None => return Err(Bad::Short),
                Some(&b) if b >= 0x80 => return Err(Bad::Invalid),
                Some(_) => self.pos += 1,
            }
        }
        Ok(())
    }

    /// The number of coding passes a code-block contributes (T.800 Table
    /// B.4).
    #[inline(always)]
    pub(crate) fn passes(&mut self) -> Result<u32, Bad> {
        if self.bit()? == 0 {
            return Ok(1);
        }
        if self.bit()? == 0 {
            return Ok(2);
        }
        let v = self.bits(2)?;
        if v < 3 {
            return Ok(3 + v);
        }
        let v = self.bits(5)?;
        if v < 31 {
            return Ok(6 + v);
        }
        Ok(37 + self.bits(7)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reader a bit at a time, as it was: what [`Bits`] gives, read for read.
    #[derive(Clone, Debug)]
    struct Reference<'a> {
        data: &'a [u8],
        pos: usize,
        byte: u8,
        left: u8,
    }

    impl<'a> Reference<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self {
                data,
                pos: 0,
                byte: 0,
                left: 0,
            }
        }

        /// Bytes consumed so far.
        fn consumed(&self) -> usize {
            self.pos
        }

        /// Reads one bit. After 0xFF, the next byte's MSB must be a stuffed
        /// zero, leaving seven payload bits (T.800 B.10.1). A set MSB makes
        /// the header invalid, whether it belongs to a marker or damaged data.
        fn bit(&mut self) -> Result<u32, Bad> {
            if self.left == 0 {
                let next = *self.data.get(self.pos).ok_or(Bad::Short)?;
                self.left = if self.pos > 0 && self.data[self.pos - 1] == 0xFF {
                    if next >= 0x80 {
                        return Err(Bad::Invalid);
                    }
                    7
                } else {
                    8
                };
                self.byte = next;
                self.pos += 1;
            }
            self.left -= 1;
            Ok(u32::from(self.byte >> self.left & 1))
        }

        /// Reads `n` bits, at most 32, as an unsigned value.
        fn bits(&mut self, n: u32) -> Result<u32, Bad> {
            let mut v = 0u64;
            for _ in 0..n {
                v = v << 1 | u64::from(self.bit()?);
            }
            Ok(v as u32)
        }

        /// Reads a length field of `n` bits (T.800 B.10.7.1): a set bit
        /// above the last 32 is invalid as soon as it is read.
        fn length(&mut self, n: u32) -> Result<u32, Bad> {
            let mut v = 0u64;
            for i in 0..n {
                let bit = self.bit()?;
                if bit == 1 && n - i > 32 {
                    return Err(Bad::Invalid);
                }
                v = v << 1 | u64::from(bit);
            }
            Ok(v as u32)
        }

        /// Ends the header on a byte boundary: after a final 0xFF, the stuffed
        /// byte that follows it belongs to the header too.
        fn align(&mut self) -> Result<(), Bad> {
            self.left = 0;
            if self.pos > 0 && self.data[self.pos - 1] == 0xFF {
                match self.data.get(self.pos) {
                    None => return Err(Bad::Short),
                    Some(&b) if b >= 0x80 => return Err(Bad::Invalid),
                    Some(_) => self.pos += 1,
                }
            }
            Ok(())
        }

        /// The number of coding passes a code-block contributes (T.800 Table
        /// B.4).
        fn passes(&mut self) -> Result<u32, Bad> {
            if self.bit()? == 0 {
                return Ok(1);
            }
            if self.bit()? == 0 {
                return Ok(2);
            }
            let v = self.bits(2)?;
            if v < 3 {
                return Ok(3 + v);
            }
            let v = self.bits(5)?;
            if v < 31 {
                return Ok(6 + v);
            }
            Ok(37 + self.bits(7)?)
        }
    }

    #[test]
    fn stuffing_skips_the_bit_after_ff() {
        let mut b = Bits::new(&[0xFF, 0x7F, 0x80]);
        assert_eq!(b.bits(8).unwrap(), 0xFF);
        // The next byte gives 7 bits, all ones.
        assert_eq!(b.bits(7).unwrap(), 0x7F);
        assert_eq!(b.bit().unwrap(), 1);
        assert_eq!(b.consumed(), 3);
    }

    /// After 0xFF, a marker or any other byte with a set MSB is invalid.
    #[test]
    fn a_marker_after_ff_ends_the_header_as_invalid() {
        let mut b = Bits::new(&[0xFF, 0x91, 0x00]);
        assert_eq!(b.bits(8), Ok(0xFF));
        b.bit().unwrap_err();
        assert_ne!(Bits::new(&[0xFF, 0x80]).bits(9), Bits::new(&[0xFF]).bits(9));
    }

    #[test]
    fn alignment_takes_the_byte_after_a_final_ff() {
        let mut b = Bits::new(&[0x7F, 0x00, 0x12]);
        b.bits(3).unwrap();
        b.align().unwrap();
        assert_eq!(b.consumed(), 1);
        let mut b = Bits::new(&[0xFF, 0x00, 0x12]);
        b.bits(3).unwrap();
        b.align().unwrap();
        assert_eq!(b.consumed(), 2);
        let mut b = Bits::new(&[0xFF, 0x00, 0x12]);
        b.bits(8).unwrap();
        b.align().unwrap();
        assert_eq!(b.consumed(), 2);
        assert_eq!(Bits::new(&[0xFF]).align(), Ok(()));
        let mut b = Bits::new(&[0xFF]);
        b.bit().unwrap();
        assert_eq!(b.align(), Err(Bad::Short));
        let mut b = Bits::new(&[0xFF, 0x90]);
        b.bit().unwrap();
        assert_eq!(b.align(), Err(Bad::Invalid));
    }

    #[test]
    fn pass_counts_follow_table_b4() {
        let cases: [(&[u8], u32); 6] = [
            (&[0b0000_0000], 1),
            (&[0b1000_0000], 2),
            (&[0b1100_0000], 3),
            (&[0b1110_0000], 5),
            (&[0b1111_0000, 0b0000_0000], 6),
            (&[0b1111_1111, 0b0111_1111, 0b1000_0000], 37 + 0b111_1111),
        ];
        for (bytes, n) in cases {
            assert_eq!(Bits::new(bytes).passes(), Ok(n), "{bytes:?}");
        }
        assert_eq!(Bits::new(&[0xFF, 0x00]).passes(), Ok(36));
        assert_eq!(Bits::new(&[0xFF]).passes(), Err(Bad::Short));
    }

    /// Where the codewords of T.800 Table B.4 change length: 4 is 1101,
    /// 36 the last of nine bits, and 37 and 38 the first of sixteen. The
    /// longer ones follow a zero bit, so that none meets a stuffed bit.
    #[test]
    fn pass_count_codewords_change_length_as_table_b4() {
        assert_eq!(Bits::new(&[0b1101_0000]).passes(), Ok(4));
        let cases: [(&[u8], u32); 5] = [
            (&[0b0111_1000, 0b0000_0000], 6),
            (&[0b0111_1111, 0b0100_0000], 35),
            (&[0b0111_1111, 0b1000_0000], 36),
            (&[0b0111_1111, 0b1100_0000, 0b0000_0000], 37),
            (&[0b0111_1111, 0b1100_0000, 0b1000_0000], 38),
        ];
        for (bytes, n) in cases {
            let mut b = Bits::new(bytes);
            assert_eq!(b.bit(), Ok(0));
            assert_eq!(b.passes(), Ok(n), "{bytes:?}");
        }
    }

    /// One read of a header, as [`the_reader_reads_as_one_bit_after_another_did`]
    /// draws them.
    #[derive(Clone, Copy, Debug)]
    enum Op {
        Bit,
        Bits(u32),
        Passes,
        Length(u32),
        Align,
    }

    fn ops() -> impl proptest::strategy::Strategy<Value = Vec<Op>> {
        use proptest::prelude::*;
        proptest::collection::vec(
            prop_oneof![
                4 => Just(Op::Bit),
                3 => (0u32..=32).prop_map(Op::Bits),
                2 => Just(Op::Passes),
                2 => (0u32..=80).prop_map(Op::Length),
                1 => Just(Op::Align),
            ],
            0..48,
        )
    }

    fn header_bytes() -> impl proptest::strategy::Strategy<Value = Vec<u8>> {
        use proptest::prelude::*;
        proptest::collection::vec(
            prop_oneof![3 => Just(0xFFu8), 1 => Just(0x7F), 1 => Just(0x80), 1 => Just(0x90), 4 => any::<u8>()],
            0..24,
        )
    }

    /// Bytes in which 0xFF is rare, so that runs of eight without it,
    /// which a refill takes at once, are common.
    fn plain_bytes() -> impl proptest::strategy::Strategy<Value = Vec<u8>> {
        use proptest::prelude::*;
        proptest::collection::vec(
            prop_oneof![1 => Just(0xFFu8), 1 => Just(0x80), 30 => any::<u8>()],
            0..40,
        )
    }

    /// Bytes mostly zero, with some 0xFF and others among them.
    fn zero_bytes() -> impl proptest::strategy::Strategy<Value = Vec<u8>> {
        use proptest::prelude::*;
        proptest::collection::vec(
            prop_oneof![8 => Just(0u8), 1 => Just(0xFF), 2 => any::<u8>()],
            0..40,
        )
    }

    /// Reads `ops` from `data` with both readers, as
    /// [`the_reader_reads_as_one_bit_after_another_did`] asks.
    fn same_reads(data: &[u8], ops: &[Op]) -> Result<(), proptest::test_runner::TestCaseError> {
        let (mut got, mut want) = (Bits::new(data), Reference::new(data));
        for &op in ops {
            let (g, w) = match op {
                Op::Bit => (got.bit(), want.bit()),
                Op::Bits(n) => (got.bits(n), want.bits(n)),
                Op::Passes => (got.passes(), want.passes()),
                Op::Length(n) => (got.length(n), want.length(n)),
                Op::Align => (got.align().map(|()| 0), want.align().map(|()| 0)),
            };
            proptest::prop_assert_eq!(g, w, "{:?} of {:02X?}", op, data);
            if g.is_err() {
                break;
            }
            proptest::prop_assert_eq!(
                got.consumed(),
                want.consumed(),
                "after {:?} of {:02X?}",
                op,
                data
            );
        }
        Ok(())
    }

    proptest::proptest! {
        /// The buffered reader gives what the reader a bit at a time gave,
        /// read for read: each value, each failure and which, and the
        /// bytes consumed after every read that succeeds, among bytes
        /// heavy in 0xFF and in what may follow it.
        #[test]
        fn the_reader_reads_as_one_bit_after_another_did(data in header_bytes(), ops in ops()) {
            same_reads(&data, &ops)?;
        }

        /// And so it does where most bytes are taken eight at a time.
        #[test]
        fn bytes_taken_eight_at_a_time_read_as_one_bit_after_another(data in plain_bytes(), ops in ops()) {
            same_reads(&data, &ops)?;
        }

        /// And among bytes mostly zero, where a length field of more than
        /// 32 bits often holds a length.
        #[test]
        fn long_lengths_read_as_one_bit_after_another(data in zero_bytes(), ops in ops()) {
            same_reads(&data, &ops)?;
        }
    }
}
