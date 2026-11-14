//! Rate allocation: which coding passes each quality layer takes, and the
//! packets that carry them.
//!
//! Each code-block's distortion-rate convex hull supplies truncation
//! points with decreasing slopes. A layer initially takes the passes up to
//! the last point above its threshold; thresholds never increase between
//! layers, so earlier passes remain included.
//!
//! An HT code-block's points are HT sets and the refinement passes of
//! each (T.814 Annex B), and a set codes the block over again. Its first
//! layer writes the set its point lies in. A later layer adds the
//! refinement passes of that set, or writes another set whole, after
//! passes of no bytes for what lies between: the bytes it costs are the
//! whole set's, so it is taken only where the error it removes beyond
//! what was sent, over those bytes, lies above the layer's threshold.
//!
//! For a byte target, the threshold search counts the main and tile-part
//! headers and every packet, including empty packets. Packet headers are
//! sized by running the same tag-tree and length codes used for writing.
//! The search aims to fit within a tolerance below the target, then a fill
//! offers each block its next hull point, steepest first, keeping those
//! that fit, for a bounded number of trials. If headers, earlier layers and
//! this layer's empty packets already exceed the target, the layer adds no
//! new passes.
//!
//! A layer's packets are sized precinct by precinct, in whatever order: a
//! packet's header depends only on the packets of its precinct's earlier
//! layers. They are written in the order the progression gives once every
//! layer is decided.
//!
//! Every sizing of a layer takes a step for each code-block and each
//! packet of the tiles allocated, and the allocator counts them: a search
//! sizes its layer a few times to some tens, the fill up to 64 times
//! more, and an allocation is made again where the packets' lengths and
//! packed headers outgrow what was allowed for them. Steps past what the
//! encoder allows for the image end the encode.

use super::ht::SET_VALUES;
use super::packets::{BitWriter, TagTree, UNKNOWN, bit_len};
use super::params::{EncodeParams, Markers};
use super::write::{self, Header};
use super::{Coded, Target, log_slope, slope_of};
use crate::Error;
use crate::codestream::block_style::HT;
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
    /// Every committed packet's bytes, its header (with EPH) first, and
    /// where each packet slot's lie: a slot per tile, layer and precinct,
    /// holding where its bytes start, its header's bytes and all its
    /// bytes, SOP aside.
    packets: Vec<u8>,
    slots: Vec<(usize, u32, u32)>,
    /// The markers asked for.
    markers: Markers,
    /// For PLM, each tile-part's packet lengths; for PPM, every packet
    /// header in the order written, and each tile-part's bytes of them.
    plm: Vec<Vec<u32>>,
    ppm: Vec<u8>,
    ppm_heads: Vec<u32>,
    ppm_parts: Vec<u32>,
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
    /// The steps an encode's allocation may take, which the encoder sets
    /// from the image before each encode, and those taken so far.
    pub(crate) budget: u64,
    work: u64,
    /// The steps one sizing of a layer takes: the code-blocks and the
    /// packets of the tiles being allocated.
    sized: u64,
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
        self.start(params);
        let tlm_at = write::main_header(out, header, coded, false);
        let main = out.len();
        let order = write::tile_part_order(coded, false);
        let span = 0..coded.tiles.len();
        let (mut done, psots) = self.run_span(coded, span, &order, targets, main, 2, out)?;
        write::patch_tlm(out, &tlm_at, &psots);
        let added = self.finish_main(out, main)?;
        out.extend_from_slice(&[0xFF, 0xD9]);
        for e in &mut done.ends {
            *e += added as u64;
        }
        done.header_bytes += added as u64;
        if let Some(last) = done.ends.last_mut() {
            *last += 2;
        }
        Ok(done)
    }

    /// Readies the allocator for an encode with `params`' markers.
    pub(crate) fn start(&mut self, params: &EncodeParams) {
        self.work = 0;
        self.markers = params.markers;
        self.plm.clear();
        self.ppm.clear();
        self.ppm_heads.clear();
        self.ppm_parts.clear();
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
        out: &mut Vec<u8>,
    ) -> Result<(Done, Vec<u32>), Error> {
        let order: Vec<(usize, usize)> = (0..coded.tiles[t].parts.len()).map(|k| (t, k)).collect();
        self.run_span(coded, t..t + 1, &order, targets, before, 0, out)
    }

    /// Writes the PLM and PPM segments the tile-parts written so far need
    /// at the main header's end, `main` bytes into `out`, giving their
    /// bytes.
    pub(crate) fn finish_main(&mut self, out: &mut Vec<u8>, main: usize) -> Result<usize, Error> {
        let mut segs = Vec::new();
        if self.markers.contains(Markers::PLM) {
            write::plm(&mut segs, &self.plm)?;
        }
        if self.markers.contains(Markers::PPM) {
            write::ppm(&mut segs, &self.ppm, &self.ppm_heads, &self.ppm_parts)?;
        }
        let n = segs.len();
        out.splice(main..main, segs);
        Ok(n)
    }

    /// Allocates the passes of the tiles in `span`, `before` bytes into the
    /// output and `eoc` bytes before its end, and writes their tile-parts,
    /// `order`, onto `out`, giving each one's length. Packet lengths and
    /// packed packet headers grow with the packets they describe (PLT and
    /// PPT in the tile-part headers, PLM and PPM in the main header, written
    /// once every tile-part is): allocate, measure them, and allocate again
    /// until they fit what was allowed for them.
    #[expect(
        clippy::too_many_arguments,
        reason = "an allocation's inputs and running state, grouped by no other call"
    )]
    fn run_span(
        &mut self,
        coded: &Coded,
        span: Range<usize>,
        order: &[(usize, usize)],
        targets: &[Target],
        before: usize,
        eoc: usize,
        out: &mut Vec<u8>,
    ) -> Result<(Done, Vec<u32>), Error> {
        let m = self.markers;
        let (mut lens, mut heads) = (std::mem::take(&mut self.lens), Vec::new());
        let mut guess = self.out_of_band(coded, order, &mut lens, &mut heads, true);
        let tile_headers = order.len() * write::tile_header_len(None);
        let mut done;
        loop {
            let fixed = before + tile_headers + guess;
            done = self.allocate(coded, targets, fixed, eoc, span.clone())?;
            let actual = self.out_of_band(coded, order, &mut lens, &mut heads, false);
            if actual <= guess {
                break;
            }
            guess = actual;
        }
        let mut headers = 0;
        let mut psots = Vec::with_capacity(order.len());
        let mut packed = Vec::new();
        // Each tile's PPT segments so far.
        let mut ppt_index = vec![0usize; span.len()];
        for (i, &(t, k)) in order.iter().enumerate() {
            let tile = &coded.tiles[t];
            self.part_lens(coded, t, k, &mut lens, &mut heads, false);
            let body: usize = lens.iter().map(|&l| l as usize).sum();
            let plt = m.contains(Markers::PLT).then_some(&*lens);
            done.plt_bytes += plt.map_or(0, |l| write::plt_len(l) as u64);
            // The tile-part's packet headers, where they go out of the
            // packets.
            packed.clear();
            let range = part_range(tile, k);
            if m.contains(Markers::PPT) || m.contains(Markers::PPM) {
                for p in &tile.packets[range.clone()] {
                    let (at, h, _) = self.slots[slot(tile, p)];
                    packed.extend_from_slice(&self.packets[at..at + h as usize]);
                }
            }
            let index = &mut ppt_index[t - span.start];
            let ppt = m
                .contains(Markers::PPT)
                .then_some((&*packed, &*heads, index));
            let at = out.len();
            write::tile_header(
                out,
                (t as u16, k as u8, tile.parts.len() as u8),
                ppt,
                plt,
                body,
            )?;
            headers += out.len() - at;
            psots.push((out.len() - at + body) as u32);
            if i == 0 {
                done.header_bytes = out.len() as u64;
            }
            let first = range.start;
            for (j, p) in tile.packets[range].iter().enumerate() {
                let (at, h, n) = self.slots[slot(tile, p)];
                if m.contains(Markers::SOP) {
                    // Packets numbered through the tile from 0, wrapping.
                    let index = ((first + j) % 65_536) as u16;
                    out.extend_from_slice(&[0xFF, 0x91, 0, 4]);
                    out.extend_from_slice(&index.to_be_bytes());
                }
                let skip = if m.contains(Markers::PPT) || m.contains(Markers::PPM) {
                    h
                } else {
                    0
                };
                out.extend_from_slice(&self.packets[at + skip as usize..at + n as usize]);
            }
            if m.contains(Markers::PLM) {
                self.plm.push(lens.clone());
            }
            if m.contains(Markers::PPM) {
                self.ppm.extend_from_slice(&packed);
                self.ppm_heads.extend_from_slice(&heads);
                self.ppm_parts.push(heads.len() as u32);
            }
        }
        self.lens = lens;
        // The allocation counted the bytes it guessed, the main header's
        // PLM and PPM among them, which [`finish_main`] adds once written;
        // those it saved were left unused.
        let shift = headers as i64 - (tile_headers + guess) as i64;
        for e in &mut done.ends {
            *e = (*e as i64 + shift) as u64;
        }
        Ok((done, psots))
    }

    /// The bytes of what describes the packets of the tile-parts `order`
    /// outside them: PLT and PPT segments, and their share of the PLM and
    /// PPM segments; as though every packet were a byte where `ones`, as a
    /// first guess.
    fn out_of_band(
        &self,
        coded: &Coded,
        order: &[(usize, usize)],
        lens: &mut Vec<u32>,
        heads: &mut Vec<u32>,
        ones: bool,
    ) -> usize {
        let m = self.markers;
        let mut total = 0;
        let (mut plm, mut ppm) = (0, 0);
        for &(t, k) in order {
            self.part_lens(coded, t, k, lens, heads, ones);
            if m.contains(Markers::PLT) {
                total += write::plt_len(lens);
            }
            if m.contains(Markers::PPT) {
                total += write::ppt_len(heads);
            }
            if m.contains(Markers::PLM) {
                plm += 1 + lens.iter().map(|&l| write::plt_bytes(l)).sum::<usize>();
            }
            if m.contains(Markers::PPM) {
                ppm += 4;
            }
        }
        // Each main header segment adds its marker, length and index; as
        // many as the bytes need, and one more for where a packet's do not
        // split.
        let segments = |n: usize| if n == 0 { 0 } else { (n / 60_000 + 2) * 5 };
        let ppm_heads = if m.contains(Markers::PPM) {
            self.headers_total(coded, order, ones)
        } else {
            0
        };
        total + plm + segments(plm) + ppm + ppm_heads + segments(ppm + ppm_heads)
    }

    /// The bytes of the packet headers of the tile-parts `order`.
    fn headers_total(&self, coded: &Coded, order: &[(usize, usize)], ones: bool) -> usize {
        order
            .iter()
            .map(|&(t, k)| {
                let tile = &coded.tiles[t];
                tile.packets[part_range(tile, k)]
                    .iter()
                    .map(|p| {
                        if ones {
                            1
                        } else {
                            self.slots[slot(tile, p)].1 as usize
                        }
                    })
                    .sum::<usize>()
            })
            .sum()
    }

    /// Tile `t`'s tile-part `k`'s packet lengths in the order they are
    /// written, as the tile-part holds them (SOP, and the header unless it
    /// is packed elsewhere, with the body), into `lens`, and the headers'
    /// bytes, with EPH, into `heads`; each 1 where `ones`.
    fn part_lens(
        &self,
        coded: &Coded,
        t: usize,
        k: usize,
        lens: &mut Vec<u32>,
        heads: &mut Vec<u32>,
        ones: bool,
    ) {
        let m = self.markers;
        let tile = &coded.tiles[t];
        let sop = if m.contains(Markers::SOP) { 6 } else { 0 };
        let packed = m.contains(Markers::PPT) || m.contains(Markers::PPM);
        lens.clear();
        heads.clear();
        for p in &tile.packets[part_range(tile, k)] {
            let (h, n) = if ones {
                (1, 1)
            } else {
                let (_, h, n) = self.slots[slot(tile, p)];
                (h, n)
            };
            heads.push(h);
            lens.push(sop + if packed { n - h } else { n });
        }
    }

    /// Chooses every layer's threshold for the tiles in `span`, leaving the
    /// packets in `self.packets`. `fixed` bytes precede the first packet,
    /// and `eoc_bytes` follow the last. A layer of every pass that leaves
    /// some out, its block's passes past what the layers so far can add,
    /// is refused.
    fn allocate(
        &mut self,
        coded: &Coded,
        targets: &[Target],
        fixed: usize,
        eoc_bytes: usize,
        span: Range<usize>,
    ) -> Result<Done, Error> {
        self.span = span;
        self.reset(coded)?;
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
                Target::Psnr(db) => {
                    let (t, passes) = self.psnr_threshold(coded, db, prev);
                    self.spend(passes.saturating_mul(self.forced.len() as u64))?;
                    t
                }
                Target::Bytes(target) => {
                    let room = target.min(i64::MAX as u64) as i64 - (end + eoc) as i64;
                    let t = self.search(coded, l as u16, prev, room)?;
                    self.fill(coded, l as u16, t, room)?;
                    t
                }
            };
            let bytes = self.layer(coded, l as u16, t, true)?;
            if matches!(target, Target::All) {
                self.check_every_pass(coded, l)?;
            }
            end += bytes;
            done.ends.push(end as u64);
            done.thresholds.push(t);
            prev = t;
        }
        Ok(done)
    }

    /// Refuses layer `l`, of every pass, where some block has passes left
    /// out: more than its layers to `l` add at [`MAX_NEW_PASSES`] each.
    fn check_every_pass(&self, coded: &Coded, l: usize) -> Result<(), Error> {
        let blocks = &coded.blocks[self.block_base..self.block_base + self.forced.len()];
        for (b, sent) in blocks.iter().zip(&self.committed.sent) {
            let all = coded.points(b).last().map_or(0, |p| p.passes);
            if sent.passes < all {
                return Err(Error::InvalidParameter(format!(
                    "a code-block of {all} coding passes, more than layers 0 to {l} add at \
                     {MAX_NEW_PASSES} a layer (T.800 Table B.4): layer {l} takes every pass only \
                     with more layers before it"
                )));
            }
        }
        Ok(())
    }

    /// The highest threshold, no higher than `prev`, at which the image's
    /// estimated error reaches a peak signal to noise ratio of `db`: each
    /// block's error before any pass, less what the passes it takes at the
    /// threshold remove, over every sample of the tiles allocated. Where
    /// even every pass falls short, 0. With it, the passes over the blocks
    /// the search took.
    fn psnr_threshold(&self, coded: &Coded, db: f64, prev: u16) -> (u16, u64) {
        let samples: u64 = coded.samples[self.span.clone()].iter().sum();
        let goal = 10f64.powf(-db / 10.0) * samples as f64;
        let end = self.block_base + self.forced.len();
        let blocks = &coded.blocks[self.block_base..end];
        let initial: f64 = blocks.iter().map(|b| f64::from(b.initial)).sum();
        // The bands of the tiles allocated, whose blocks follow one another.
        let first = coded.tiles[self.span.start].bands;
        let last = coded
            .tiles
            .get(self.span.end)
            .map_or(coded.bands.len(), |t| t.bands);
        let bands = &coded.bands[first..last];
        let mut passes = 1u64;
        let mut error = |t: u16| {
            passes += 1;
            let mut removed = 0.0;
            for band in bands {
                let from = band.blocks as usize;
                for g in from..from + (band.bw * band.bh) as usize {
                    let i = g - self.block_base;
                    let sent = self.committed.sent[i].passes;
                    let points = coded.points(&coded.blocks[g]);
                    // What the block has after the layer: what it takes at
                    // the threshold, or what it was sent already.
                    let k = choose(coded, &self.forced, g, i, t, sent, sets_of(band));
                    let had = points
                        .iter()
                        .rposition(|p| p.passes <= sent)
                        .map_or(0, |j| j + 1);
                    if let Some(p) = points.get(k.max(had).wrapping_sub(1)) {
                        removed += f64::from(p.removed);
                    }
                }
            }
            initial - removed
        };
        if error(prev) <= goal {
            return (prev, passes);
        }
        // lo meets the goal, hi does not.
        let (mut lo, mut hi) = (0u16, prev);
        if error(lo) > goal {
            return (0, passes);
        }
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if error(mid) <= goal {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo, passes)
    }

    /// Counts `steps` of the allocation, refusing the encode once it has
    /// taken more than the image allows.
    fn spend(&mut self, steps: u64) -> Result<(), Error> {
        self.work = self.work.saturating_add(steps);
        if self.work > self.budget {
            return Err(Error::InvalidParameter(format!(
                "the layers took more than {} sizings of a code-block or a packet to allocate, \
                 the most the image allows: fewer layers with a size or a PSNR to meet, or \
                 larger code-blocks and precincts",
                self.budget
            )));
        }
        Ok(())
    }

    /// The threshold for layer `l` whose packets take the most bytes no
    /// more than `room`, to within [`TOLERANCE`], no higher than `prev`.
    fn search(&mut self, coded: &Coded, l: u16, prev: u16, room: i64) -> Result<u16, Error> {
        let size = |s: &mut Self, t: u16| s.layer(coded, l, t, false).map(|n| n as i64);
        // With no new passes the layer is its empty packets: where even they
        // do not fit, it takes nothing.
        let empty = size(self, prev)?;
        if empty > room {
            return Ok(prev);
        }
        let all = size(self, 0)?;
        if all <= room {
            return Ok(0);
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
            let s = size(self, guess)?;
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
        Ok(hi)
    }

    /// Fills what the threshold left of layer `l`'s room: each block's next
    /// hull point, steepest first, kept where the layer still fits. A
    /// layer's sizes jump where a large pass crosses the threshold, and
    /// smaller passes of other blocks just below it can take the bytes.
    fn fill(&mut self, coded: &Coded, l: u16, t: u16, room: i64) -> Result<(), Error> {
        const TRIES: usize = 64;
        let mut used = self.layer(coded, l, t, false)? as i64;
        if used >= room {
            return Ok(());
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
        let mut tried = Ok(());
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
            // Adding passes can also grow packet headers. Measure the whole
            // layer before keeping a candidate that passed the payload-only
            // size check.
            let size = match self.layer(coded, l, t, false) {
                Ok(size) => size as i64,
                Err(e) => {
                    tried = Err(e);
                    break;
                }
            };
            if size <= room {
                used = size;
            } else {
                self.forced[i] = before;
            }
            tries += 1;
            // Each trial rebuilds packet headers. Bound that work even when
            // many small improvements fit the remaining bytes.
            if tries >= TRIES || room - used < 2 {
                break;
            }
        }
        self.candidates = cands;
        tried
    }

    /// Lays out the trees and block states of the tiles in the span for the
    /// first layer, which counts as a sizing of it.
    fn reset(&mut self, coded: &Coded) -> Result<(), Error> {
        let tiles = &coded.tiles[self.span.clone()];
        let first = &tiles[0];
        let end = coded
            .tiles
            .get(self.span.end)
            .map_or(coded.blocks.len(), |t| t.blocks);
        let packets: u64 = tiles.iter().map(|t| t.layout.precincts.len() as u64).sum();
        self.sized = ((end - first.blocks) as u64).saturating_add(packets);
        self.spend(self.sized)?;
        self.block_base = first.blocks;
        self.tree_base = first.precinct_bands;
        self.forced.clear();
        self.forced.try_reserve_exact(end - first.blocks)?;
        self.forced.resize(end - first.blocks, 0);
        let slots = coded.tiles.last().map_or(0, |t| {
            t.slots + usize::from(coded.layers) * t.layout.precincts.len()
        });
        self.slots
            .try_reserve_exact(slots.saturating_sub(self.slots.len()))?;
        self.slots.resize(slots, (0, 0, 0));
        let st = &mut self.committed;
        st.sent.clear();
        st.sent.try_reserve_exact(end - first.blocks)?;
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
                                // An HT code-block's depend on the HT set
                                // it is written with, and are set as it is
                                // included.
                                if b.planes > 0 && band.style & HT == 0 {
                                    // Below Mb plus the region of interest's
                                    // shift (B.10.5, H.1).
                                    zp.lower(x, y, u32::from(band.mb + band.roi - b.planes));
                                }
                            }
                        }
                        st.zero_planes.push(zp);
                    }
                }
            }
        }
        Ok(())
    }

    /// The bytes of layer `l`'s packets at threshold `t`. Where `commit`,
    /// the packets are written and the state moves on; otherwise a copy of
    /// it is used and thrown away. Each call is a sizing of the layer, and
    /// counts against what the image allows.
    fn layer(&mut self, coded: &Coded, l: u16, t: u16, commit: bool) -> Result<usize, Error> {
        self.spend(self.sized)?;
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
        Ok(bytes)
    }

    /// Writes (or sizes) the packet of layer `l` of precinct `p` of
    /// resolution `res` of `tile` at threshold `t`, giving its bytes.
    #[expect(
        clippy::too_many_arguments,
        reason = "a packet's place (resolution, precinct, layer, tile) beside the allocation's state"
    )]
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
        // What each block takes, and whether any takes anything. Blocks
        // first included in this layer lower their inclusion leaves before
        // any leaf is coded: a node holds its leaves' least (B.10.2), so
        // coding one block reads values its neighbours set.
        let mut any = false;
        for b in 0..usize::from(res.band_count) {
            let (pb, tree, band) = band_of(b);
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    let g = block_index(band, x, y);
                    let i = g - self.block_base;
                    let sets = sets_of(band);
                    let (passes, _) = take(coded, &self.forced, g, i, t, st.sent[i].passes, sets);
                    if passes > st.sent[i].passes {
                        any = true;
                        if st.sent[i].passes == 0 {
                            st.inclusion[tree].lower(x - pb.bx0, y - pb.by0, u32::from(l));
                            if band.style & HT != 0 {
                                // The bit-planes above its HT set's cleanup
                                // pass: its zero bit-planes, and one for
                                // each set before the one written, which
                                // stand for that set's placeholder passes
                                // (T.814 B.3).
                                let skipped =
                                    u32::from(band.mb + band.roi - coded.blocks[g].planes)
                                        + u32::from(passes - 1) / 3;
                                st.zero_planes[tree].lower(x - pb.bx0, y - pb.by0, skipped);
                            }
                        }
                    }
                }
            }
        }
        let slot = tile.slots + usize::from(l) * lay.precincts.len() + p as usize;
        let eph: &[u8] = if self.markers.contains(Markers::EPH) {
            &[0xFF, 0x92]
        } else {
            &[]
        };
        // An SOP marker segment is six bytes (A.8.1). It is counted here but
        // written with the tile-part, outside the slot.
        let sop = if self.markers.contains(Markers::SOP) {
            6
        } else {
            0
        };
        // The header's first bit says whether the packet is empty (B.10.3).
        if !any {
            bits.put(0);
            bits.finish();
            let n = bits.out.len() + eph.len();
            if commit {
                self.slots[slot] = (self.packets.len(), len32(n), len32(n));
                self.packets.extend_from_slice(&bits.out);
                self.packets.extend_from_slice(eph);
            }
            return n + sop - packed(self.markers, n);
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
                    let sent = st.sent[i];
                    let sets = sets_of(band);
                    let (passes, len) = take(coded, &self.forced, g, i, t, sent.passes, sets);
                    let new = passes.saturating_sub(sent.passes);
                    if sent.passes == 0 {
                        st.inclusion[tree].encode(bits, lx, ly, u32::from(l) + 1);
                        if new == 0 {
                            continue;
                        }
                        // No value reaches this threshold, so P is coded in
                        // full (B.10.5).
                        st.zero_planes[tree].encode(bits, lx, ly, u32::MAX);
                    } else {
                        bits.put(u32::from(new > 0));
                        if new == 0 {
                            continue;
                        }
                    }
                    let mut new = u32::from(new);
                    let mut bytes = len.wrapping_sub(sent.len);
                    let data = coded.blocks[g].data;
                    // The contribution's codeword segments: where passes
                    // end segments of their own (B.10.7.2), each it reaches
                    // into has a length of its own, else it has one.
                    pieces.clear();
                    let terminated = crate::codestream::block_style::BYPASS
                        | crate::codestream::block_style::TERMALL;
                    if band.style & HT != 0 {
                        // The HT set the point lies in: its cleanup pass, a
                        // segment of its own, and the refinement passes
                        // kept of it, which share one (T.814 B.2).
                        let place = |passes: u8| {
                            let cut = u32::from(passes) - 1;
                            (cut / 3, cut % 3)
                        };
                        let (set, refinements) = place(passes);
                        let at = coded.blocks[g].lens as usize + SET_VALUES * set as usize;
                        let v = &coded.lens[at..at + SET_VALUES];
                        let cleanup = data + v[0] as usize;
                        // The set's refinement segment: of both passes, which
                        // follows that of the first alone, or of the first.
                        let (both, alone) = ((v[1] + v[2], v[3]), (v[1], v[2]));
                        let mut piece = |passes: u32, (from, size): (u32, u32)| {
                            let from = cleanup + from as usize;
                            pieces.push((passes, size));
                            spans.push((from, from + size as usize));
                        };
                        let whole = |piece: &mut dyn FnMut(u32, (u32, u32))| {
                            piece(1, (0, v[1]));
                            match refinements {
                                0 => {}
                                1 => piece(1, alone),
                                _ => piece(2, both),
                            }
                        };
                        if sent.passes == 0 {
                            // The block's first contribution. The sets
                            // before it are bit-planes skipped, counted
                            // with the zero bit-planes.
                            whole(&mut piece);
                            new = 1 + refinements;
                        } else {
                            let (was, had) = place(sent.passes);
                            if was == set {
                                // The refinement passes the set lacks. The
                                // second, after the first in an earlier
                                // packet, is a codeword segment of its own
                                // bytes, which follow the segment of both.
                                match had {
                                    0 if refinements == 1 => piece(1, alone),
                                    0 => piece(2, both),
                                    _ => piece(1, (both.0 + both.1, v[4])),
                                }
                            } else {
                                // Another set, whole: after what is left of
                                // the last set's refinement segment, and
                                // the sets between, all of no bytes (B.3).
                                drop(piece);
                                if had < 2 {
                                    pieces.push((2 - had, 0));
                                }
                                for _ in was + 1..set {
                                    pieces.extend([(1, 0), (2, 0)]);
                                }
                                let mut piece = |passes: u32, (from, size): (u32, u32)| {
                                    let from = cleanup + from as usize;
                                    pieces.push((passes, size));
                                    spans.push((from, from + size as usize));
                                };
                                whole(&mut piece);
                            }
                        }
                        bytes = pieces.iter().map(|p| p.1).sum();
                    } else if band.style & terminated != 0 {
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
                        assert_eq!(
                            at, len,
                            "a block's codeword segments end at byte {at} of the {len} its passes take"
                        );
                    } else {
                        pieces.push((new, bytes));
                    }
                    if band.style & HT == 0 {
                        spans.push((data + sent.len as usize, data + len as usize));
                    }
                    bits.passes(new);
                    // Each length takes Lblock + floor(log2 passes) bits
                    // (B-19). One Lblock serves every segment, raised once
                    // before the first until each length fits (B.10.7.2).
                    let log = |take: u32| take.ilog2();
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
                    body += bytes as usize;
                }
            }
        }
        bits.finish();
        let head = bits.out.len() + eph.len();
        let n = head + body;
        if commit {
            self.slots[slot] = (self.packets.len(), len32(head), len32(n));
            self.packets.extend_from_slice(&bits.out);
            self.packets.extend_from_slice(eph);
            for &(a, b) in spans.iter() {
                self.packets.extend_from_slice(&coded.data[a..b]);
            }
        }
        n + sop - packed(self.markers, head)
    }
}

/// `n` bytes as a packet's length or its header's, or the most 32 bits say
/// where it is more. A tile-part holding such a packet is longer than Psot
/// can say, so its write is refused rather than given a length that
/// wrapped.
fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The bytes of a packet's header, `head`, that PPM or PPT hold rather
/// than the packet, which count against every layer from the first,
/// since they precede every packet's data: none where neither is asked
/// for.
fn packed(markers: Markers, head: usize) -> usize {
    if markers.contains(Markers::PPM) || markers.contains(Markers::PPT) {
        head
    } else {
        0
    }
}

/// The slot of `tile`'s packet `p`.
fn slot(tile: &super::TileCoded, p: &crate::tier2::Packet) -> usize {
    tile.slots + usize::from(p.layer) * tile.layout.precincts.len() + p.index as usize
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

/// The most coding passes a packet adds to a code-block (T.800 Table B.4).
const MAX_NEW_PASSES: u32 = 164;

/// For a band of HT code-blocks, what a unit of [`Point::removed`] is in
/// the units of a point's slope: its blocks' points are HT sets, of which
/// a layer after a block's first sends another only whole ([`choose`]).
/// `None` for a band of T.800's code-blocks.
fn sets_of(band: &super::Band) -> Option<f64> {
    (band.style & HT != 0).then(|| {
        if band.plain > 0.0 {
            band.weight / band.plain
        } else {
            f64::INFINITY
        }
    })
}

/// How many points of its hull block `g` has after a layer at threshold
/// `t`, its forced points `forced[i]`, having sent `sent` passes: no more
/// than [`MAX_NEW_PASSES`] past them.
///
/// The points of an HT code-block, whose band gives `sets`, are HT sets
/// and their refinement passes. One that has been sent a set takes
/// another only whole, whatever of it the set sent already says, so it
/// takes the last the threshold gives it for which the error the set
/// removes beyond what was sent, over all its bytes, lies above the
/// threshold as well; and with none, the passes the threshold gives it of
/// the set it has. A lower threshold so never takes less. A layer of
/// every pass and a point forced take theirs regardless.
fn choose(
    coded: &Coded,
    forced: &[u8],
    g: usize,
    i: usize,
    t: u16,
    sent: u8,
    sets: Option<f64>,
) -> usize {
    let points = coded.points(&coded.blocks[g]);
    let mut k = taken(points, forced[i], t);
    while k > 0 && u32::from(points[k - 1].passes) > u32::from(sent) + MAX_NEW_PASSES {
        k -= 1;
    }
    let Some(scale) = sets else {
        return k;
    };
    if sent == 0 || t == 0 {
        return k;
    }
    let set = |passes: u8| (u32::from(passes) - 1) / 3;
    let had = points
        .iter()
        .find(|q| q.passes == sent)
        .map_or(0.0, |q| q.removed);
    let least = slope_of(t);
    while k > usize::from(forced[i]) {
        let p = points[k - 1];
        if p.passes <= sent || set(p.passes) == set(sent) {
            break;
        }
        let gain = f64::from(p.removed - had) * scale;
        if gain / f64::from(p.len.max(1)) > least {
            break;
        }
        k -= 1;
    }
    k
}

/// The passes and bytes block `g` takes at threshold `t`, as [`choose`]
/// chooses its points.
fn take(
    coded: &Coded,
    forced: &[u8],
    g: usize,
    i: usize,
    t: u16,
    sent: u8,
    sets: Option<f64>,
) -> (u8, u32) {
    let points = coded.points(&coded.blocks[g]);
    match choose(coded, forced, g, i, t, sent, sets) {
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
