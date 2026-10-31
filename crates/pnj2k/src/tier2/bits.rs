//! Packet header bits (T.800 B.10.1): most significant bit first, with a
//! zero bit stuffed after every 0xFF byte.

/// The packet header ended before the bits it needed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cut;

/// Reads a packet header's bits from a byte slice.
#[derive(Clone, Debug)]
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    byte: u8,
    left: u8,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            byte: 0,
            left: 0,
        }
    }

    /// Bytes consumed so far.
    pub(crate) fn consumed(&self) -> usize {
        self.pos
    }

    pub(crate) fn bit(&mut self) -> Result<u32, Cut> {
        if self.left == 0 {
            let next = *self.data.get(self.pos).ok_or(Cut)?;
            self.left = if self.pos > 0 && self.data[self.pos - 1] == 0xFF {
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
    pub(crate) fn bits(&mut self, n: u32) -> Result<u32, Cut> {
        let mut v = 0u64;
        for _ in 0..n {
            v = v << 1 | u64::from(self.bit()?);
        }
        Ok(v as u32)
    }

    /// Ends the header on a byte boundary: after a final 0xFF, the stuffed
    /// byte that follows it belongs to the header too.
    pub(crate) fn align(&mut self) -> Result<(), Cut> {
        self.left = 0;
        if self.pos > 0 && self.data[self.pos - 1] == 0xFF {
            if self.pos >= self.data.len() {
                return Err(Cut);
            }
            self.pos += 1;
        }
        Ok(())
    }

    /// The number of coding passes a code-block contributes (T.800 Table
    /// B.4).
    pub(crate) fn passes(&mut self) -> Result<u32, Cut> {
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

    #[test]
    fn stuffing_skips_the_bit_after_ff() {
        let mut b = Bits::new(&[0xFF, 0x7F, 0x80]);
        assert_eq!(b.bits(8).unwrap(), 0xFF);
        // The next byte gives 7 bits, all ones.
        assert_eq!(b.bits(7).unwrap(), 0x7F);
        assert_eq!(b.bit().unwrap(), 1);
        assert_eq!(b.consumed(), 3);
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
        assert_eq!(b.align(), Err(Cut));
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
        assert_eq!(Bits::new(&[0xFF]).passes(), Err(Cut));
    }
}
