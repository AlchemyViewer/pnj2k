//! Tier-2 encoding (T.800 B.9 to B.10): packet headers, written bit by bit
//! with a zero bit stuffed after each 0xFF byte, and the tag trees that
//! code each code-block's first layer and zero bit-planes.
//!
//! The rate allocation writes a layer's packets many times over while it
//! searches for the layer's threshold, so the state that packets change
//! (the trees, each code-block's length indicator) is a value the search
//! copies and throws away.

/// A tag tree value no layer reaches: a code-block not yet included.
pub(crate) const UNKNOWN: u32 = u32::MAX / 2;

/// A tag tree node: its value, the lower bound sent for it, and whether its
/// value has been sent.
#[derive(Clone, Copy, Debug)]
struct Node {
    value: u32,
    low: u32,
    known: bool,
}

/// One tag tree (B.10.2) over a precinct band's code-blocks.
#[derive(Clone, Debug, Default)]
pub(crate) struct TagTree {
    /// Each level's width and where its nodes start, leaves first.
    levels: Vec<(u32, u32)>,
    nodes: Vec<Node>,
}

impl TagTree {
    /// A tree over `width` by `height` leaves, every value `value`.
    pub(crate) fn new(width: u32, height: u32, value: u32) -> Self {
        let mut levels = Vec::new();
        let (mut w, mut h) = (width.max(1), height.max(1));
        let mut count = 0;
        loop {
            levels.push((w, count));
            count += w * h;
            if w == 1 && h == 1 {
                break;
            }
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        let node = Node {
            value,
            low: 0,
            known: false,
        };
        Self {
            levels,
            nodes: vec![node; count as usize],
        }
    }

    /// Lowers leaf `(x, y)` to `value` and every node above it with it,
    /// each node's value being its children's least.
    pub(crate) fn lower(&mut self, x: u32, y: u32, value: u32) {
        for (level, &(w, start)) in self.levels.iter().enumerate() {
            let i = (start + (y >> level) * w + (x >> level)) as usize;
            let n = &mut self.nodes[i].value;
            *n = (*n).min(value);
        }
    }

    /// Codes whether leaf `(x, y)`'s value is below `threshold`, and as
    /// much of the path to it as that takes, as the decoder reads it.
    pub(crate) fn encode(&mut self, bits: &mut BitWriter, x: u32, y: u32, threshold: u32) {
        let mut low = 0;
        for (level, &(w, start)) in self.levels.iter().enumerate().rev() {
            let i = (start + (y >> level) * w + (x >> level)) as usize;
            let node = &mut self.nodes[i];
            if low > node.low {
                node.low = low;
            } else {
                low = node.low;
            }
            while low < threshold && !node.known {
                if node.value == low {
                    bits.put(1);
                    node.known = true;
                } else {
                    bits.put(0);
                    low += 1;
                }
            }
            node.low = low;
        }
    }
}

/// Packet header bits, most significant first, with a zero bit stuffed
/// after every 0xFF byte (B.10.1).
#[derive(Debug, Default)]
pub(crate) struct BitWriter {
    pub(crate) out: Vec<u8>,
    cur: u32,
    n: u32,
    cap: u32,
}

impl BitWriter {
    pub(crate) fn clear(&mut self) {
        self.out.clear();
        self.cur = 0;
        self.n = 0;
        self.cap = 8;
    }

    #[inline]
    pub(crate) fn put(&mut self, bit: u32) {
        self.cur = self.cur << 1 | bit;
        self.n += 1;
        if self.n == self.cap {
            self.out.push(self.cur as u8);
            self.cap = if self.cur == 0xFF { 7 } else { 8 };
            self.cur = 0;
            self.n = 0;
        }
    }

    /// `n` bits of `v`, most significant first.
    pub(crate) fn bits(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.put(v >> i & 1);
        }
    }

    /// The number of coding passes (Table B.4).
    pub(crate) fn passes(&mut self, n: u32) {
        match n {
            1 => self.put(0),
            2 => self.bits(0b10, 2),
            3..=5 => self.bits(0b1100 | (n - 3), 4),
            6..=36 => self.bits(0b1_1110_0000 | (n - 6), 9),
            _ => self.bits((0b1_1111_1111 << 7) | (n - 37), 16),
        }
    }

    /// Ends the header on a byte boundary, the last byte padded with zero
    /// bits; after a final 0xFF, the byte its stuffed bit begins.
    pub(crate) fn finish(&mut self) {
        if self.n > 0 {
            self.out.push((self.cur << (self.cap - self.n)) as u8);
        } else if self.out.last() == Some(&0xFF) {
            self.out.push(0);
        }
        self.cur = 0;
        self.n = 0;
        self.cap = 8;
    }
}

/// The bits a length takes.
pub(crate) fn bit_len(v: u32) -> u32 {
    32 - v.leading_zeros()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tier2::{Bits, TagTrees};
    use proptest::prelude::*;

    proptest! {
        /// What the encoder writes, the decoder's tag trees read back, at
        /// every threshold and leaf in turn, values found as they become
        /// known.
        #[test]
        fn tag_trees_decode_as_written(
            (w, h, values) in (1u32..7, 1u32..7).prop_flat_map(|(w, h)| {
                (Just(w), Just(h), proptest::collection::vec(0u32..6, (w * h) as usize))
            }),
        ) {
            let mut tree = TagTree::new(w, h, UNKNOWN);
            for y in 0..h {
                for x in 0..w {
                    tree.lower(x, y, values[(y * w + x) as usize]);
                }
            }
            let mut bits = BitWriter::default();
            bits.clear();
            for t in 1..=7 {
                for y in 0..h {
                    for x in 0..w {
                        tree.encode(&mut bits, x, y, t);
                    }
                }
            }
            bits.finish();
            let mut reader = Bits::new(&bits.out);
            let mut trees = TagTrees::default();
            let id = trees.add(w, h);
            for t in 1..=7 {
                for y in 0..h {
                    for x in 0..w {
                        let below = trees.decode(id, &mut reader, x, y, t, &mut |_, _| {}).unwrap();
                        prop_assert_eq!(below, values[(y * w + x) as usize] < t);
                    }
                }
            }
        }

        #[test]
        fn pass_counts_read_back(n in 1u32..=164, pad in 0u32..8) {
            let mut bits = BitWriter::default();
            bits.clear();
            bits.bits(0xFF >> (8 - pad), pad);
            bits.passes(n);
            bits.finish();
            let mut reader = Bits::new(&bits.out);
            reader.bits(pad).unwrap();
            prop_assert_eq!(reader.passes().unwrap(), n);
        }
    }

    #[test]
    fn a_header_ending_in_ff_takes_the_stuffed_byte() {
        let mut bits = BitWriter::default();
        bits.clear();
        bits.bits(0xFF, 8);
        bits.finish();
        assert_eq!(bits.out, [0xFF, 0x00]);
        let mut reader = Bits::new(&bits.out);
        reader.bits(8).unwrap();
        reader.align().unwrap();
        assert_eq!(reader.consumed(), 2);
    }
}
