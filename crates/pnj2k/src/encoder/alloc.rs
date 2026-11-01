//! Rate allocation: which coding passes each quality layer takes, and the
//! packets that carry them.
//!
//! Each code-block's passes are cut at the points of its hull. A layer
//! takes, from every block of every tile, the passes up to its last point
//! whose slope lies above the layer's threshold; thresholds never rise from
//! one layer to the next. The threshold of each layer in turn is searched
//! for so that the output up to the end of the layer's packets, the main
//! and tile-part headers and every packet header counted (the tag trees and
//! length codes run as they will be written, empty packets included),
//! lands within a tolerance below the layer's target. A layer that even
//! empty packets overshoot takes no passes.
//!
//! A layer's packets are sized precinct by precinct, in whatever order: a
//! packet's header depends only on the packets of its precinct's earlier
//! layers. They are written in the order the progression gives once every
//! layer is decided.

use super::packets::{BitWriter, TagTree, UNKNOWN, bit_len};
use super::params::EncodeParams;
use super::write::{self, Header};
use super::{Coded, Target, log_slope};
use crate::Error;
use crate::tier2::segment_end;
use std::ops::Range;

/// What the packets have told the decoder so far about one code-block.
#[derive(Clone, Copy, Debug)]
struct Sent {
    passes: u8,
    len: u32,
    lblock: u8,
}

impl Default for Sent {
    fn default() -> Self {
        Self {
            passes: 0,
            len: 0,
            lblock: 3,
        }
    }
}

/// Everything the packets change: each block's state and each precinct
/// band's trees.
#[derive(Clone, Debug, Default)]
struct State {
    sent: Vec<Sent>,
    inclusion: Vec<TagTree>,
    zero_planes: Vec<TagTree>,
}

impl State {
    fn copy_from(&mut self, other: &State) {
        self.sent.clone_from(&other.sent);
        self.inclusion.clone_from(&other.inclusion);
        self.zero_planes.clone_from(&other.zero_planes);
    }
}

/// What an allocation made.
#[derive(Debug, Default)]
pub(crate) struct Done {
    pub(crate) ends: Vec<u64>,
    pub(crate) thresholds: Vec<u16>,
    pub(crate) plt_bytes: u64,
    pub(crate) header_bytes: u64,
}

/// The allocator's working memory.
#[derive(Debug, Default)]
pub(crate) struct Allocator {
    committed: State,
    trial: State,
    bits: BitWriter,
    /// Every committed packet's bytes, and where each packet slot's lie:
    /// a slot per tile, layer and precinct.
    packets: Vec<u8>,
    slots: Vec<(usize, u32)>,
    /// Each tile's packet lengths in the order they are written.
    lens: Vec<u32>,
    /// The codeword bytes a packet's body takes from each block it holds.
    spans: Vec<(usize, usize)>,
    /// For blocks whose passes end codeword segments of their own, the
    /// passes and bytes of each codeword segment a contribution reaches
    /// into.
    pieces: Vec<(u32, u32)>,
    /// The hull points each block takes whatever the threshold: those the
    /// fill after each layer's search added.
    forced: Vec<u8>,
    candidates: Vec<(u16, u32)>,
    /// The tiles being allocated, and their first block and precinct band:
    /// block states and trees are kept for them alone.
    span: Range<usize>,
    block_base: usize,
    tree_base: usize,
}

/// The fraction of a layer's bytes above its headers that a search may
/// leave unused.
const TOLERANCE: f64 = 0.002;

impl Allocator {
    /// Allocates `coded`'s passes to layers of `targets` over every tile at
    /// once and writes the codestream into `out`.
    pub(crate) fn run(
        &mut self,
        coded: &Coded,
        targets: &[Target],
        params: &EncodeParams,
        header: &Header<'_>,
        out: &mut Vec<u8>,
    ) -> Result<Done, Error> {
        out.clear();
        let tlm_at = write::main_header(out, header, coded, false);
        let main = out.len();
        let order = write::tile_part_order(coded, false);
        let span = 0..coded.tiles.len();
        let (mut done, psots) =
            self.run_span(coded, span, &order, targets, main, 2, params, out)?;
        write::patch_tlm(out, &tlm_at, &psots);
        out.extend_from_slice(&[0xFF, 0xD9]);
        if let Some(last) = done.ends.last_mut() {
            *last += 2;
        }
        Ok(done)
    }

    /// Allocates tile `t`'s passes to layers of `targets`, as though it
    /// were alone after `before` bytes, and writes its tile-parts onto
    /// `out`, giving each tile-part's length.
    pub(crate) fn run_tile(
        &mut self,
        coded: &Coded,
        t: usize,
        targets: &[Target],
        before: usize,
        params: &EncodeParams,
        out: &mut Vec<u8>,
    ) -> Result<(Done, Vec<u32>), Error> {
        let order: Vec<(usize, usize)> = (0..coded.tiles[t].parts.len()).map(|k| (t, k)).collect();
        self.run_span(coded, t..t + 1, &order, targets, before, 0, params, out)
    }

    /// Allocates the passes of the tiles in `span`, `before` bytes into the
    /// output and `eoc` bytes before its end, and writes their tile-parts,
    /// `order`, onto `out`, giving each one's length. With packet lengths,
    /// the tile-part headers grow with the packets they describe: allocate,
    /// measure them, and allocate again until they fit what was allowed
    /// for them.
    #[allow(clippy::too_many_arguments)]
    fn run_span(
        &mut self,
        coded: &Coded,
        span: Range<usize>,
        order: &[(usize, usize)],
        targets: &[Target],
        before: usize,
        eoc: usize,
        params: &EncodeParams,
        out: &mut Vec<u8>,
    ) -> Result<(Done, Vec<u32>), Error> {
        let plt_on = params.markers.contains(super::Markers::PLT);
        let mut lens = std::mem::take(&mut self.lens);
        let plt_total = |s: &Self, lens: &mut Vec<u32>, ones: bool| -> usize {
            order
                .iter()
                .map(|&(t, k)| {
                    s.part_lens(coded, t, k, lens, ones);
                    write::plt_len(lens)
                })
                .sum()
        };
        let mut plt_guess = if plt_on {
            plt_total(self, &mut lens, true)
        } else {
            0
        };
        let tile_headers = order.len() * write::tile_header_len(None);
        let mut done;
        loop {
            let fixed = before + tile_headers + plt_guess;
            done = self.allocate(coded, targets, fixed, eoc, span.clone());
            if !plt_on {
                break;
            }
            let actual = plt_total(self, &mut lens, false);
            if actual <= plt_guess {
                break;
            }
            plt_guess = actual;
        }
        let mut headers = 0;
        let mut psots = Vec::with_capacity(order.len());
        for (i, &(t, k)) in order.iter().enumerate() {
            let tile = &coded.tiles[t];
            self.part_lens(coded, t, k, &mut lens, false);
            let body: usize = lens.iter().map(|&l| l as usize).sum();
            let plt = plt_on.then_some(&lens[..]);
            done.plt_bytes += plt.map_or(0, |l| write::plt_len(l) as u64);
            let at = out.len();
            write::tile_header(out, (t as u16, k as u8, tile.parts.len() as u8), plt, body)?;
            headers += out.len() - at;
            psots.push((out.len() - at + body) as u32);
            if i == 0 {
                done.header_bytes = out.len() as u64;
            }
            for p in &tile.packets[part_range(tile, k)] {
                let slot = tile.slots
                    + usize::from(p.layer) * tile.layout.precincts.len()
                    + p.index as usize;
                let (at, n) = self.slots[slot];
                out.extend_from_slice(&self.packets[at..at + n as usize]);
            }
        }
        self.lens = lens;
        // The allocation counted the PLT it guessed; the bytes it saved
        // were left unused.
        let shift = headers as i64 - (tile_headers + plt_guess) as i64;
        for e in &mut done.ends {
            *e = (*e as i64 + shift) as u64;
        }
        Ok((done, psots))
    }

    /// Tile `t`'s tile-part `k`'s packet lengths in the order they are
    /// written, each 1 where `ones`, into `lens`.
    fn part_lens(&self, coded: &Coded, t: usize, k: usize, lens: &mut Vec<u32>, ones: bool) {
        let tile = &coded.tiles[t];
        lens.clear();
        lens.extend(tile.packets[part_range(tile, k)].iter().map(|p| {
            if ones {
                1
            } else {
                let slot = tile.slots
                    + usize::from(p.layer) * tile.layout.precincts.len()
                    + p.index as usize;
                self.slots[slot].1
            }
        }));
    }

    /// Chooses every layer's threshold for the tiles in `span`, leaving the
    /// packets in `self.packets`. `fixed` bytes precede the first packet,
    /// and `eoc_bytes` follow the last.
    fn allocate(
        &mut self,
        coded: &Coded,
        targets: &[Target],
        fixed: usize,
        eoc_bytes: usize,
        span: Range<usize>,
    ) -> Done {
        self.span = span;
        self.reset(coded);
        self.packets.clear();
        let mut done = Done::default();
        let mut end = fixed;
        let mut prev = u16::MAX;
        let last = targets.len() - 1;
        for (l, target) in targets.iter().enumerate() {
            // The codestream's last two bytes, EOC, count against the last
            // layer.
            let eoc = if l == last { eoc_bytes } else { 0 };
            let t = match *target {
                Target::All => 0,
                Target::Slope(t) => t.min(prev),
                Target::Psnr(db) => self.psnr_threshold(coded, db, prev),
                Target::Bytes(target) => {
                    let room = target.min(i64::MAX as u64) as i64 - (end + eoc) as i64;
                    let t = self.search(coded, l as u16, prev, room);
                    self.fill(coded, l as u16, t, room);
                    t
                }
            };
            let bytes = self.layer(coded, l as u16, t, true);
            end += bytes;
            done.ends.push(end as u64);
            done.thresholds.push(t);
            prev = t;
        }
        done
    }

    /// The highest threshold, no higher than `prev`, at which the image's
    /// estimated error reaches a peak signal to noise ratio of `db`: each
    /// block's error before any pass, less what the passes it takes at the
    /// threshold remove, over every sample of the tiles allocated. Where
    /// even every pass falls short, 0.
    fn psnr_threshold(&self, coded: &Coded, db: f64, prev: u16) -> u16 {
        let samples: u64 = coded.samples[self.span.clone()].iter().sum();
        let goal = 10f64.powf(-db / 10.0) * samples as f64;
        let blocks = &coded.blocks[self.block_base..self.block_base + self.forced.len()];
        let initial: f64 = blocks.iter().map(|b| f64::from(b.initial)).sum();
        let error = |t: u16| {
            let removed: f64 = blocks
                .iter()
                .zip(&self.forced)
                .map(|(b, &forced)| {
                    let points = coded.points(b);
                    match taken(points, forced, t) {
                        0 => 0.0,
                        k => f64::from(points[k - 1].removed),
                    }
                })
                .sum();
            initial - removed
        };
        if error(prev) <= goal {
            return prev;
        }
        // lo meets the goal, hi does not.
        let (mut lo, mut hi) = (0u16, prev);
        if error(lo) > goal {
            return 0;
        }
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if error(mid) <= goal {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// The threshold for layer `l` whose packets take the most bytes no
    /// more than `room`, to within [`TOLERANCE`], no higher than `prev`.
    fn search(&mut self, coded: &Coded, l: u16, prev: u16, room: i64) -> u16 {
        let size = |s: &mut Self, t: u16| s.layer(coded, l, t, false) as i64;
        // With no new passes the layer is its empty packets: where even they
        // do not fit, it takes nothing.
        let empty = size(self, prev);
        if empty > room {
            return prev;
        }
        let all = size(self, 0);
        if all <= room {
            return 0;
        }
        // hi fits, lo does not: find the lowest threshold that fits.
        let (mut lo, mut hi) = (0, prev);
        let (mut s_lo, mut s_hi) = (all, empty);
        let slack = ((room - empty).max(0) as f64 * TOLERANCE) as i64;
        let mut stalls = 0;
        while hi - lo > 1 {
            if room - s_hi <= slack {
                break;
            }
            // Interpolate on log bytes over the bytes above the empty
            // packets; bisect when that stalls.
            let guess = if stalls < 2 && s_lo > s_hi {
                let f = |s: i64| ((s - empty).max(1) as f64).ln();
                let (a, b, r) = (f(s_lo), f(s_hi), f(room));
                let x = f64::from(lo) + (a - r) / (a - b) * f64::from(hi - lo);
                (x.round() as u16).clamp(lo + 1, hi - 1)
            } else {
                lo + (hi - lo) / 2
            };
            let s = size(self, guess);
            if s <= room {
                stalls = if hi - guess < (hi - lo) / 4 {
                    stalls + 1
                } else {
                    0
                };
                hi = guess;
                s_hi = s;
            } else {
                stalls = if guess - lo < (hi - lo) / 4 {
                    stalls + 1
                } else {
                    0
                };
                lo = guess;
                s_lo = s;
            }
        }
        hi
    }

    /// Fills what the threshold left of layer `l`'s room: each block's next
    /// hull point, steepest first, kept where the layer still fits. A
    /// layer's sizes jump where a large pass crosses the threshold, and
    /// smaller passes of other blocks just below it can take the bytes.
    fn fill(&mut self, coded: &Coded, l: u16, t: u16, room: i64) {
        const TRIES: usize = 64;
        let mut used = self.layer(coded, l, t, false) as i64;
        if used >= room {
            return;
        }
        let mut cands = std::mem::take(&mut self.candidates);
        cands.clear();
        let blocks = self.block_base..self.block_base + self.forced.len();
        for (i, b) in coded.blocks[blocks].iter().enumerate() {
            let points = coded.points(b);
            let k = taken(points, self.forced[i], t);
            if let Some(p) = points.get(k) {
                cands.push((p.slope, i as u32));
            }
        }
        cands.sort_unstable_by_key(|c| std::cmp::Reverse(c.0));
        let mut tries = 0;
        for &(_, i) in &cands {
            let i = i as usize;
            let points = coded.points(&coded.blocks[self.block_base + i]);
            let k = taken(points, self.forced[i], t);
            let now = if k == 0 { 0 } else { points[k - 1].len };
            if used + i64::from(points[k].len - now) > room {
                continue;
            }
            let before = self.forced[i];
            self.forced[i] = k as u8 + 1;
            let size = self.layer(coded, l, t, false) as i64;
            if size <= room {
                used = size;
            } else {
                self.forced[i] = before;
            }
            tries += 1;
            if tries >= TRIES || room - used < 2 {
                break;
            }
        }
        self.candidates = cands;
    }

    /// Lays out the trees and block states of the tiles in the span for the
    /// first layer.
    fn reset(&mut self, coded: &Coded) {
        let tiles = &coded.tiles[self.span.clone()];
        let first = &tiles[0];
        let end = coded
            .tiles
            .get(self.span.end)
            .map_or(coded.blocks.len(), |t| t.blocks);
        self.block_base = first.blocks;
        self.tree_base = first.precinct_bands;
        self.forced.clear();
        self.forced.resize(end - first.blocks, 0);
        let slots = coded.tiles.last().map_or(0, |t| {
            t.slots + usize::from(coded.layers) * t.layout.precincts.len()
        });
        self.slots.resize(slots, (0, 0));
        let st = &mut self.committed;
        st.sent.clear();
        st.sent.resize(end - first.blocks, Sent::default());
        st.inclusion.clear();
        st.zero_planes.clear();
        for tile in tiles {
            let lay = &tile.layout;
            for res in &lay.resolutions {
                for p in &lay.precincts
                    [res.precincts as usize..(res.precincts + res.pw * res.ph) as usize]
                {
                    for b in 0..usize::from(res.band_count) {
                        let pb = lay.precinct_bands[p.bands as usize + b];
                        let band = &coded.bands[tile.bands + res.bands as usize + b];
                        let (w, h) = (pb.bx1 - pb.bx0, pb.by1 - pb.by0);
                        st.inclusion.push(TagTree::new(w, h, UNKNOWN));
                        let mut zp = TagTree::new(w, h, UNKNOWN);
                        for y in 0..h {
                            for x in 0..w {
                                let i = block_index(band, pb.bx0 + x, pb.by0 + y);
                                let b = &coded.blocks[i];
                                if b.planes > 0 {
                                    zp.lower(x, y, u32::from(band.mb - b.planes));
                                }
                            }
                        }
                        st.zero_planes.push(zp);
                    }
                }
            }
        }
    }

    /// The bytes of layer `l`'s packets at threshold `t`. Where `commit`,
    /// the packets are written and the state moves on; otherwise a copy of
    /// it is used and thrown away.
    fn layer(&mut self, coded: &Coded, l: u16, t: u16, commit: bool) -> usize {
        let mut st = std::mem::take(&mut self.trial);
        if commit {
            std::mem::swap(&mut st, &mut self.committed);
        } else {
            st.copy_from(&self.committed);
        }
        let mut bytes = 0;
        for tile in &coded.tiles[self.span.clone()] {
            for res in &tile.layout.resolutions {
                for p in res.precincts..res.precincts + res.pw * res.ph {
                    bytes += self.packet(coded, tile, &mut st, res, p, l, t, commit);
                }
            }
        }
        if commit {
            std::mem::swap(&mut st, &mut self.committed);
        }
        self.trial = st;
        bytes
    }

    /// Writes (or sizes) the packet of layer `l` of precinct `p` of
    /// resolution `res` of `tile` at threshold `t`, giving its bytes.
    #[allow(clippy::too_many_arguments)]
    fn packet(
        &mut self,
        coded: &Coded,
        tile: &super::TileCoded,
        st: &mut State,
        res: &crate::tile::Res,
        p: u32,
        l: u16,
        t: u16,
        commit: bool,
    ) -> usize {
        let lay = &tile.layout;
        let precinct = lay.precincts[p as usize];
        let bits = &mut self.bits;
        let spans = &mut self.spans;
        let pieces = &mut self.pieces;
        bits.clear();
        spans.clear();
        // The precinct band's trees, and its band.
        let band_of = |b: usize| {
            let pb = lay.precinct_bands[precinct.bands as usize + b];
            let tree = tile.precinct_bands + precinct.bands as usize + b - self.tree_base;
            (pb, tree, &coded.bands[tile.bands + res.bands as usize + b])
        };
        // What each block takes, and whether any takes anything.
        let mut any = false;
        for b in 0..usize::from(res.band_count) {
            let (pb, tree, band) = band_of(b);
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    let g = block_index(band, x, y);
                    let i = g - self.block_base;
                    let (passes, _) = take(coded, &self.forced, g, i, t);
                    if passes > st.sent[i].passes {
                        any = true;
                        if st.sent[i].passes == 0 {
                            st.inclusion[tree].lower(x - pb.bx0, y - pb.by0, u32::from(l));
                        }
                    }
                }
            }
        }
        let slot = tile.slots + usize::from(l) * lay.precincts.len() + p as usize;
        if !any {
            bits.put(0);
            bits.finish();
            let n = bits.out.len();
            if commit {
                self.slots[slot] = (self.packets.len(), n as u32);
                self.packets.extend_from_slice(&bits.out);
            }
            return n;
        }
        bits.put(1);
        let mut body = 0usize;
        for b in 0..usize::from(res.band_count) {
            let (pb, tree, band) = band_of(b);
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    let g = block_index(band, x, y);
                    let i = g - self.block_base;
                    let (lx, ly) = (x - pb.bx0, y - pb.by0);
                    let (passes, len) = take(coded, &self.forced, g, i, t);
                    let sent = st.sent[i];
                    let new = passes.saturating_sub(sent.passes);
                    if sent.passes == 0 {
                        st.inclusion[tree].encode(bits, lx, ly, u32::from(l) + 1);
                        if new == 0 {
                            continue;
                        }
                        st.zero_planes[tree].encode(bits, lx, ly, u32::MAX);
                    } else {
                        bits.put(u32::from(new > 0));
                        if new == 0 {
                            continue;
                        }
                    }
                    let new = u32::from(new);
                    bits.passes(new);
                    let bytes = len - sent.len;
                    // The contribution's codeword segments: where passes
                    // end segments of their own (B.10.7.2), each it reaches
                    // into has a length of its own, else it has one.
                    pieces.clear();
                    let terminated = crate::codestream::block_style::BYPASS
                        | crate::codestream::block_style::TERMALL;
                    if band.style & terminated != 0 {
                        let lens = &coded.lens[coded.blocks[g].lens as usize..];
                        let (mut done, mut at) = (u32::from(sent.passes), sent.len);
                        while done < u32::from(passes) {
                            let end = segment_end(band.style, done);
                            let take = (u32::from(passes) - done).min(end - done);
                            done += take;
                            let to = lens[done as usize - 1];
                            pieces.push((take, to - at));
                            at = to;
                        }
                        debug_assert_eq!(at, len);
                    } else {
                        pieces.push((new, bytes));
                    }
                    let log = |take: u32| 31 - take.leading_zeros();
                    let mut lblock = u32::from(sent.lblock);
                    while pieces
                        .iter()
                        .any(|&(take, b)| lblock + log(take) < bit_len(b))
                    {
                        bits.put(1);
                        lblock += 1;
                    }
                    bits.put(0);
                    for &(take, b) in pieces.iter() {
                        bits.bits(b, lblock + log(take));
                    }
                    st.sent[i] = Sent {
                        passes,
                        len,
                        lblock: lblock as u8,
                    };
                    let data = coded.blocks[g].data;
                    spans.push((data + sent.len as usize, data + len as usize));
                    body += bytes as usize;
                }
            }
        }
        bits.finish();
        let n = bits.out.len() + body;
        if commit {
            self.slots[slot] = (self.packets.len(), n as u32);
            self.packets.extend_from_slice(&bits.out);
            for &(a, b) in spans.iter() {
                self.packets.extend_from_slice(&coded.data[a..b]);
            }
        }
        n
    }
}

/// The packets of `tile`'s tile-part `k`, as indices into its packets.
fn part_range(tile: &super::TileCoded, k: usize) -> std::ops::Range<usize> {
    let a = tile.parts[k] as usize;
    let b = tile
        .parts
        .get(k + 1)
        .map_or(tile.packets.len(), |&b| b as usize);
    a..b
}

/// The index in [`Coded::blocks`] of the code-block at column `x` and row
/// `y` of `band`'s code-block grid.
fn block_index(band: &super::Band, x: u32, y: u32) -> usize {
    (band.blocks + (y - band.by0) * band.bw + (x - band.bx0)) as usize
}

/// The number of points of a hull a block takes at threshold `t`: those
/// whose slope lies above it, and at least `forced`.
fn taken(points: &[super::Point], forced: u8, t: u16) -> usize {
    points
        .iter()
        .take_while(|p| p.slope > t)
        .count()
        .max(usize::from(forced))
}

/// The passes and bytes block `g` takes at threshold `t`, its forced
/// points `forced[i]`.
fn take(coded: &Coded, forced: &[u8], g: usize, i: usize, t: u16) -> (u8, u32) {
    let points = coded.points(&coded.blocks[g]);
    match taken(points, forced[i], t) {
        0 => (0, 0),
        k => (points[k - 1].passes, points[k - 1].len),
    }
}

/// The threshold below which passes add nothing visible: the slope, in
/// squared error per byte, at which a coder spends its bytes when its mean
/// squared error per sample is `mse` (16 ln 2 times the error, from the
/// high-rate slope of 6 dB per bit).
pub(crate) fn visually_lossless(mse: f64) -> u16 {
    log_slope(16.0 * std::f64::consts::LN_2 * mse)
}
