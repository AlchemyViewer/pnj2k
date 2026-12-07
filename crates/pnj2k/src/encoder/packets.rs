//! Tier-2 encoding (T.800 B.9 to B.10): packet headers, written bit by bit
//! with a zero bit stuffed after each 0xFF byte, and the tag trees that
//! code each code-block's first layer and zero bit-planes.
//!
//! The rate allocation writes a layer's packets many times over while it
//! searches for the layer's threshold, so the state that packets change
//! (the trees, each code-block's length indicator) is a value the search
//! copies and throws away: its trees are a [`Forest`], whose values are
//! one list to copy.

/// A tag tree value no layer reaches: a code-block not yet included.
pub(crate) const UNKNOWN: u32 = u32::MAX / 2;

/// A tag tree node: its value, the lower bound sent for it, and whether its
/// value has been sent.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Node {
    value: u32,
    low: u32,
    known: bool,
}

impl Node {
    /// A node of value `value`, nothing sent of it.
    fn new(value: u32) -> Self {
        Self {
            value,
            low: 0,
            known: false,
        }
    }

    /// Codes this node from the bound `low` its parent left it to
    /// `threshold`, as the decoder reads it (B.10.2): from the greater of
    /// that bound and its own, a 0 bit for each value below its own and a
    /// 1 at it, which makes it known, or 0 bits to the threshold where its
    /// value is not below that. Gives the bound it leaves its children.
    /// The 0 bits go at once, where they once went a bit at a time.
    #[inline]
    fn code(&mut self, bits: &mut BitWriter, low: u32, threshold: u32) -> u32 {
        let low = low.max(self.low);
        if low >= threshold || self.known {
            self.low = low;
            return low;
        }
        // Counting up from the bound never meets a value below it.
        if (low..threshold).contains(&self.value) {
            bits.zeros(self.value - low);
            bits.put(1);
            self.known = true;
            self.low = self.value;
        } else {
            bits.zeros(threshold - low);
            self.low = threshold;
        }
        self.low
    }
}

/// Each level's width and where its nodes start, leaves first, of a tree
/// over `width` by `height` leaves, onto `levels`; gives its nodes.
fn lay_levels(levels: &mut Vec<(u32, u32)>, width: u32, height: u32) -> u32 {
    let (mut w, mut h) = (width.max(1), height.max(1));
    let mut count = 0;
    loop {
        levels.push((w, count));
        count += w * h;
        if w == 1 && h == 1 {
            return count;
        }
        w = w.div_ceil(2);
        h = h.div_ceil(2);
    }
}

/// One tag tree (B.10.2) over a precinct band's code-blocks.
#[derive(Debug, Default)]
pub(crate) struct TagTree {
    /// Each level's width and where its nodes start, leaves first.
    levels: Vec<(u32, u32)>,
    nodes: Vec<Node>,
}

impl Clone for TagTree {
    fn clone(&self) -> Self {
        Self {
            levels: self.levels.clone(),
            nodes: self.nodes.clone(),
        }
    }

    /// Copies `source` into this tree's own buffers. The transcoder makes
    /// each precinct band's trees by copying a blank one into what they
    /// held before, which the derived form would allocate anew each time.
    fn clone_from(&mut self, source: &Self) {
        self.levels.clone_from(&source.levels);
        self.nodes.clone_from(&source.nodes);
    }
}

impl TagTree {
    /// A tree over `width` by `height` leaves, every value `value`.
    pub(crate) fn new(width: u32, height: u32, value: u32) -> Self {
        let mut tree = Self::default();
        tree.reset(width, height, value);
        tree
    }

    /// Makes this tree one over `width` by `height` leaves, every value
    /// `value`, in the buffers it has.
    pub(crate) fn reset(&mut self, width: u32, height: u32, value: u32) {
        self.levels.clear();
        let count = lay_levels(&mut self.levels, width, height);
        self.nodes.clear();
        self.nodes.resize(count as usize, Node::new(value));
    }

    /// The tree to code in.
    fn tree(&mut self) -> Tree<'_> {
        Tree {
            levels: &self.levels,
            nodes: &mut self.nodes,
        }
    }

    /// [`Tree::lower`].
    pub(crate) fn lower(&mut self, x: u32, y: u32, value: u32) {
        self.tree().lower(x, y, value);
    }

    /// [`Tree::encode`].
    pub(crate) fn encode(&mut self, bits: &mut BitWriter, x: u32, y: u32, threshold: u32) {
        self.tree().encode(bits, x, y, threshold);
    }

    /// [`Tree::encode_next`].
    #[cfg(test)]
    fn encode_next(
        &mut self,
        bits: &mut BitWriter,
        x: u32,
        y: u32,
        threshold: u32,
        path: &mut TreePath,
    ) {
        self.tree().encode_next(bits, x, y, threshold, path);
    }
}

/// Tag trees of many shapes, held one after another so that a set of them
/// is made again, and copied, in lists that last from encode to encode:
/// the shapes once, here, and each set of values for them as one list of
/// nodes ([`Nodes`]). The allocator keeps a set for what its packets have
/// sent and one for a trial, of an inclusion tree and a zero bit-plane
/// tree for each precinct band, which share their shapes.
#[derive(Debug, Default)]
pub(crate) struct Forest {
    /// Each tree's first level in `levels`, and its first node.
    trees: Vec<(usize, usize)>,
    /// Each tree's levels, as [`TagTree`]'s, their nodes counted from the
    /// tree's first.
    levels: Vec<(u32, u32)>,
    /// The nodes of every tree.
    nodes: usize,
}

/// The values of a [`Forest`]'s trees, every node of each in turn.
pub(crate) type Nodes = Vec<Node>;

impl Forest {
    /// No trees.
    pub(crate) fn clear(&mut self) {
        self.trees.clear();
        self.levels.clear();
        self.nodes = 0;
    }

    /// Adds a tree over `width` by `height` leaves, refusing where a list
    /// cannot grow.
    pub(crate) fn add(&mut self, width: u32, height: u32) -> Result<(), crate::Error> {
        self.trees.try_reserve(1)?;
        // A tree of 2^32 leaves a side has 33 levels.
        self.levels.try_reserve(33)?;
        self.trees.push((self.levels.len(), self.nodes));
        self.nodes += lay_levels(&mut self.levels, width, height) as usize;
        Ok(())
    }

    /// Makes `nodes` the values of every tree, each `value`, in the list's
    /// own storage.
    pub(crate) fn fill(&self, nodes: &mut Nodes, value: u32) -> Result<(), crate::Error> {
        nodes.clear();
        nodes.try_reserve_exact(self.nodes)?;
        nodes.resize(self.nodes, Node::new(value));
        Ok(())
    }

    /// Where tree `t` starts: its first level and its first node, or for
    /// the tree past the last, where one would.
    fn start(&self, t: usize) -> (usize, usize) {
        self.trees
            .get(t)
            .copied()
            .unwrap_or((self.levels.len(), self.nodes))
    }

    /// The nodes of trees `trees`, which follow one another.
    pub(crate) fn span(&self, trees: std::ops::Range<usize>) -> std::ops::Range<usize> {
        self.start(trees.start).1..self.start(trees.end).1
    }

    /// Tree `t`, its values in `nodes`.
    pub(crate) fn tree<'a>(&'a self, t: usize, nodes: &'a mut Nodes) -> Tree<'a> {
        let ((first, at), (end, to)) = (self.start(t), self.start(t + 1));
        Tree {
            levels: &self.levels[first..end],
            nodes: &mut nodes[at..to],
        }
    }
}

/// A tag tree's levels and values, wherever they are held.
pub(crate) struct Tree<'a> {
    /// Each level's width and where its nodes start, leaves first.
    levels: &'a [(u32, u32)],
    nodes: &'a mut [Node],
}

impl Tree<'_> {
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
            low = node.code(bits, low, threshold);
            // A node not known by the threshold has said all the path
            // below it says: its children's bounds reach the threshold as
            // they are passed through, each time from the root, and their
            // own bounds are only ever read on that way.
            if !node.known {
                return;
            }
        }
    }

    /// Codes leaf `(x, y)` as [`encode`](Self::encode) does, the next of
    /// leaves coded in turn at one `threshold` with nothing else done to
    /// the tree between them, `path` where the last left the path to it.
    ///
    /// Coding a node again leaves it as it was and codes nothing: its
    /// bound is where the last coding left it, which its parent's never
    /// passes, and it is known or the bound is at the threshold. So the
    /// path is taken up below the nodes this leaf shares with the last,
    /// and where the last stopped at one of those, so does this.
    pub(crate) fn encode_next(
        &mut self,
        bits: &mut BitWriter,
        x: u32,
        y: u32,
        threshold: u32,
        path: &mut TreePath,
    ) {
        let levels = self.levels.len();
        if levels > path.lows.len() {
            path.last = None;
            self.encode(bits, x, y, threshold);
            return;
        }
        // The levels from `level` up hold this leaf's nodes the last one
        // shared, and the bound the node at `level` left its children.
        let (mut level, mut low) = match path.last {
            Some((px, py)) => {
                let shared = (32 - ((x ^ px) | (y ^ py)).leading_zeros()) as usize;
                if path.stop > shared || shared == 0 {
                    return;
                }
                (shared, path.lows[shared])
            }
            None => (levels, 0),
        };
        path.last = Some((x, y));
        path.stop = 0;
        while level > 0 {
            level -= 1;
            let (w, start) = self.levels[level];
            let i = (start + (y >> level) * w + (x >> level)) as usize;
            let node = &mut self.nodes[i];
            low = node.code(bits, low, threshold);
            path.lows[level] = low;
            if !node.known {
                path.stop = level + 1;
                return;
            }
        }
    }
}

/// Where the last leaf a tree coded in turn left the path to it
/// ([`Tree::encode_next`]): the leaf, the bound each of its nodes left
/// its children, and one past the level it stopped at, 0 for none.
#[derive(Debug, Default)]
pub(crate) struct TreePath {
    last: Option<(u32, u32)>,
    lows: [u32; 32],
    stop: usize,
}

impl TreePath {
    /// Ready for a tree's first leaf.
    pub(crate) fn clear(&mut self) {
        self.last = None;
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

    /// `n` bits of `v`, most significant first: as [`put`](Self::put)
    /// puts them one by one, as many at once as the byte in hand takes.
    pub(crate) fn bits(&mut self, v: u32, mut n: u32) {
        while n > 0 {
            let k = (self.cap - self.n).min(n);
            n -= k;
            self.cur = self.cur << k | (v >> n) & ((1 << k) - 1);
            self.n += k;
            if self.n == self.cap {
                self.out.push(self.cur as u8);
                self.cap = if self.cur == 0xFF { 7 } else { 8 };
                self.cur = 0;
                self.n = 0;
            }
        }
    }

    /// `n` 0 bits, as [`put`](Self::put) puts them one by one.
    #[inline]
    pub(crate) fn zeros(&mut self, mut n: u32) {
        while n > 0 {
            let k = (self.cap - self.n).min(n);
            n -= k;
            self.cur <<= k;
            self.n += k;
            if self.n == self.cap {
                self.out.push(self.cur as u8);
                self.cap = if self.cur == 0xFF { 7 } else { 8 };
                self.cur = 0;
                self.n = 0;
            }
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

    /// [`TagTree::encode`] as it was written first, a bit at a time: the
    /// reference the trees' coding is held to.
    fn bit_by_bit(tree: &mut TagTree, bits: &mut BitWriter, x: u32, y: u32, threshold: u32) {
        let mut low = 0;
        for (level, &(w, start)) in tree.levels.iter().enumerate().rev() {
            let i = (start + (y >> level) * w + (x >> level)) as usize;
            let node = &mut tree.nodes[i];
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
            if !node.known {
                return;
            }
        }
    }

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

        /// Leaves coded in turn from where the last left the path are
        /// coded as from the root, whichever of them are coded, at each
        /// threshold of a run of them, with leaves lowered between.
        #[test]
        fn leaves_in_turn_code_as_from_the_root(
            (w, h, rounds) in (1u32..20, 1u32..12).prop_flat_map(|(w, h)| {
                let n = (w * h) as usize;
                let round = (
                    proptest::collection::vec(0u32..8, n),
                    proptest::collection::vec(any::<bool>(), n),
                    0u32..10,
                );
                (Just(w), Just(h), proptest::collection::vec(round, 1..5))
            }),
        ) {
            let (mut root, mut turn) = (TagTree::new(w, h, UNKNOWN), TagTree::new(w, h, UNKNOWN));
            let (mut a, mut b) = (BitWriter::default(), BitWriter::default());
            a.clear();
            b.clear();
            let mut path = TreePath::default();
            for (lowered, coded, threshold) in &rounds {
                for y in 0..h {
                    for x in 0..w {
                        let v = lowered[(y * w + x) as usize];
                        root.lower(x, y, v);
                        turn.lower(x, y, v);
                    }
                }
                path.clear();
                for y in 0..h {
                    for x in 0..w {
                        if coded[(y * w + x) as usize] {
                            root.encode(&mut a, x, y, *threshold);
                            turn.encode_next(&mut b, x, y, *threshold, &mut path);
                        }
                    }
                }
            }
            a.finish();
            b.finish();
            prop_assert_eq!(a.out, b.out);
        }

        /// Leaves coded with each node's bits at once, from the root and in
        /// turn, are coded as with a bit at a time: with leaves lowered
        /// between thresholds, below bounds already sent too, and at
        /// thresholds that rise, fall and stay.
        #[test]
        fn nodes_code_as_a_bit_at_a_time(
            (w, h, rounds) in (1u32..20, 1u32..12).prop_flat_map(|(w, h)| {
                let n = (w * h) as usize;
                let round = (
                    proptest::collection::vec(0u32..12, n),
                    proptest::collection::vec(any::<bool>(), n),
                    0u32..14,
                );
                (Just(w), Just(h), proptest::collection::vec(round, 1..6))
            }),
        ) {
            let mut trees = [
                TagTree::new(w, h, UNKNOWN),
                TagTree::new(w, h, UNKNOWN),
                TagTree::new(w, h, UNKNOWN),
            ];
            let mut out = [
                BitWriter::default(),
                BitWriter::default(),
                BitWriter::default(),
            ];
            for o in &mut out {
                o.clear();
            }
            let mut path = TreePath::default();
            for (lowered, coded, threshold) in &rounds {
                for tree in &mut trees {
                    for y in 0..h {
                        for x in 0..w {
                            tree.lower(x, y, lowered[(y * w + x) as usize]);
                        }
                    }
                }
                path.clear();
                for y in 0..h {
                    for x in 0..w {
                        if coded[(y * w + x) as usize] {
                            let [a, b, c] = &mut trees;
                            let [oa, ob, oc] = &mut out;
                            bit_by_bit(a, oa, x, y, *threshold);
                            b.encode(ob, x, y, *threshold);
                            c.encode_next(oc, x, y, *threshold, &mut path);
                        }
                    }
                }
            }
            for o in &mut out {
                o.finish();
            }
            prop_assert_eq!(&out[1].out, &out[0].out);
            prop_assert_eq!(&out[2].out, &out[0].out);
        }

        /// Trees of a forest, made again in the lists of another, code as
        /// trees of their own do, each in its own nodes; and the nodes of
        /// trees that follow one another are theirs alone.
        #[test]
        fn trees_of_a_forest_code_as_trees_alone(
            before in proptest::collection::vec((1u32..9, 1u32..9), 0..6),
            (shapes, rounds) in proptest::collection::vec((1u32..9, 1u32..9), 1..6)
                .prop_flat_map(|shapes| {
                    let leaves: u32 = shapes.iter().map(|&(w, h)| w * h).sum();
                    let round = (
                        proptest::collection::vec(0u32..6, leaves as usize),
                        proptest::collection::vec(any::<bool>(), leaves as usize),
                        0u32..8,
                    );
                    (Just(shapes), proptest::collection::vec(round, 1..4))
                }),
        ) {
            let mut forest = Forest::default();
            let mut nodes = Nodes::new();
            for &(w, h) in &before {
                forest.add(w, h).unwrap();
            }
            forest.fill(&mut nodes, 3).unwrap();
            forest.clear();
            for &(w, h) in &shapes {
                forest.add(w, h).unwrap();
            }
            forest.fill(&mut nodes, UNKNOWN).unwrap();
            let mut alone: Vec<TagTree> =
                shapes.iter().map(|&(w, h)| TagTree::new(w, h, UNKNOWN)).collect();
            let (mut a, mut b) = (BitWriter::default(), BitWriter::default());
            a.clear();
            b.clear();
            let mut path = TreePath::default();
            for (lowered, coded, threshold) in &rounds {
                // Every leaf lowered, then the leaves coded in turn.
                for pass in 0..2 {
                    let mut leaf = 0;
                    for (t, &(w, h)) in shapes.iter().enumerate() {
                        path.clear();
                        for y in 0..h {
                            for x in 0..w {
                                if pass == 0 {
                                    alone[t].lower(x, y, lowered[leaf]);
                                    forest.tree(t, &mut nodes).lower(x, y, lowered[leaf]);
                                } else if coded[leaf] {
                                    alone[t].encode(&mut a, x, y, *threshold);
                                    forest
                                        .tree(t, &mut nodes)
                                        .encode_next(&mut b, x, y, *threshold, &mut path);
                                }
                                leaf += 1;
                            }
                        }
                    }
                }
            }
            a.finish();
            b.finish();
            prop_assert_eq!(a.out, b.out);
            let mut at = 0;
            for (t, tree) in alone.iter().enumerate() {
                let span = forest.span(t..t + 1);
                prop_assert_eq!(span.start, at);
                prop_assert_eq!(span.len(), tree.nodes.len());
                for (x, y) in nodes[span.clone()].iter().zip(&tree.nodes) {
                    prop_assert_eq!((x.value, x.low, x.known), (y.value, y.low, y.known));
                }
                at = span.end;
            }
            prop_assert_eq!(forest.span(0..shapes.len()), 0..nodes.len());
        }

        /// A tree made again in the buffers of another is the tree made
        /// anew.
        #[test]
        fn a_tree_reset_is_a_tree_made(
            (w, h) in (1u32..40, 1u32..40),
            (w0, h0) in (1u32..40, 1u32..40),
            value in 0u32..9,
        ) {
            let mut tree = TagTree::new(w0, h0, 3);
            tree.lower(0, 0, 1);
            tree.reset(w, h, value);
            let made = TagTree::new(w, h, value);
            prop_assert_eq!(&tree.levels, &made.levels);
            prop_assert_eq!(tree.nodes.len(), made.nodes.len());
            for (a, b) in tree.nodes.iter().zip(&made.nodes) {
                prop_assert_eq!((a.value, a.low, a.known), (b.value, b.low, b.known));
            }
        }

        /// Bits put many at a time are the bits put one by one, and so are
        /// runs of 0 bits.
        #[test]
        fn bits_at_once_are_bits_one_by_one(
            runs in proptest::collection::vec((any::<u32>(), 0u32..=32, 0u32..80), 0..40),
        ) {
            let (mut at_once, mut one_by_one) = (BitWriter::default(), BitWriter::default());
            at_once.clear();
            one_by_one.clear();
            for &(v, n, zeros) in &runs {
                at_once.bits(v, n);
                at_once.zeros(zeros);
                for i in (0..n).rev() {
                    one_by_one.put(v >> i & 1);
                }
                for _ in 0..zeros {
                    one_by_one.put(0);
                }
            }
            at_once.finish();
            one_by_one.finish();
            prop_assert_eq!(at_once.out, one_by_one.out);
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

    proptest! {
        /// No header ends in 0xFF, and the byte after each 0xFF begins
        /// with the stuffed zero bit (T.800 B.10.1), whatever its bits.
        #[test]
        fn no_header_ends_in_ff(written in proptest::collection::vec(0u32..2, 0..80)) {
            let mut bits = BitWriter::default();
            bits.clear();
            for &bit in &written {
                bits.put(bit);
            }
            bits.finish();
            prop_assert_ne!(bits.out.last(), Some(&0xFF));
            for pair in bits.out.windows(2) {
                prop_assert!(pair[0] != 0xFF || pair[1] < 0x80, "{:02X?}", bits.out);
            }
            let mut reader = Bits::new(&bits.out);
            for &bit in &written {
                prop_assert_eq!(reader.bit(), Ok(bit));
            }
        }
    }

    /// A zero bit follows a 0xFF byte, so the byte after it holds seven
    /// bits (T.800 B.10.1).
    #[test]
    fn a_zero_bit_is_stuffed_after_ff() {
        let written = |runs: &[(u32, u32)]| {
            let mut bits = BitWriter::default();
            bits.clear();
            for &(v, n) in runs {
                bits.bits(v, n);
            }
            bits.finish();
            bits.out
        };
        assert_eq!(written(&[(0xFF, 8), (0b101, 3)]), [0xFF, 0b0101_0000]);
        assert_eq!(written(&[(0xFFFF, 16)]), [0xFF, 0x7F, 0x80]);
        assert_eq!(written(&[(0, 4), (0xFFF, 12)]), [0x0F, 0xFF, 0x00]);
        assert_eq!(written(&[(0, 4), (0xFFF, 12), (1, 1)]), [0x0F, 0xFF, 0x40]);
    }

    /// The codewords of T.800 Table B.4, each after a zero bit and before
    /// a one.
    #[test]
    fn pass_counts_are_written_as_table_b4() {
        let cases: [(u32, &[u8]); 9] = [
            (1, &[0b0010_0000]),
            (2, &[0b0101_0000]),
            (3, &[0b0110_0100]),
            (4, &[0b0110_1100]),
            (5, &[0b0111_0100]),
            (6, &[0b0111_1000, 0b0010_0000]),
            (36, &[0b0111_1111, 0b1010_0000]),
            (37, &[0b0111_1111, 0b1100_0000, 0b0100_0000]),
            (164, &[0b0111_1111, 0b1111_1111, 0b0110_0000]),
        ];
        for (n, bytes) in cases {
            let mut bits = BitWriter::default();
            bits.clear();
            bits.put(0);
            bits.passes(n);
            bits.put(1);
            bits.finish();
            assert_eq!(bits.out, bytes, "{n} passes");
        }
    }

    /// The tag tree the NOTE of T.800 B.10.2 codes, of 6 by 3 leaves: the
    /// first three leaves, 1, 3 and 2, under nodes of 1 at every level
    /// above them, take the bits 01111, 001 and 101. The other leaves are
    /// not the NOTE's, and keep those nodes at 1.
    #[test]
    fn a_tag_tree_is_written_as_the_note_of_b10_2() {
        let values = [[1, 3, 2, 3, 2, 3], [2, 2, 1, 4, 3, 2], [2, 2, 2, 2, 1, 2]];
        let mut tree = TagTree::new(6, 3, UNKNOWN);
        for (y, row) in values.iter().enumerate() {
            for (x, &v) in row.iter().enumerate() {
                tree.lower(x as u32, y as u32, v);
            }
        }
        // Each leaf's bits before a one.
        let coded: [&[u8]; 3] = [&[0b0111_1100], &[0b0011_0000], &[0b1011_0000]];
        for (x, bytes) in coded.into_iter().enumerate() {
            let mut bits = BitWriter::default();
            bits.clear();
            tree.encode(&mut bits, x as u32, 0, 8);
            bits.put(1);
            bits.finish();
            assert_eq!(bits.out, bytes, "leaf {x}");
        }
    }

    /// A tree copied into one that has held as many nodes is the copy, in
    /// the buffers it had: the transcoder makes each precinct band's trees
    /// so on every transcode.
    #[test]
    fn a_tree_copied_into_another_keeps_its_buffers() {
        let mut blank = TagTree::new(5, 3, UNKNOWN);
        blank.lower(4, 2, 2);
        let mut tree = TagTree::new(7, 4, 1);
        let (levels, nodes) = (tree.levels.as_ptr(), tree.nodes.as_ptr());
        tree.clone_from(&blank);
        assert_eq!(tree.levels.as_ptr(), levels);
        assert_eq!(tree.nodes.as_ptr(), nodes);
        assert_eq!(tree.levels, blank.levels);
        assert_eq!(tree.nodes.len(), blank.nodes.len());
        for (a, b) in tree.nodes.iter().zip(&blank.nodes) {
            assert_eq!((a.value, a.low, a.known), (b.value, b.low, b.known));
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
