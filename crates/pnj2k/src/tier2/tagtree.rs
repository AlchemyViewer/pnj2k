//! Tag trees (T.800 B.10.2): the code-block inclusion and zero bit-plane
//! values of a precinct's subband, coded as a quadtree of minima.

use super::bits::{Bits, Cut};

/// A tag tree over a grid of leaves, decoded a threshold at a time.
#[derive(Clone, Debug, Default)]
pub(crate) struct TagTree {
    /// Width and height of each level, leaves first.
    dims: Vec<(u32, u32)>,
    /// Where each level's nodes start in `nodes`.
    starts: Vec<usize>,
    /// Each node's value (`u32::MAX` while unknown) and the lower bound
    /// decoding has proved for it.
    nodes: Vec<(u32, u32)>,
}

impl TagTree {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let mut dims = Vec::new();
        let mut starts = Vec::new();
        let mut count = 0usize;
        let (mut w, mut h) = (width.max(1), height.max(1));
        loop {
            dims.push((w, h));
            starts.push(count);
            count += w as usize * h as usize;
            if w == 1 && h == 1 {
                break;
            }
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        Self {
            dims,
            starts,
            nodes: vec![(u32::MAX, 0); count],
        }
    }

    /// Decodes whether leaf `(x, y)`'s value is below `threshold`, reading
    /// as many bits as that takes, and gives the answer.
    pub(crate) fn decode(
        &mut self,
        bits: &mut Bits<'_>,
        x: u32,
        y: u32,
        threshold: u32,
    ) -> Result<bool, Cut> {
        let mut low = 0;
        let mut leaf = 0;
        for level in (0..self.dims.len()).rev() {
            let (w, _) = self.dims[level];
            let (nx, ny) = (x >> level, y >> level);
            let index = self.starts[level] + (ny * w + nx) as usize;
            let node = &mut self.nodes[index];
            if low > node.1 {
                node.1 = low;
            } else {
                low = node.1;
            }
            while low < threshold && low < node.0 {
                if bits.bit()? == 1 {
                    node.0 = low;
                } else {
                    low += 1;
                }
            }
            node.1 = low;
            leaf = index;
        }
        Ok(self.nodes[leaf].0 < threshold)
    }

    /// The decoded value of leaf `(x, y)`, where decoding has found it.
    #[cfg(test)]
    pub(crate) fn value(&self, x: u32, y: u32) -> Option<u32> {
        let (w, _) = self.dims[0];
        let v = self.nodes[(y * w + x) as usize].0;
        (v != u32::MAX).then_some(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::strategy::Strategy;

    /// Encodes a tag tree's values as T.800 B.10.2 does, for thresholds
    /// rising to `max` at each leaf in raster order: the inverse of
    /// decoding.
    fn encode(values: &[u32], width: u32, height: u32, max: u32) -> Vec<u8> {
        // Build the minima pyramid.
        let mut levels = vec![(width, height, values.to_vec())];
        while levels.last().is_some_and(|l| l.0 > 1 || l.1 > 1) {
            let (w, h, ref v) = *levels.last().unwrap();
            let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
            let mut n = vec![u32::MAX; (nw * nh) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y / 2) * nw + x / 2) as usize;
                    n[i] = n[i].min(v[(y * w + x) as usize]);
                }
            }
            levels.push((nw, nh, n));
        }
        let mut known: Vec<Vec<u32>> = levels.iter().map(|l| vec![0; l.2.len()]).collect();
        let mut done: Vec<Vec<bool>> = levels.iter().map(|l| vec![false; l.2.len()]).collect();
        let mut out = Vec::new();
        let mut put = |b: u8| out.push(b);
        for t in 1..=max {
            for y in 0..height {
                for x in 0..width {
                    let mut low = 0;
                    for lv in (0..levels.len()).rev() {
                        let (w, _, ref v) = levels[lv];
                        let i = ((y >> lv) * w + (x >> lv)) as usize;
                        low = low.max(known[lv][i]);
                        while low < t && !done[lv][i] {
                            if v[i] == low {
                                put(1);
                                done[lv][i] = true;
                            } else {
                                put(0);
                                low += 1;
                            }
                        }
                        known[lv][i] = low;
                    }
                }
            }
        }
        out
    }

    fn pack(bits: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut cur = 0u8;
        let mut n = 0;
        let mut cap = 8;
        for &b in bits {
            cur = cur << 1 | b;
            n += 1;
            if n == cap {
                bytes.push(cur);
                cap = if cur == 0xFF { 7 } else { 8 };
                cur = 0;
                n = 0;
            }
        }
        if n > 0 {
            bytes.push(cur << (cap - n));
        }
        bytes
    }

    proptest::proptest! {
        #[test]
        fn decodes_what_encoding_wrote(
            (w, h, values) in (1u32..6, 1u32..6).prop_flat_map(|(w, h)| {
                (proptest::strategy::Just(w), proptest::strategy::Just(h),
                 proptest::collection::vec(0u32..5, (w * h) as usize))
            })
        ) {
            let max = 6;
            let bytes = pack(&encode(&values, w, h, max));
            let mut bits = Bits::new(&bytes);
            let mut tree = TagTree::new(w, h);
            for t in 1..=max {
                for y in 0..h {
                    for x in 0..w {
                        let below = tree.decode(&mut bits, x, y, t).unwrap();
                        proptest::prop_assert_eq!(below, values[(y * w + x) as usize] < t);
                    }
                }
            }
            for y in 0..h {
                for x in 0..w {
                    proptest::prop_assert_eq!(tree.value(x, y), Some(values[(y * w + x) as usize]));
                }
            }
        }
    }

    #[test]
    fn a_cut_stream_fails() {
        let mut tree = TagTree::new(2, 2);
        let mut bits = Bits::new(&[]);
        assert!(tree.decode(&mut bits, 0, 0, 1).is_err());
    }
}
