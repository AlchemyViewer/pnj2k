//! Tag trees (T.800 B.10.2): the code-block inclusion and zero bit-plane
//! values of a precinct's subband, coded as a quadtree of minima.
//!
//! A tile's trees share one arena of nodes, so that laying a tile out again
//! reuses it.

use std::collections::TryReserveError;

use super::bits::{Bad, Bits};

/// A tag tree node: its value (`u32::MAX` while unknown) and the lower
/// bound decoding has proved for it.
pub(crate) type Node = (u32, u32);

/// Every tag tree of a tile.
#[derive(Clone, Debug, Default)]
pub(crate) struct TagTrees {
    /// Each tree's first level in `levels`, and its level count.
    trees: Vec<(u32, u32)>,
    /// Each level's width and where its nodes start in `nodes`, leaves
    /// first.
    levels: Vec<(u32, u32)>,
    nodes: Vec<Node>,
}

impl TagTrees {
    pub(crate) fn clear(&mut self) {
        self.trees.clear();
        self.levels.clear();
        self.nodes.clear();
    }

    /// Every tree as [`add`](Self::add) made it: each node's value unknown,
    /// with no bound proved.
    pub(crate) fn reset(&mut self) {
        self.nodes.fill((u32::MAX, 0));
    }

    /// The levels and nodes of a tree over `width` by `height` leaves, as
    /// [`add`](Self::add) makes it.
    pub(crate) fn size(width: u32, height: u32) -> (u64, u64) {
        let (mut w, mut h) = (u64::from(width.max(1)), u64::from(height.max(1)));
        let (mut levels, mut nodes) = (1, w * h);
        while w > 1 || h > 1 {
            w = w.div_ceil(2);
            h = h.div_ceil(2);
            levels += 1;
            nodes += w * h;
        }
        (levels, nodes)
    }

    /// Storage in bytes for `trees` trees with `levels` levels and `nodes`
    /// nodes in total.
    pub(crate) fn bytes_for(trees: u64, levels: u64, nodes: u64) -> u64 {
        let size = |n: u64, s: usize| n.saturating_mul(s as u64);
        size(trees, size_of::<(u32, u32)>())
            .saturating_add(size(levels, size_of::<(u32, u32)>()))
            .saturating_add(size(nodes, size_of::<Node>()))
    }

    /// The bytes the trees hold.
    pub(crate) fn bytes(&self) -> u64 {
        let size = |n: usize, s: usize| (n * s) as u64;
        size(self.trees.capacity(), size_of::<(u32, u32)>())
            + size(self.levels.capacity(), size_of::<(u32, u32)>())
            + size(self.nodes.capacity(), size_of::<Node>())
    }

    /// Extra storage for these total counts beyond the retained capacities.
    pub(crate) fn growth(&self, trees: u64, levels: u64, nodes: u64) -> u64 {
        Self::bytes_for(
            trees.saturating_sub(self.trees.capacity() as u64),
            levels.saturating_sub(self.levels.capacity() as u64),
            nodes.saturating_sub(self.nodes.capacity() as u64),
        )
    }

    /// Releases unused capacity while preserving every tree's state.
    pub(crate) fn shrink_to_fit(&mut self) {
        self.trees.shrink_to_fit();
        self.levels.shrink_to_fit();
        self.nodes.shrink_to_fit();
    }

    /// Makes room for `trees` more trees of `levels` levels and `nodes`
    /// nodes in all, or fails where the system refuses it.
    pub(crate) fn reserve(
        &mut self,
        trees: usize,
        levels: usize,
        nodes: usize,
    ) -> Result<(), TryReserveError> {
        self.trees.try_reserve_exact(trees)?;
        self.levels.try_reserve_exact(levels)?;
        self.nodes.try_reserve_exact(nodes)
    }

    /// Adds a tree over `width` by `height` leaves, giving its index; a
    /// zero width or height counts as one.
    pub(crate) fn add(&mut self, width: u32, height: u32) -> u32 {
        let first = self.levels.len() as u32;
        let (mut w, mut h) = (width.max(1), height.max(1));
        loop {
            self.levels.push((w, self.nodes.len() as u32));
            let count = w as usize * h as usize;
            self.nodes.resize(self.nodes.len() + count, (u32::MAX, 0));
            if w == 1 && h == 1 {
                break;
            }
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        let count = self.levels.len() as u32 - first;
        self.trees.push((first, count));
        self.trees.len() as u32 - 1
    }

    /// Decodes whether leaf `(x, y)` of tree `tree` is below `threshold`,
    /// reading as many bits as needed. For each changed node, `log`
    /// receives its index and previous state so the change can be undone.
    pub(crate) fn decode(
        &mut self,
        tree: u32,
        bits: &mut Bits<'_>,
        x: u32,
        y: u32,
        threshold: u32,
        log: &mut impl FnMut(u32, Node),
    ) -> Result<bool, Bad> {
        let (first, count) = self.trees[tree as usize];
        let mut low = 0;
        let mut leaf = 0;
        for level in (0..count).rev() {
            let (w, start) = self.levels[(first + level) as usize];
            let (nx, ny) = (x >> level, y >> level);
            let index = start + ny * w + nx;
            let node = &mut self.nodes[index as usize];
            let before = *node;
            // A parent stores the minimum of its children, so its lower bound
            // also constrains each child on this path.
            if low > node.1 {
                node.1 = low;
            } else {
                low = node.1;
            }
            let mut result = Ok(());
            while low < threshold && low < node.0 {
                match bits.bit() {
                    Ok(1) => node.0 = low,
                    Ok(_) => low += 1,
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
            // Log partial progress before propagating a read error. Resuming
            // the packet must undo these changes even if the node was cut
            // short.
            node.1 = low;
            if *node != before {
                log(index, before);
            }
            result?;
            leaf = index;
        }
        Ok(self.nodes[leaf as usize].0 < threshold)
    }

    /// How many trees there are: the index the next added takes.
    pub(crate) fn count(&self) -> u32 {
        self.trees.len() as u32
    }

    /// Adds a copy of each of the trees `trees`, in order, each as
    /// [`add`](Self::add) makes it: of the same widths, its nodes' values
    /// unknown with no bound proved. The trees are those added last, before
    /// any of them was decoded, and each tree's levels and nodes follow the
    /// last's, as [`add`](Self::add) lays them.
    pub(crate) fn copy(&mut self, trees: std::ops::Range<u32>) {
        if trees.is_empty() {
            return;
        }
        let (first, _) = self.trees[trees.start as usize];
        let (last, count) = self.trees[trees.end as usize - 1];
        let levels = first as usize..(last + count) as usize;
        // Every tree ends at its root, a level of one node.
        let nodes =
            self.levels[levels.start].1 as usize..self.levels[levels.end - 1].1 as usize + 1;
        let (to_level, to_node) = (self.levels.len(), self.nodes.len());
        let made = self.trees.len();
        self.trees
            .extend_from_within(trees.start as usize..trees.end as usize);
        for t in &mut self.trees[made..] {
            t.0 = t.0 - first + to_level as u32;
        }
        self.levels.extend_from_within(levels.clone());
        for l in &mut self.levels[to_level..] {
            l.1 = l.1 - nodes.start as u32 + to_node as u32;
        }
        self.nodes.resize(to_node + nodes.len(), (u32::MAX, 0));
    }

    /// Decodes whether leaf `(x, y)` of tree `tree` is below `threshold`, as
    /// [`decode`](Self::decode) does, or, where a node on its path is
    /// proved at or above it ([`proved_above`](Self::proved_above)), gives
    /// that node's level as `Err` and reads and changes nothing.
    ///
    /// A tree of one node, its leaf its root, as every precinct of one
    /// code-block in a subband has, is decoded where it is found.
    pub(crate) fn include(
        &mut self,
        tree: u32,
        bits: &mut Bits<'_>,
        x: u32,
        y: u32,
        threshold: u32,
        log: &mut impl FnMut(u32, Node),
    ) -> Result<Result<bool, u32>, Bad> {
        let (first, count) = self.trees[tree as usize];
        if count != 1 {
            if let Some(level) = self.proved_above(tree, x, y, threshold) {
                return Ok(Err(level));
            }
            return self.decode(tree, bits, x, y, threshold, log).map(Ok);
        }
        let (w, start) = self.levels[first as usize];
        let index = start + y * w + x;
        let node = &mut self.nodes[index as usize];
        let before = *node;
        // The root inherits no bound.
        let mut low = node.1;
        if low >= threshold {
            return Ok(Err(0));
        }
        let mut result = Ok(());
        while low < threshold && low < node.0 {
            match bits.bit() {
                Ok(1) => node.0 = low,
                Ok(_) => low += 1,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        node.1 = low;
        if *node != before {
            log(index, before);
        }
        result?;
        Ok(Ok(node.0 < threshold))
    }

    /// Finds a node on leaf `(x, y)`'s root-to-leaf path whose lower bound
    /// proves the leaf is not below `threshold`. Returns its level (0 for
    /// a leaf), or `None` if the stored state cannot prove this bound
    /// without reading bits.
    ///
    /// Every leaf under the returned node can be rejected without reading
    /// bits. A normal decode would also propagate this lower bound to its
    /// descendants; skipping that update is safe because each decode
    /// recomputes the inherited bound while descending the tree.
    pub(crate) fn proved_above(&self, tree: u32, x: u32, y: u32, threshold: u32) -> Option<u32> {
        let (first, count) = self.trees[tree as usize];
        for level in (0..count).rev() {
            let (w, start) = self.levels[(first + level) as usize];
            let node = self.nodes[(start + (y >> level) * w + (x >> level)) as usize];
            if node.1 >= threshold {
                return Some(level);
            }
            if node.0 == u32::MAX {
                // Not known: decoding reads its bits here.
                return None;
            }
        }
        None
    }

    /// Puts a node back as it was.
    pub(crate) fn restore(&mut self, index: u32, node: Node) {
        self.nodes[index as usize] = node;
    }

    /// The decoded value of leaf `(x, y)` of tree `tree`, where decoding
    /// has found it.
    pub(crate) fn value(&self, tree: u32, x: u32, y: u32) -> Option<u32> {
        let (first, _) = self.trees[tree as usize];
        let (w, start) = self.levels[first as usize];
        let v = self.nodes[(start + y * w + x) as usize].0;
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

    fn grid() -> impl Strategy<Value = (u32, u32, Vec<u32>)> {
        (1u32..6, 1u32..6).prop_flat_map(|(w, h)| {
            (
                proptest::strategy::Just(w),
                proptest::strategy::Just(h),
                proptest::collection::vec(0u32..5, (w * h) as usize),
            )
        })
    }

    proptest::proptest! {
        #[test]
        fn decodes_what_encoding_wrote((w, h, values) in grid()) {
            let max = 6;
            let bytes = pack(&encode(&values, w, h, max));
            let mut bits = Bits::new(&bytes);
            let mut trees = TagTrees::default();
            // A tree before it, so that this one does not start at zero.
            trees.add(3, 2);
            let tree = trees.add(w, h);
            for t in 1..=max {
                for y in 0..h {
                    for x in 0..w {
                        // Where a node over the leaf is proved at or above
                        // the threshold, decoding reads no bit and finds the
                        // leaf not below it.
                        if trees.proved_above(tree, x, y, t).is_some() {
                            let mut none = Bits::new(&[]);
                            let got = trees.clone().decode(tree, &mut none, x, y, t, &mut |_, _| {});
                            proptest::prop_assert_eq!(got, Ok(false));
                        }
                        let below = trees.decode(tree, &mut bits, x, y, t, &mut |_, _| {}).unwrap();
                        proptest::prop_assert_eq!(below, values[(y * w + x) as usize] < t);
                    }
                }
            }
            for y in 0..h {
                for x in 0..w {
                    proptest::prop_assert_eq!(trees.value(tree, x, y), Some(values[(y * w + x) as usize]));
                }
            }
        }

        /// Inclusion read at once gives what a search for a proved node and
        /// then a decode gave, leaf after leaf and threshold after
        /// threshold: the same answers, bits, changes and logs, and the
        /// same failure where the bits run out, of trees of one node too.
        #[test]
        fn include_is_proved_above_then_decode(
            (w, h, values) in proptest::prop_oneof![grid(), (1u32..2, 1u32..2, proptest::collection::vec(0u32..5, 1))],
            cut in 0usize..64,
        ) {
            let bytes = pack(&encode(&values, w, h, 6));
            let bytes = &bytes[..cut.min(bytes.len())];
            let mut trees = TagTrees::default();
            trees.add(3, 2);
            let tree = trees.add(w, h);
            let mut both = trees.clone();
            let (mut got_bits, mut want_bits) = (Bits::new(bytes), Bits::new(bytes));
            let (mut got_log, mut want_log) = (Vec::new(), Vec::new());
            'all: for t in 1..=6 {
                for y in 0..h {
                    for x in 0..w {
                        let got = trees.include(tree, &mut got_bits, x, y, t, &mut |i, n| got_log.push((i, n)));
                        let want = match both.proved_above(tree, x, y, t) {
                            Some(level) => Ok(Err(level)),
                            None => both
                                .decode(tree, &mut want_bits, x, y, t, &mut |i, n| want_log.push((i, n)))
                                .map(Ok),
                        };
                        proptest::prop_assert_eq!(got, want);
                        proptest::prop_assert_eq!(&trees.nodes, &both.nodes);
                        proptest::prop_assert_eq!(&got_log, &want_log);
                        proptest::prop_assert_eq!(got_bits.consumed(), want_bits.consumed());
                        if got.is_err() {
                            break 'all;
                        }
                    }
                }
            }
        }

        /// Putting back what a cut decode logged leaves the tree as it was.
        #[test]
        fn a_logged_decode_can_be_undone((w, h, values) in grid(), cut in 0usize..64) {
            let bytes = pack(&encode(&values, w, h, 6));
            let mut trees = TagTrees::default();
            let tree = trees.add(w, h);
            let before = trees.nodes.clone();
            let mut log = Vec::new();
            let mut bits = Bits::new(&bytes[..cut.min(bytes.len())]);
            'all: for t in 1..=6 {
                for y in 0..h {
                    for x in 0..w {
                        let mut note = |i, n| log.push((i, n));
                        if trees.decode(tree, &mut bits, x, y, t, &mut note).is_err() {
                            break 'all;
                        }
                    }
                }
            }
            for &(i, n) in log.iter().rev() {
                trees.restore(i, n);
            }
            proptest::prop_assert_eq!(trees.nodes, before);
        }
    }

    /// The tag tree the NOTE of T.800 B.10.2 codes, of 6 by 3 leaves: the
    /// bits 01111 give the first leaf as 1 under nodes of 1 at every
    /// level, 001 the second as 3, and 101 a node of 1 over the third and
    /// the third as 2. Each leaf's decoding reads its own bits and no more.
    #[test]
    fn the_note_of_b10_2_decodes() {
        // The NOTE's eleven bits, then 10101.
        let bytes = [0b0111_1001, 0b1011_0101];
        let mut bits = Bits::new(&bytes);
        let mut trees = TagTrees::default();
        let tree = trees.add(6, 3);
        let left = [
            (1, 0b001_1011_0101, 11),
            (3, 0b1011_0101, 8),
            (2, 0b1_0101, 5),
        ];
        for (x, (value, rest, n)) in left.into_iter().enumerate() {
            let x = x as u32;
            assert_eq!(
                trees.decode(tree, &mut bits, x, 0, 255, &mut |_, _| {}),
                Ok(true)
            );
            assert_eq!(trees.value(tree, x, 0), Some(value), "leaf {x}");
            assert_eq!(bits.clone().bits(n), Ok(rest), "after leaf {x}");
        }
        // The nodes above them: every level's first, and the next over
        // the third leaf.
        let level = |l: u32, x: u32| {
            let (first, count) = trees.trees[tree as usize];
            assert_eq!(count, 4);
            let (_, start) = trees.levels[(first + l) as usize];
            trees.nodes[(start + x) as usize].0
        };
        assert_eq!([level(3, 0), level(2, 0), level(1, 0)], [1, 1, 1]);
        assert_eq!(level(1, 1), 1);
    }

    #[test]
    fn a_cut_stream_fails() {
        let mut trees = TagTrees::default();
        let tree = trees.add(2, 2);
        let mut bits = Bits::new(&[]);
        trees
            .decode(tree, &mut bits, 0, 0, 1, &mut |_, _| {})
            .unwrap_err();
    }
}
