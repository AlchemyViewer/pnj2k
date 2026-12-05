//! The order of a tile's packets (T.800 B.12): the five progression
//! orders, and the volumes progression order changes (POC) mark out.
//!
//! B.12.1.3 to B.12.1.5 write the position-driven orders as loops over
//! every position of the reference grid where some precinct may start,
//! and their NOTE says the loops are only one way to express the order.
//! Those positions number width times height where two components'
//! precincts are thin in opposite directions, however few precincts there
//! are. The walk here instead merges each component and resolution's
//! precincts, which start in raster order, by the position each starts
//! at, so that its steps follow the precincts.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::{ControlFlow, Range};

use crate::codestream::{Component, Poc, Progression, Rect};
use crate::tile::{Tile, TileComp};

/// Whether a progression a tile's packets follow is RPCL or PCRL over a
/// component whose samples are not a power of two apart on either axis
/// (XRsiz, YRsiz), which T.800 B.12.1.3 ("must") and B.12.1.4 ("shall")
/// do not allow. The progressions are `order` over every component where
/// `pocs` gives no volume, and otherwise the order of each of the first
/// `max_volumes` volumes, those a walk takes, over the components it
/// covers: a POC sets the coding style's order aside (A.6.6).
pub(crate) fn position_order_off_powers_of_two(
    components: &[Component],
    order: Progression,
    pocs: &[Poc],
    max_volumes: usize,
) -> bool {
    let position = |order| matches!(order, Progression::Rpcl | Progression::Pcrl);
    let off = |c: &Component| !c.dx.is_power_of_two() || !c.dy.is_power_of_two();
    if pocs.is_empty() {
        return position(order) && components.iter().any(off);
    }
    pocs.iter().take(max_volumes).any(|v| {
        let end = usize::from(v.comp_end).min(components.len());
        position(v.progression)
            && components
                .get(usize::from(v.comp_start)..end)
                .is_some_and(|covered| covered.iter().any(off))
    })
}

/// A packet: one layer of one precinct of one resolution of one component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Packet {
    pub(crate) layer: u16,
    pub(crate) res: u8,
    pub(crate) comp: u16,
    /// The precinct's index in [`Tile::precincts`].
    pub(crate) index: u32,
    /// The index (TPsot) of the tile-part whose header describes the
    /// progression that gives it ([`Poc::part`]): 0 for the coding
    /// style's and the main header's.
    pub(crate) part: u8,
}

/// One progression: layers below `layers`, resolutions and components in
/// their ranges, in one order, which the header of tile-part `part`
/// describes.
#[derive(Clone, Copy, Debug)]
struct Volume {
    layers: u16,
    res: (u8, u8),
    comps: (u16, u16),
    order: Progression,
    part: u8,
}

/// Where the precincts of one resolution start along one axis of the
/// reference grid (T.800 B.12.1.3): precinct `k` on `(k + base) * step`,
/// but precinct 0 on the tile's edge where the resolution does not begin
/// on a precinct boundary.
#[derive(Clone, Copy, Debug)]
struct Axis {
    edge: u64,
    base: u64,
    step: u64,
    unaligned: bool,
}

impl Axis {
    /// The axis of a resolution that begins at `tr0` on its own grid, `level`
    /// levels below its component's full resolution, its component's
    /// samples `d` apart and its precincts 2^`pp` wide, in a tile whose
    /// edge is at `edge`.
    fn new(edge: u64, d: u64, level: u32, tr0: u32, pp: u8) -> Self {
        Self {
            edge,
            base: u64::from(tr0 >> pp),
            step: shl(d, u32::from(pp) + level),
            unaligned: tr0 & ((1 << pp) - 1) != 0,
        }
    }

    /// Where precinct `k` starts.
    fn start(&self, k: u32) -> u64 {
        if k == 0 && self.unaligned {
            self.edge
        } else {
            (u64::from(k) + self.base).saturating_mul(self.step)
        }
    }
}

/// One resolution's precincts in a position-driven walk: where they start,
/// and the next to merge.
#[derive(Clone, Copy, Debug)]
struct Cursor {
    comp: u16,
    res: u8,
    /// The resolution's index in [`Tile::resolutions`].
    ri: u32,
    /// Its first precinct in [`Tile::precincts`], and its precincts across
    /// and down.
    first: u32,
    pw: u32,
    ph: u32,
    /// The next precinct to merge, by column and row.
    px: u32,
    py: u32,
    x: Axis,
    y: Axis,
}

/// Working memory for the walk, kept between reads.
#[derive(Debug, Default)]
pub(crate) struct Walk {
    /// For each resolution in [`Tile::resolutions`], a layer count every
    /// one of its precincts' walks has reached: `u16::MAX` for one with no
    /// precincts.
    low: Vec<u16>,
    /// Every resolution with precincts whose walks have not all reached
    /// the tile's layers: its level, its component and its index in
    /// [`Tile::resolutions`], by level and then component.
    live: Vec<(u8, u16, u32)>,
    /// Those a volume walks, by level and then component, or by component
    /// and then level where the volume takes each component in turn.
    pairs: Vec<(u8, u16, u32)>,
    cursors: Vec<Cursor>,
    /// The cursors by where their next precinct starts: row, column, the
    /// order's tie between components and resolutions, and the cursor.
    heap: BinaryHeap<Reverse<(u64, u64, u32, u32)>>,
}

impl Walk {
    pub(crate) fn held_bytes(&self) -> u64 {
        use crate::limits::held;
        held(&self.low)
            + held(&self.live)
            + held(&self.pairs)
            + held(&self.cursors)
            + (self.heap.capacity() * size_of::<Reverse<(u64, u64, u32, u32)>>()) as u64
    }

    /// The bytes a walk over a tile of `resolutions` resolutions keeps:
    /// for each, a layer count, a place in either list, and the cursor and
    /// heap entry a position-driven volume gives it.
    pub(crate) fn bytes_for(resolutions: u64) -> u64 {
        let each = size_of::<u16>()
            + size_of::<(u8, u16, u32)>()
            + size_of::<(u8, u16, u32)>()
            + size_of::<Cursor>()
            + size_of::<Reverse<(u64, u64, u32, u32)>>();
        resolutions.saturating_mul(each as u64)
    }

    /// Readies [`pairs`](Self::pairs) for a volume of components `comps`,
    /// levels `res` and `layers` layers: the resolutions among them with
    /// precincts whose walks have not all reached its layers, so that a
    /// volume takes no step for a resolution with no packet to give. Each
    /// level's are found among [`live`](Self::live) by search, so that a
    /// volume takes none for a resolution or a component outside its own
    /// either.
    fn select(&mut self, comps: Range<u16>, res: Range<u8>, layers: u16) {
        self.pairs.clear();
        self.pairs.reserve_exact(self.live.len());
        let mut from = 0;
        for r in res {
            #[cfg(test)]
            SCANNED.with(|s| s.set(s.get() + 1));
            let first = (r, comps.start);
            // Searched for only where the next lies before it: a volume of
            // every component finds each level's first where the level
            // before ended.
            let ahead = &self.live[from..];
            if ahead.first().is_some_and(|&(lr, c, _)| (lr, c) < first) {
                from += ahead.partition_point(|&(lr, c, _)| (lr, c) < first);
            }
            if from == self.live.len() {
                break;
            }
            for &(lr, c, ri) in &self.live[from..] {
                if lr != r || c >= comps.end {
                    break;
                }
                #[cfg(test)]
                SCANNED.with(|s| s.set(s.get() + 1));
                if self.low[ri as usize] < layers {
                    self.pairs.push((r, c, ri));
                }
                from += 1;
            }
        }
    }

    /// One past the last of the [`pairs`](Self::pairs) from `from` on that
    /// `same` holds of, as it holds of the first.
    fn run(&self, from: usize, same: impl Fn(&(u8, u16, u32)) -> bool) -> usize {
        from + self.pairs[from..].partition_point(same)
    }
}

/// Walks a tile's packets in order, each once: a packet the tile's
/// precincts record as visited is passed over, so that a walk begun again
/// carries on where the last stopped.
pub(crate) struct Order<'s> {
    tile: Rect,
    layers: u16,
    progression: Progression,
    /// The progression volumes the POC segments give, and how many of them
    /// the walk takes.
    pocs: &'s [Poc],
    max_volumes: usize,
    walk: &'s mut Walk,
}

impl<'s> Order<'s> {
    /// The walk of a tile of area `tile`, `layers` layers and progression
    /// order `order`, through the first `max_volumes` of the volumes `pocs`
    /// gives. Every volume costs a step for each component and resolution
    /// it covers even when its packets have all been read, so the walk
    /// takes no more than that many.
    pub(crate) fn new(
        tile: Rect,
        layers: u16,
        order: Progression,
        pocs: &'s [Poc],
        max_volumes: usize,
        walk: &'s mut Walk,
    ) -> Self {
        Self {
            tile,
            layers,
            progression: order,
            pocs,
            max_volumes,
            walk,
        }
    }

    /// Progression volume `i` of a tile of `n` components and at most
    /// `max_res` resolutions: the tile's one where it has no POC.
    fn volume(&self, i: usize, n: u16, max_res: u8) -> Option<Volume> {
        if self.pocs.is_empty() {
            return (i == 0).then_some(Volume {
                layers: self.layers,
                res: (0, max_res),
                comps: (0, n),
                order: self.progression,
                part: 0,
            });
        }
        let p = self.pocs.get(i).filter(|_| i < self.max_volumes);
        p.map(|p| Volume {
            layers: p.layer_end.min(self.layers),
            res: (p.res_start, p.res_end.min(max_res)),
            comps: (p.comp_start, p.comp_end.min(n)),
            order: p.progression,
            part: p.part,
        })
    }

    /// Calls `f` with each packet in order, stopping where it breaks.
    pub(crate) fn visit(
        &mut self,
        t: &mut Tile,
        mut f: impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        self.walk.low.clear();
        self.walk.low.reserve_exact(t.resolutions.len());
        self.walk.low.extend(t.resolutions.iter().map(|r| {
            let least = t.res_precincts(r).iter().map(|p| p.visited).min();
            least.unwrap_or(u16::MAX)
        }));
        // By level and then component: each level's are counted, and then
        // put where the levels below end.
        let layers = self.layers;
        let Walk { low, live, .. } = &mut *self.walk;
        // A tile-component that samples none of the tile has no precincts
        // at any resolution, its full one among them.
        let sampled = |tc: &&TileComp| {
            let full = t.resolutions[(tc.res + u32::from(tc.levels)) as usize];
            full.pw > 0 && full.ph > 0
        };
        let open = |low: &[u16], ri: u32| low[ri as usize] < layers;
        // A tile-component has at most 32 levels (T.800 Table A.15), as
        // the parse and the encoder's parameters hold it to: zeroing a
        // count for every level a byte could name takes longer than the
        // counting.
        let mut ends = [0u32; 33];
        for tc in t.comps.iter().filter(sampled) {
            for r in 0..=tc.levels {
                ends[usize::from(r)] += u32::from(open(low, tc.res + u32::from(r)));
            }
        }
        // Only the levels some component has are counted, and summed.
        let counted = t.comps.iter().map(|tc| usize::from(tc.levels) + 1).max();
        let mut total = 0;
        for end in &mut ends[..counted.unwrap_or(0)] {
            (*end, total) = (total, total + *end);
        }
        live.clear();
        live.reserve_exact(t.resolutions.len());
        live.resize(total as usize, (0, 0, 0));
        for (c, tc) in t.comps.iter().enumerate().filter(|(_, tc)| sampled(tc)) {
            for r in 0..=tc.levels {
                let ri = tc.res + u32::from(r);
                if open(low, ri) {
                    let at = &mut ends[usize::from(r)];
                    live[*at as usize] = (r, c as u16, ri);
                    *at += 1;
                }
            }
        }
        // No volume has a packet to give.
        if live.is_empty() {
            return ControlFlow::Continue(());
        }
        let max_res = t.comps.iter().map(|c| c.levels + 1).max().unwrap_or(0);
        let n = t.comps.len() as u16;
        // Every volume's layers start at 0, and `emit` passes over the
        // packets earlier volumes gave: no packet repeats (T.800 B.12.2).
        let mut i = 0;
        while let Some(v) = self.volume(i, n, max_res) {
            i += 1;
            if v.res.0 >= v.res.1 || v.comps.0 >= v.comps.1 || v.layers == 0 {
                continue;
            }
            // Selected once for the volume, whose levels or components
            // are then taken in turn as runs of it: the walk of one changes
            // nothing of what another has left.
            self.walk
                .select(v.comps.0..v.comps.1, v.res.0..v.res.1, v.layers);
            let all = 0..self.walk.pairs.len();
            match v.order {
                Progression::Lrcp => self.layered(t, v, all, &mut f)?,
                Progression::Rlcp => {
                    let mut from = 0;
                    while from < all.end {
                        let r = self.walk.pairs[from].0;
                        let to = self.walk.run(from, |p| p.0 == r);
                        self.layered(t, v, from..to, &mut f)?;
                        from = to;
                    }
                }
                Progression::Rpcl => {
                    let mut from = 0;
                    while from < all.end {
                        let r = self.walk.pairs[from].0;
                        let to = self.walk.run(from, |p| p.0 == r);
                        self.merge(t, v, from..to, |c, _| c.into(), &mut f)?;
                        from = to;
                    }
                }
                Progression::Pcrl => {
                    let tie = |c: u16, r: u8| u32::from(c) << 8 | u32::from(r);
                    self.merge(t, v, all, tie, &mut f)?;
                }
                Progression::Cprl => {
                    self.walk.pairs.sort_unstable_by_key(|&(r, c, _)| (c, r));
                    let mut from = 0;
                    while from < all.end {
                        let c = self.walk.pairs[from].1;
                        let to = self.walk.run(from, |p| p.1 == c);
                        self.merge(t, v, from..to, |_, r| r.into(), &mut f)?;
                        from = to;
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// Walks layers, then the resolutions of the run `run` of the volume's
    /// [`pairs`](Walk::pairs), by level and then component, then precincts
    /// in raster order. This is LRCP (T.800 B.12.1.1); RLCP (B.12.1.2)
    /// calls it once per resolution from an outer loop. Skips layers that
    /// every precinct has already visited.
    fn layered(
        &mut self,
        t: &mut Tile,
        v: Volume,
        run: Range<usize>,
        f: &mut impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let Walk { low, pairs, .. } = &mut *self.walk;
        let pairs = &mut pairs[run];
        // Those of the run still to walk, kept at its front.
        let mut left = pairs.len();
        let mut l = 0;
        while l < v.layers && left > 0 {
            let mut next = u16::MAX;
            for &(r, c, ri) in &pairs[..left] {
                #[cfg(test)]
                STEPS.with(|s| s.set(s.get() + 1));
                let low = &mut low[ri as usize];
                if *low <= l {
                    let rr = t.resolutions[ri as usize];
                    let mut least = u16::MAX;
                    for index in rr.precincts..rr.precincts + rr.pw * rr.ph {
                        let p = Packet {
                            layer: l,
                            res: r,
                            comp: c,
                            index,
                            part: v.part,
                        };
                        emit(t, p, f)?;
                        least = least.min(t.precincts[index as usize].visited);
                    }
                    *low = least;
                }
                next = next.min(*low);
            }
            // A resolution whose precincts have all reached the volume's
            // layers takes no more steps.
            let mut kept = 0;
            for i in 0..left {
                if low[pairs[i].2 as usize] < v.layers {
                    pairs[kept] = pairs[i];
                    kept += 1;
                }
            }
            left = kept;
            l = (l + 1).max(next);
        }
        ControlFlow::Continue(())
    }

    /// The position-driven walk of B.12.1.3 to B.12.1.5 over the
    /// resolutions of the run `run` of the volume's [`pairs`](Walk::pairs):
    /// precincts by the row, then the column, they start at on the
    /// reference grid, `tie` ordering the components and resolutions of
    /// precincts that start together, and each precinct's layers in turn.
    fn merge(
        &mut self,
        t: &mut Tile,
        v: Volume,
        run: Range<usize>,
        tie: impl Fn(u16, u8) -> u32,
        f: &mut impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let Walk {
            low,
            pairs,
            cursors,
            heap,
            ..
        } = &mut *self.walk;
        let pairs = &pairs[run];
        cursors.clear();
        heap.clear();
        // Exactly, as `bytes_for` counts them.
        cursors.reserve_exact(pairs.len());
        heap.reserve_exact(pairs.len());
        let (tx0, ty0) = (u64::from(self.tile.x0), u64::from(self.tile.y0));
        // Keep only the next precinct of each component-resolution in the
        // heap. Advancing its cursor preserves raster order without scanning
        // reference-grid points.
        for &(r, c, ri) in pairs {
            let tc = t.comps[usize::from(c)];
            let rr = t.resolutions[ri as usize];
            let level = u32::from(tc.levels - r);
            let cursor = Cursor {
                comp: c,
                res: r,
                ri,
                first: rr.precincts,
                pw: rr.pw,
                ph: rr.ph,
                px: 0,
                py: 0,
                x: Axis::new(tx0, tc.dx.into(), level, rr.rect.x0, rr.ppx),
                y: Axis::new(ty0, tc.dy.into(), level, rr.rect.y0, rr.ppy),
            };
            let key = (cursor.y.start(0), cursor.x.start(0), tie(c, r));
            heap.push(Reverse((key.0, key.1, key.2, cursors.len() as u32)));
            cursors.push(cursor);
        }
        while let Some(Reverse((_, _, tie, k))) = heap.pop() {
            #[cfg(test)]
            STEPS.with(|s| s.set(s.get() + 1));
            let cur = &mut cursors[k as usize];
            let index = cur.first + cur.py * cur.pw + cur.px;
            for layer in t.precincts[index as usize].visited..v.layers {
                let p = Packet {
                    layer,
                    res: cur.res,
                    comp: cur.comp,
                    index,
                    part: v.part,
                };
                emit(t, p, f)?;
            }
            cur.px += 1;
            if cur.px == cur.pw {
                cur.px = 0;
                cur.py += 1;
            }
            if cur.py < cur.ph {
                heap.push(Reverse((cur.y.start(cur.py), cur.x.start(cur.px), tie, k)));
            }
        }
        // All selected precincts reached this layer count. A callback that
        // stops early returns above, before these shared lower bounds
        // advance.
        for cur in cursors.iter() {
            let low = &mut low[cur.ri as usize];
            *low = (*low).max(v.layers);
        }
        ControlFlow::Continue(())
    }
}

/// Passes packet `p` to `f` if it is its precinct's next layer, marking it
/// visited; passes over it otherwise.
fn emit(
    t: &mut Tile,
    p: Packet,
    f: &mut impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let seen = &mut t.precincts[p.index as usize].visited;
    if *seen != p.layer {
        return ControlFlow::Continue(());
    }
    *seen += 1;
    f(t, p)
}

/// `v << s`, saturating rather than wrapping.
fn shl(v: u64, s: u32) -> u64 {
    if v == 0 {
        0
    } else if s >= 64 || v.leading_zeros() < s {
        u64::MAX
    } else {
        v << s
    }
}

#[cfg(test)]
thread_local! {
    /// Steps the position-driven walk has taken on this thread.
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Levels and resolutions the volumes' selections have looked at on
    /// this thread.
    static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tile::{Precinct, Res, component_rect, precinct_counts, rect_at_level};
    use crate::{Codestream, Mode};
    use proptest::prelude::*;
    use std::cell::Cell;

    fn segment(b: &mut Vec<u8>, code: u16, body: &[u8]) {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    }

    /// A `side` x `side` image in `order`: component 0 subsampled 128 x 1
    /// with precincts 2^15 wide and one row high, component 1 subsampled
    /// 1 x 128 with precincts one column wide and 2^15 high.
    fn thin_precincts(side: u32, order: u8) -> Vec<u8> {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = vec![0, 0];
        for v in [side, side, 0, 0, side, side, 0, 0] {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&[0, 2, 7, 128, 1, 7, 1, 128]);
        segment(&mut b, 0xFF51, &siz);
        segment(&mut b, 0xFF52, &[1, order, 0, 1, 0, 0, 4, 4, 0, 1, 0xFF]);
        segment(&mut b, 0xFF53, &[0, 1, 0, 4, 4, 0, 1, 0x0F]);
        segment(&mut b, 0xFF53, &[1, 1, 0, 4, 4, 0, 1, 0xF0]);
        segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    }

    /// The position-driven orders take steps in proportion to the
    /// precincts, not to the reference grid's positions where some
    /// component's precincts could start: two components whose precincts
    /// are thin in opposite directions start them on every position.
    #[test]
    fn position_walks_take_steps_per_precinct() {
        for order in 2..=4 {
            let data = thin_precincts(256, order);
            let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
            let (p, rect) = (cs.tile_params(0), cs.siz.tile_rect(0));
            let mut tile = Tile::default();
            tile.layout(&cs, rect, p).unwrap();
            assert_eq!(tile.precincts.len(), 512);
            let mut walk = Walk::default();
            let mut order = Order::new(
                rect,
                p.layers,
                p.progression,
                &p.pocs,
                usize::MAX,
                &mut walk,
            );
            STEPS.with(|s| s.set(0));
            let mut packets = 0;
            let walked = order.visit(&mut tile, |_, _| {
                packets += 1;
                ControlFlow::Continue(())
            });
            assert!(walked.is_continue());
            assert_eq!(packets, 512);
            let steps = STEPS.with(std::cell::Cell::get);
            assert!(steps <= 2 * 512, "{steps} steps");
            // The limit counts what the walk holds, cursors and heap too.
            let budget = Walk::bytes_for(tile.resolutions.len() as u64);
            assert!(
                walk.held_bytes() <= budget,
                "{} > {budget}",
                walk.held_bytes()
            );
        }
    }

    /// The layer-driven orders take no step per layer where no resolution
    /// has a precinct, as for components that sample none of the tile.
    #[test]
    fn layer_walks_pass_over_resolutions_with_no_precincts() {
        let empty = (3, 3, 2, vec![(0, 0), (1, 1), (1, 1)]);
        for order in [Progression::Lrcp, Progression::Rlcp] {
            let g = Geometry {
                rect: Rect {
                    x0: 1,
                    y0: 1,
                    x1: 2,
                    y1: 2,
                },
                comps: vec![empty.clone(); 16],
                layers: u16::MAX,
                order,
                pocs: vec![],
            };
            let mut t = tile_of(&g);
            assert!(t.precincts.is_empty());
            let mut walk = Walk::default();
            STEPS.with(|s| s.set(0));
            let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, usize::MAX, &mut walk);
            assert!(
                order
                    .visit(&mut t, |_, _| ControlFlow::Break(()))
                    .is_continue()
            );
            let steps = STEPS.with(std::cell::Cell::get);
            assert!(steps <= 3 * 16, "{steps} steps");
        }
    }

    /// Nor do they take one where other resolutions still have packets: a
    /// layer costs a step for each resolution with packets in it alone.
    #[test]
    fn layer_walks_step_only_through_resolutions_with_precincts() {
        let empty = (3, 3, 2, vec![(0, 0), (1, 1), (1, 1)]);
        let mut comps = vec![(1, 1, 0, vec![(15, 15)])];
        comps.extend(std::iter::repeat_n(empty, 4096));
        for order in [Progression::Lrcp, Progression::Rlcp] {
            let g = Geometry {
                rect: Rect {
                    x0: 1,
                    y0: 1,
                    x1: 2,
                    y1: 2,
                },
                comps: comps.clone(),
                layers: 1000,
                order,
                pocs: vec![],
            };
            let mut t = tile_of(&g);
            assert_eq!(t.precincts.len(), 1);
            let mut walk = Walk::default();
            STEPS.with(|s| s.set(0));
            let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, usize::MAX, &mut walk);
            let mut packets = 0;
            let walked = order.visit(&mut t, |_, _| {
                packets += 1;
                ControlFlow::Continue(())
            });
            assert!(walked.is_continue());
            assert_eq!(packets, 1000);
            let steps = STEPS.with(std::cell::Cell::get);
            assert!(steps <= 1000, "{steps} steps");
        }
    }

    /// A component's subsampling, levels, and precinct exponents per
    /// resolution.
    type Comp = (u32, u32, u8, Vec<(u8, u8)>);

    /// A progression volume whose packets earlier volumes have all reached
    /// takes no step per layer or precinct.
    #[test]
    fn repeated_volumes_take_a_step_each() {
        let all = Poc {
            res_start: 0,
            comp_start: 0,
            layer_end: 1000,
            res_end: 33,
            comp_end: 1,
            progression: Progression::Lrcp,
            part: 0,
        };
        let g = Geometry {
            rect: Rect {
                x0: 0,
                y0: 0,
                x1: 8,
                y1: 8,
            },
            comps: vec![(1, 1, 0, vec![(15, 15)])],
            layers: 1000,
            order: Progression::Lrcp,
            pocs: vec![all; 200],
        };
        let mut t = tile_of(&g);
        let mut walk = Walk::default();
        STEPS.with(|s| s.set(0));
        let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, usize::MAX, &mut walk);
        let mut packets = 0;
        let walked = order.visit(&mut t, |_, _| {
            packets += 1;
            ControlFlow::Continue(())
        });
        assert!(walked.is_continue());
        assert_eq!(packets, 1000);
        let steps = STEPS.with(std::cell::Cell::get);
        assert!(steps <= 1000 + 200, "{steps} steps");
    }

    /// The packets `g`'s tile gives, and the levels and resolutions its
    /// volumes' selections look at for them.
    fn scanned(g: &Geometry) -> (usize, usize) {
        let mut t = tile_of(g);
        let mut walk = Walk::default();
        let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, usize::MAX, &mut walk);
        SCANNED.with(|s| s.set(0));
        let mut packets = 0;
        let walked = order.visit(&mut t, |_, _| {
            packets += 1;
            ControlFlow::Continue(())
        });
        assert!(walked.is_continue());
        (packets, SCANNED.with(std::cell::Cell::get))
    }

    /// A volume looks at the resolutions it covers once each, in every
    /// order: those that take each level or each component in turn do not
    /// look through the rest for each.
    #[test]
    fn a_volume_looks_at_each_resolution_it_covers_once() {
        let (comps, levels, repeats) = (64, 5u8, 50);
        let precincts = vec![(15, 15); usize::from(levels) + 1];
        let resolutions = comps * (usize::from(levels) + 1);
        for order in [
            Progression::Lrcp,
            Progression::Rlcp,
            Progression::Rpcl,
            Progression::Pcrl,
            Progression::Cprl,
        ] {
            let g = Geometry {
                rect: Rect {
                    x0: 0,
                    y0: 0,
                    x1: 64,
                    y1: 64,
                },
                comps: vec![(1, 1, levels, precincts.clone()); comps],
                layers: 2,
                order,
                pocs: vec![volume((0, 33), (0, comps as u16), 1, order); repeats],
            };
            let (packets, looked) = scanned(&g);
            assert_eq!(packets, resolutions);
            let most = repeats * (resolutions + usize::from(levels) + 1);
            assert!(looked <= most, "{order:?}: {looked} > {most}");
        }
    }

    /// A volume of components or resolutions the tile has no packets in
    /// looks at none of the others'.
    #[test]
    fn a_volume_looks_at_no_resolution_outside_it() {
        let (comps, repeats) = (4096u16, 200);
        let mut all = vec![(1, 1, 5, vec![(15, 15); 6])];
        all.extend(std::iter::repeat_n(
            (1, 1, 0, vec![(15, 15)]),
            usize::from(comps) - 1,
        ));
        for order in [
            Progression::Lrcp,
            Progression::Rlcp,
            Progression::Rpcl,
            Progression::Pcrl,
            Progression::Cprl,
        ] {
            let g = Geometry {
                rect: Rect {
                    x0: 0,
                    y0: 0,
                    x1: 64,
                    y1: 64,
                },
                comps: all.clone(),
                layers: 1,
                order,
                // Levels only the first component has, in the others.
                pocs: vec![volume((1, 6), (1, comps), 1, order); repeats],
            };
            let (packets, looked) = scanned(&g);
            assert_eq!(packets, 0);
            assert!(looked <= repeats * 5, "{order:?}: {looked}");
        }
    }

    /// A tile none of whose components has a precinct takes no step for
    /// any volume.
    #[test]
    fn a_tile_with_no_precincts_takes_no_step_for_a_volume() {
        let empty = (3, 3, 2, vec![(0, 0), (1, 1), (1, 1)]);
        let g = Geometry {
            rect: Rect {
                x0: 1,
                y0: 1,
                x1: 2,
                y1: 2,
            },
            comps: vec![empty; 4096],
            layers: 1,
            order: Progression::Cprl,
            pocs: vec![volume((0, 33), (0, 4096), 1, Progression::Cprl); 200],
        };
        STEPS.with(|s| s.set(0));
        assert_eq!(scanned(&g), (0, 0));
        assert_eq!(STEPS.with(std::cell::Cell::get), 0);
    }

    /// A walk allowed none of its POC segments' volumes gives no packet,
    /// rather than those of the tile's own progression order.
    #[test]
    fn a_walk_allowed_no_volume_gives_no_packet() {
        let g = volumes(1, 0, vec![volume((0, 1), (0, 1), 2, Progression::Lrcp)]);
        let mut t = tile_of(&g);
        let mut walk = Walk::default();
        let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, 0, &mut walk);
        let walked = order.visit(&mut t, |_, _| ControlFlow::Break(()));
        assert!(walked.is_continue());
    }

    /// A tile's geometry, as far as the walk reads it.
    #[derive(Clone, Debug)]
    struct Geometry {
        rect: Rect,
        comps: Vec<Comp>,
        layers: u16,
        order: Progression,
        pocs: Vec<Poc>,
    }

    fn tile_of(g: &Geometry) -> Tile {
        let mut t = Tile::default();
        for (dx, dy, levels, pp) in &g.comps {
            let crect = component_rect(g.rect, *dx, *dy);
            t.comps.push(TileComp {
                levels: *levels,
                dx: *dx,
                dy: *dy,
                res: t.resolutions.len() as u32,
            });
            for r in 0..=*levels {
                let rect = rect_at_level(crect, u32::from(levels - r));
                let (ppx, ppy) = pp[usize::from(r)];
                let (pw, ph) = precinct_counts(rect, ppx, ppy);
                t.resolutions.push(Res {
                    rect,
                    ppx,
                    ppy,
                    pw,
                    ph,
                    precincts: t.precincts.len() as u32,
                    ..Res::default()
                });
                let n = t.precincts.len() + (pw * ph) as usize;
                t.precincts.resize(n, Precinct::default());
            }
        }
        t
    }

    /// The packets of `g`'s tile in the walk's order, each as its layer,
    /// component, resolution and precinct within that resolution.
    fn walked(g: &Geometry) -> Vec<(u16, u16, u8, u32)> {
        let mut t = tile_of(g);
        let mut walk = Walk::default();
        let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, usize::MAX, &mut walk);
        let mut got = Vec::new();
        let walked = order.visit(&mut t, |t, p| {
            let res = t.comp_resolutions(usize::from(p.comp))[usize::from(p.res)];
            got.push((p.layer, p.comp, p.res, p.index - res.precincts));
            ControlFlow::Continue(())
        });
        assert!(walked.is_continue());
        got
    }

    /// The tile at 17, 10 to 33, 18 of one component subsampled 2 by 3, of
    /// two levels and precincts 1, 2 and 4 wide and high from the lowest
    /// resolution up: precincts start every 8 across at every resolution,
    /// the lowest's first on 24 and the others' on the tile's edge, and
    /// all on row 12.
    fn offset_tile(order: Progression) -> Geometry {
        Geometry {
            rect: Rect {
                x0: 17,
                y0: 10,
                x1: 33,
                y1: 18,
            },
            comps: vec![(2, 3, 2, vec![(0, 0), (1, 1), (2, 2)])],
            layers: 1,
            order,
            pocs: vec![],
        }
    }

    /// Resolution and precinct of each packet of a one-layer,
    /// one-component walk.
    fn by_resolution(g: &Geometry) -> Vec<(u8, u32)> {
        walked(g).iter().map(|&(_, _, r, k)| (r, k)).collect()
    }

    /// T.800 B.12.1.4 and B.12.1.5 give a precinct where a position is a
    /// multiple of its stride, or is the tile's edge where its resolution
    /// does not begin on a precinct boundary: the lowest resolution's
    /// first precinct follows the first of both resolutions above it.
    #[test]
    fn positions_order_the_resolutions_of_an_offset_tile() {
        let expected = [
            (1, 0),
            (2, 0),
            (0, 0),
            (1, 1),
            (2, 1),
            (0, 1),
            (1, 2),
            (2, 2),
        ];
        assert_eq!(by_resolution(&offset_tile(Progression::Cprl)), expected);
        assert_eq!(by_resolution(&offset_tile(Progression::Pcrl)), expected);
    }

    /// T.800 B.12.1.3 takes each resolution's positions in turn.
    #[test]
    fn rpcl_takes_each_resolution_of_an_offset_tile_in_turn() {
        let expected = [
            (0, 0),
            (0, 1),
            (1, 0),
            (1, 1),
            (1, 2),
            (2, 0),
            (2, 1),
            (2, 2),
        ];
        assert_eq!(by_resolution(&offset_tile(Progression::Rpcl)), expected);
    }

    /// The same tile of two components of one level each: the first not
    /// subsampled, its precincts 4 by 4 and then 16 by 8; the second
    /// subsampled 2 by 2, its precincts 2 by 2 and then 4 by 2. Precincts
    /// start on rows 10 and 16, and on 12 too in the second component's
    /// higher resolution, and on columns 17, 24 and 32, but 17 and 32
    /// alone in the first component's higher resolution.
    fn two_components(order: Progression) -> Geometry {
        Geometry {
            rect: Rect {
                x0: 17,
                y0: 10,
                x1: 33,
                y1: 18,
            },
            comps: vec![
                (1, 1, 1, vec![(2, 2), (4, 3)]),
                (2, 2, 1, vec![(1, 1), (2, 1)]),
            ],
            layers: 1,
            order,
            pocs: vec![],
        }
    }

    /// Component, resolution and precinct of each packet of a one-layer
    /// walk.
    fn by_component(g: &Geometry) -> Vec<(u16, u8, u32)> {
        walked(g).iter().map(|&(_, c, r, k)| (c, r, k)).collect()
    }

    /// T.800 B.12.1.4: at each position, each component's resolutions.
    #[test]
    fn pcrl_interleaves_components_at_each_position() {
        let expected = [
            (0, 0, 0),
            (0, 1, 0),
            (1, 0, 0),
            (1, 1, 0),
            (0, 0, 1),
            (1, 0, 1),
            (1, 1, 1),
            (0, 0, 2),
            (0, 1, 1),
            (1, 0, 2),
            (1, 1, 2),
            (1, 1, 3),
            (1, 1, 4),
            (1, 1, 5),
            (0, 0, 3),
            (0, 1, 2),
            (1, 0, 3),
            (1, 1, 6),
            (0, 0, 4),
            (1, 0, 4),
            (1, 1, 7),
            (0, 0, 5),
            (0, 1, 3),
            (1, 0, 5),
            (1, 1, 8),
        ];
        assert_eq!(by_component(&two_components(Progression::Pcrl)), expected);
    }

    /// T.800 B.12.1.3: within a resolution, each position's components.
    #[test]
    fn rpcl_interleaves_components_within_a_resolution() {
        let expected = [
            (0, 0, 0),
            (1, 0, 0),
            (0, 0, 1),
            (1, 0, 1),
            (0, 0, 2),
            (1, 0, 2),
            (0, 0, 3),
            (1, 0, 3),
            (0, 0, 4),
            (1, 0, 4),
            (0, 0, 5),
            (1, 0, 5),
            (0, 1, 0),
            (1, 1, 0),
            (1, 1, 1),
            (0, 1, 1),
            (1, 1, 2),
            (1, 1, 3),
            (1, 1, 4),
            (1, 1, 5),
            (0, 1, 2),
            (1, 1, 6),
            (1, 1, 7),
            (0, 1, 3),
            (1, 1, 8),
        ];
        assert_eq!(by_component(&two_components(Progression::Rpcl)), expected);
    }

    /// T.800 B.12.1.5: each component's positions in turn.
    #[test]
    fn cprl_takes_each_component_in_turn() {
        let expected = [
            (0, 0, 0),
            (0, 1, 0),
            (0, 0, 1),
            (0, 0, 2),
            (0, 1, 1),
            (0, 0, 3),
            (0, 1, 2),
            (0, 0, 4),
            (0, 0, 5),
            (0, 1, 3),
            (1, 0, 0),
            (1, 1, 0),
            (1, 0, 1),
            (1, 1, 1),
            (1, 0, 2),
            (1, 1, 2),
            (1, 1, 3),
            (1, 1, 4),
            (1, 1, 5),
            (1, 0, 3),
            (1, 1, 6),
            (1, 0, 4),
            (1, 1, 7),
            (1, 0, 5),
            (1, 1, 8),
        ];
        assert_eq!(by_component(&two_components(Progression::Cprl)), expected);
    }

    fn volume(res: (u8, u8), comps: (u16, u16), layer_end: u16, progression: Progression) -> Poc {
        Poc {
            res_start: res.0,
            comp_start: comps.0,
            layer_end,
            res_end: res.1,
            comp_end: comps.1,
            progression,
            part: 0,
        }
    }

    /// An 8 by 8 tile of `comps` components of `levels` levels, one
    /// precinct to a resolution, in two layers and the volumes `pocs`.
    fn volumes(comps: usize, levels: u8, pocs: Vec<Poc>) -> Geometry {
        let precincts = vec![(15, 15); usize::from(levels) + 1];
        Geometry {
            rect: Rect {
                x0: 0,
                y0: 0,
                x1: 8,
                y1: 8,
            },
            comps: vec![(1, 1, levels, precincts); comps],
            layers: 2,
            order: Progression::Lrcp,
            pocs,
        }
    }

    /// T.800 B.12.2: a volume's layers start at 0, and it gives no packet
    /// an earlier volume gave. Both layers of the lowest resolution by
    /// resolution, then the rest by layer; and one layer by layer, then
    /// the rest by resolution.
    #[test]
    fn a_later_volume_gives_only_what_is_left() {
        let by_layer = |g: &Geometry| -> Vec<(u16, u8)> {
            walked(g).iter().map(|&(l, _, r, _)| (l, r)).collect()
        };
        let g = volumes(
            1,
            1,
            vec![
                volume((0, 1), (0, 1), 2, Progression::Rlcp),
                volume((0, 2), (0, 1), 2, Progression::Lrcp),
            ],
        );
        assert_eq!(by_layer(&g), [(0, 0), (1, 0), (0, 1), (1, 1)]);
        let g = volumes(
            1,
            1,
            vec![
                volume((0, 2), (0, 1), 1, Progression::Lrcp),
                volume((0, 2), (0, 1), 2, Progression::Rlcp),
            ],
        );
        assert_eq!(by_layer(&g), [(0, 0), (0, 1), (1, 0), (1, 1)]);
    }

    /// A volume's components run from CSpoc up to CEpoc (T.800 B-21): the
    /// second component's two layers, then the first layer of what is
    /// left, then the second.
    #[test]
    fn volumes_bound_their_components() {
        let g = volumes(
            2,
            0,
            vec![
                volume((0, 1), (1, 2), 2, Progression::Lrcp),
                volume((0, 1), (0, 2), 1, Progression::Lrcp),
                volume((0, 1), (0, 2), 2, Progression::Lrcp),
            ],
        );
        let got: Vec<(u16, u16)> = walked(&g).iter().map(|&(l, c, _, _)| (l, c)).collect();
        assert_eq!(got, [(0, 1), (1, 1), (0, 0), (1, 0)]);
    }

    /// An 8-bit CEpoc of 0 stands for 256 (T.800 Table A.32): its volume
    /// runs through the last component.
    #[test]
    fn a_cepoc_of_zero_ends_past_every_component() {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = vec![0, 0];
        for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&[0, 3, 7, 1, 1, 7, 1, 1, 7, 1, 1]);
        segment(&mut b, 0xFF51, &siz);
        segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 0, 4, 4, 0, 1]);
        segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
        segment(&mut b, 0xFF5F, &[0, 1, 0, 1, 1, 0, 0]);
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
        let (p, rect) = (cs.tile_params(0), cs.siz.tile_rect(0));
        assert_eq!(p.pocs.len(), 1);
        assert_eq!(p.pocs[0].comp_end, 256);
        let mut tile = Tile::default();
        tile.layout(&cs, rect, p).unwrap();
        let mut walk = Walk::default();
        let mut order = Order::new(
            rect,
            p.layers,
            p.progression,
            &p.pocs,
            usize::MAX,
            &mut walk,
        );
        let mut comps = Vec::new();
        let walked = order.visit(&mut tile, |_, p| {
            comps.push(p.comp);
            ControlFlow::Continue(())
        });
        assert!(walked.is_continue());
        assert_eq!(comps, [1, 2]);
    }

    fn progression() -> impl Strategy<Value = Progression> {
        proptest::sample::select(vec![
            Progression::Lrcp,
            Progression::Rlcp,
            Progression::Rpcl,
            Progression::Pcrl,
            Progression::Cprl,
        ])
    }

    fn geometry() -> impl Strategy<Value = Geometry> {
        let comp = (1u32..4, 1u32..4, 0u8..3).prop_flat_map(|(dx, dy, levels)| {
            let pp = (0..=levels)
                .map(|r| {
                    let least = u8::from(r > 0);
                    (least..4, least..4)
                })
                .collect::<Vec<_>>();
            (Just(dx), Just(dy), Just(levels), pp)
        });
        // A volume of each field drawn alone, often empty or past the
        // tile's resolutions or components.
        let loose = (0u8..4, 0u16..3, 0u16..5, 0u8..5, 0u16..4, progression()).prop_map(
            |(res_start, comp_start, layer_end, res_end, comp_end, progression)| Poc {
                res_start,
                comp_start,
                layer_end,
                res_end,
                comp_end,
                progression,
                part: 0,
            },
        );
        // Most volumes start at the first resolution or component, or
        // near it, run on for one or more, and give a layer or more: so
        // most walks give packets, and many of them from several volumes.
        let start = || prop_oneof![2 => Just(0u8), 1 => 1u8..3];
        let ordered = (start(), 1u8..4, start(), 1u16..4, 1u16..5, progression()).prop_map(
            |(res_start, res_more, comp_start, comp_more, layer_end, progression)| Poc {
                res_start,
                comp_start: u16::from(comp_start),
                layer_end,
                res_end: res_start + res_more,
                comp_end: u16::from(comp_start) + comp_more,
                progression,
                part: 0,
            },
        );
        let poc = prop_oneof![4 => ordered, 1 => loose];
        (
            (0u32..20, 0u32..20, 1u32..24, 1u32..24),
            proptest::collection::vec(comp, 1..4),
            1u16..4,
            progression(),
            proptest::collection::vec(poc, 0..5),
        )
            .prop_map(|((x0, y0, w, h), comps, layers, order, pocs)| Geometry {
                rect: Rect {
                    x0,
                    y0,
                    x1: x0 + w,
                    y1: y0 + h,
                },
                comps,
                layers,
                order,
                pocs,
            })
    }

    /// The order as B.12.1 writes it: the position-driven orders loop over
    /// every position of the reference grid where some precinct may start.
    /// Its volumes are B.12.2's, read from the POCs here: each from layer
    /// 0 to LYEpoc - 1, resolution RSpoc to REpoc - 1 and component CSpoc
    /// to CEpoc - 1, of those the tile has; or, without a POC, the coding
    /// style's over the whole tile. A resolution a component lacks is
    /// passed over by the loops below.
    fn literal(g: &Geometry, t: &mut Tile, mut f: impl FnMut(Packet)) {
        let rect = g.rect;
        let n = t.comps.len() as u16;
        let most = t.comps.iter().map(|c| c.levels + 1).max().unwrap_or(0);
        let whole = Poc {
            res_start: 0,
            comp_start: 0,
            layer_end: g.layers,
            res_end: most,
            comp_end: n,
            progression: g.order,
            part: 0,
        };
        let volumes = if g.pocs.is_empty() {
            std::slice::from_ref(&whole)
        } else {
            g.pocs.as_slice()
        };
        for v in volumes {
            let layers = v.layer_end.min(g.layers);
            let comps = v.comp_start..v.comp_end.min(n);
            let res = v.res_start..v.res_end.min(most);
            let mut at = |t: &mut Tile, x, y, c, r| literal_at(t, rect, x, y, c, r, layers, &mut f);
            match v.progression {
                Progression::Lrcp => {
                    for l in 0..layers {
                        for r in res.clone() {
                            for c in comps.clone() {
                                literal_precincts(t, l, r, c, &mut f);
                            }
                        }
                    }
                }
                Progression::Rlcp => {
                    for r in res {
                        for l in 0..layers {
                            for c in comps.clone() {
                                literal_precincts(t, l, r, c, &mut f);
                            }
                        }
                    }
                }
                Progression::Rpcl => {
                    for r in res {
                        let steps = steps_for(t, comps.clone(), r..r + 1);
                        for (x, y) in positions(rect, &steps) {
                            for c in comps.clone() {
                                at(t, x, y, c, r);
                            }
                        }
                    }
                }
                Progression::Pcrl => {
                    let steps = steps_for(t, comps.clone(), res.clone());
                    for (x, y) in positions(rect, &steps) {
                        for c in comps.clone() {
                            for r in res.clone() {
                                at(t, x, y, c, r);
                            }
                        }
                    }
                }
                Progression::Cprl => {
                    for c in comps {
                        let steps = steps_for(t, c..c + 1, res.clone());
                        for (x, y) in positions(rect, &steps) {
                            for r in res.clone() {
                                at(t, x, y, c, r);
                            }
                        }
                    }
                }
            }
        }
    }

    fn literal_emit(t: &mut Tile, p: Packet, f: &mut impl FnMut(Packet)) {
        let seen = &mut t.precincts[p.index as usize].visited;
        if *seen == p.layer {
            *seen += 1;
            f(p);
        }
    }

    fn literal_precincts(t: &mut Tile, layer: u16, res: u8, comp: u16, f: &mut impl FnMut(Packet)) {
        let Some(tc) = t.comps.get(usize::from(comp)).copied() else {
            return;
        };
        if res > tc.levels {
            return;
        }
        let r = t.resolutions[tc.res as usize + usize::from(res)];
        for k in 0..r.pw * r.ph {
            let index = r.precincts + k;
            literal_emit(
                t,
                Packet {
                    layer,
                    res,
                    comp,
                    index,
                    part: 0,
                },
                f,
            );
        }
    }

    /// The strides at which precincts of these components and resolutions
    /// start.
    fn steps_for(t: &Tile, comps: Range<u16>, res: Range<u8>) -> Vec<(u64, u64)> {
        let mut steps = Vec::new();
        for c in comps {
            let Some(comp) = t.comps.get(usize::from(c)) else {
                continue;
            };
            for r in res.clone().filter(|&r| r <= comp.levels) {
                let rr = &t.resolutions[comp.res as usize + usize::from(r)];
                if rr.pw == 0 || rr.ph == 0 {
                    continue;
                }
                let level = u32::from(comp.levels - r);
                let sx = shl(comp.dx.into(), u32::from(rr.ppx) + level);
                let sy = shl(comp.dy.into(), u32::from(rr.ppy) + level);
                steps.push((sx, sy));
            }
        }
        steps
    }

    /// Every position of the tile on a multiple of a stride, or on its
    /// edge, rows outermost.
    fn positions(rect: Rect, steps: &[(u64, u64)]) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        if steps.is_empty() {
            return out;
        }
        let next = |v: u64, pick: fn(&(u64, u64)) -> u64| {
            let after = steps
                .iter()
                .map(|s| (v / pick(s) + 1).saturating_mul(pick(s)));
            after.min().unwrap_or(u64::MAX)
        };
        let mut y = u64::from(rect.y0);
        while y < u64::from(rect.y1) {
            let mut x = u64::from(rect.x0);
            while x < u64::from(rect.x1) {
                out.push((x, y));
                x = next(x, |s| s.0);
            }
            y = next(y, |s| s.1);
        }
        out
    }

    /// The packets of the precinct of component `c` and resolution `r`
    /// that starts at `(x, y)`, if one does.
    #[expect(
        clippy::too_many_arguments,
        reason = "a packet's place, as the progression loops count it"
    )]
    fn literal_at(
        t: &mut Tile,
        tile: Rect,
        x: u64,
        y: u64,
        c: u16,
        r: u8,
        layers: u16,
        f: &mut impl FnMut(Packet),
    ) {
        let Some(comp) = t.comps.get(usize::from(c)).copied() else {
            return;
        };
        if r > comp.levels {
            return;
        }
        let rr = t.resolutions[comp.res as usize + usize::from(r)];
        if rr.pw == 0 || rr.ph == 0 || rr.rect.is_empty() {
            return;
        }
        let level = u32::from(comp.levels - r);
        let (trx0, try0) = (u64::from(rr.rect.x0), u64::from(rr.rect.y0));
        let (dx, dy) = (u64::from(comp.dx), u64::from(comp.dy));
        let starts = |v: u64, t0: u64, tr0: u64, d: u64, pp: u8| {
            let rp = u32::from(pp) + level;
            v.is_multiple_of(shl(d, rp)) || (v == t0 && !shl(tr0, level).is_multiple_of(shl(1, rp)))
        };
        let (tx0, ty0) = (u64::from(tile.x0), u64::from(tile.y0));
        if !starts(y, ty0, try0, dy, rr.ppy) || !starts(x, tx0, trx0, dx, rr.ppx) {
            return;
        }
        let px = (x.div_ceil(shl(dx, level)) >> rr.ppx) - (trx0 >> rr.ppx);
        let py = (y.div_ceil(shl(dy, level)) >> rr.ppy) - (try0 >> rr.ppy);
        if px >= u64::from(rr.pw) || py >= u64::from(rr.ph) {
            return;
        }
        let index = rr.precincts + (py * u64::from(rr.pw) + px) as u32;
        for layer in 0..layers {
            literal_emit(
                t,
                Packet {
                    layer,
                    res: r,
                    comp: c,
                    index,
                    part: 0,
                },
                f,
            );
        }
    }

    proptest! {
        /// Each precinct starts where B.12.1.3's test first holds for it,
        /// scanning the reference grid from the tile's edge.
        #[test]
        fn precincts_start_where_b12_finds_them(
            edge in 0u64..200,
            span in 1u64..200,
            d in 1u64..5,
            level in 0u32..4,
            pp in 0u8..4,
        ) {
            let c0 = edge.div_ceil(d);
            let tr0 = c0.div_ceil(1 << level);
            let tr1 = (edge + span).div_ceil(d).div_ceil(1 << level);
            prop_assume!(tr1 > tr0);
            let axis = Axis::new(edge, d, level, tr0 as u32, pp);
            let rp = u32::from(pp) + level;
            let mut found = Vec::new();
            for v in edge..edge + span {
                let starts = v.is_multiple_of(d << rp)
                    || (v == edge && !(tr0 << level).is_multiple_of(1 << rp));
                if starts {
                    let k = (v.div_ceil(d << level) >> pp) - (tr0 >> pp);
                    if found.len() as u64 == k {
                        found.push(v);
                    }
                }
            }
            for (k, &v) in found.iter().enumerate() {
                prop_assert_eq!(axis.start(k as u32), v, "precinct {}", k);
            }
        }

    }

    /// The walk gives the packets in the order B.12's loops do, also where
    /// it stops at packets it gives back and is begun again. Of the cases
    /// with POC volumes, two in three at the least give packets, and one in
    /// five gives them from two volumes or more, the later taking only what
    /// the earlier left.
    #[test]
    fn the_walk_keeps_the_order_b12_writes() {
        // Cases with POC volumes, those whose walk gives a packet, and those
        // two of whose volumes each give one.
        let (with_pocs, giving, from_several) = (Cell::new(0u32), Cell::new(0u32), Cell::new(0u32));
        proptest!(ProptestConfig::with_cases(512), |(
            g in geometry(),
            stops in proptest::collection::btree_set(0usize..60, 0..4),
        )| {
            let mut want = Vec::new();
            literal(&g, &mut tile_of(&g), |p| want.push(p));
            if !g.pocs.is_empty() {
                // The packets the first k volumes give, for each k.
                let given = |k: usize| {
                    let first = Geometry {
                        pocs: g.pocs[..k].to_vec(),
                        ..g.clone()
                    };
                    let mut n = 0;
                    if k > 0 {
                        literal(&first, &mut tile_of(&first), |_| n += 1);
                    }
                    n
                };
                let counts: Vec<usize> = (0..=g.pocs.len()).map(given).collect();
                let volumes = counts.windows(2).filter(|w| w[1] > w[0]).count();
                with_pocs.set(with_pocs.get() + 1);
                giving.set(giving.get() + u32::from(!want.is_empty()));
                from_several.set(from_several.get() + u32::from(volumes >= 2));
            }
            let mut t = tile_of(&g);
            let mut walk = Walk::default();
            let mut got = Vec::new();
            let mut stops: Vec<usize> = stops.into_iter().collect();
            loop {
                let stop = stops.first().copied();
                let mut order = Order::new(g.rect, g.layers, g.order, &g.pocs, usize::MAX, &mut walk);
                let walked = order.visit(&mut t, |t, p| {
                    if Some(got.len()) == stop {
                        t.precincts[p.index as usize].visited -= 1;
                        return ControlFlow::Break(());
                    }
                    got.push(p);
                    ControlFlow::Continue(())
                });
                if walked.is_continue() {
                    break;
                }
                stops.remove(0);
            }
            prop_assert_eq!(got, want);
        });
        let (pocs, walked, several) = (with_pocs.get(), giving.get(), from_several.get());
        assert!(
            walked * 3 >= pocs * 2 && several * 5 >= pocs,
            "of {pocs} cases with POC volumes, {walked} give packets and {several} \
             give them from two volumes or more"
        );
    }
}
