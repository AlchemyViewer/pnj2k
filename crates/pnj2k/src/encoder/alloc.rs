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
//! layer writes the set its point lies in.
//!
//! Written with one set ([`HtSets::Single`]), a block takes what the last
//! layer leaves it with, whole, in one layer: the last layer is allocated
//! first, as though it were the only one, at the lowest threshold any
//! layer's target gives (every pass where one layer takes every pass,
//! whichever it is), and each layer then takes of a block that point or
//! nothing, the point where the error it removes, over all its bytes,
//! lies above the layer's threshold. A block is then in one packet, which
//! is all some decoders read of an HT code-block.
//!
//! Written with several ([`HtSets::Multiple`]), a later layer adds the
//! refinement passes of the set a block has, or writes it another set
//! whole, after passes of no bytes for what lies between: the bytes that
//! costs are the whole set's, so it is taken only where the error it
//! removes beyond what was sent, over those bytes, lies above the
//! layer's threshold.
//!
//! The bit-planes above a block's first set are skipped, and a packet
//! says so in one of two ways (T.814 B.3): as zero bit-planes with those
//! the block lacks, or as placeholder passes, three to a set, before the
//! set's cleanup pass. Zero bit-planes cost fewer bits, but a precinct's
//! tag tree gives a node the least of its leaves when the first of them
//! is coded (T.800 B.10.2), so every block's must be known by then. They
//! are where a block's set is: in one layer, whose packet includes every
//! block its precinct will, and with one set to a block, which the last
//! layer's allocation tells before any packet is written. With several
//! sets over several layers a block's first set is not known until its
//! layer, and its packet gives placeholder passes.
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
//! A search sizes its layer at one threshold after another, and the fill
//! at one threshold with one more point to a block each time, and most of
//! a layer's packets come out of either the same as at the sizing before.
//! A packet is a function of what its blocks take, the layer, the packets
//! of its precinct's earlier layers and the points forced on its blocks,
//! and a T.800 code-block takes the same over every threshold between two
//! slopes of its hull. So each precinct keeps what its packet came to the
//! last two times it was sized, the two ends a search closes in from, each
//! with the thresholds over which none of its blocks takes otherwise
//! ([`Sized`]), and a sizing within them takes the bytes it kept: no
//! packet is sized again whose bytes could differ, and none is taken whose
//! bytes could not. An HT code-block's choice of points turns on the
//! threshold in other ways too, and holds over the thresholds those leave
//! ([`choose_over`]).
//!
//! Every sizing of a layer takes a step for each code-block and each
//! packet of the tiles allocated, however few of its packets it sizes
//! again, and the allocator counts them: a search
//! sizes its layer a few times to some tens, the fill up to 64 times
//! more, and an allocation is made again where the packets' lengths and
//! packed headers outgrow what was allowed for them. Steps past what the
//! encoder allows for the image end the encode.

use super::ht::SET_VALUES;
use super::packets::{BitWriter, Forest, Nodes, TreePath, UNKNOWN, bit_len};
use super::params::{EncodeParams, HtSets, Markers};
use super::write::{self, Header};
use super::{Coded, Target, log_slope, slope_of};
use crate::Error;
use crate::codestream::block_style::{BYPASS, HT, TERMALL};
use crate::codestream::markers::EOC;
use crate::codestream::writer::length_bytes;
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

/// Everything the packets change: each block's state and the values of
/// each precinct band's trees, in the allocator's [`Forest`].
#[derive(Clone, Debug, Default)]
struct State {
    sent: Vec<Sent>,
    inclusion: Nodes,
    zero_planes: Nodes,
}

impl State {
    /// Takes `other`'s trees, leaving the blocks' states: a sizing that
    /// is not kept reads those of the committed state and changes none.
    fn trees_from(&mut self, other: &State) {
        self.sent.clear();
        self.inclusion.clone_from(&other.inclusion);
        self.zero_planes.clone_from(&other.zero_planes);
    }
}

/// What a precinct's packet came to when last sized, and over which
/// thresholds its blocks take what they took then.
#[derive(Clone, Copy, Debug, Default)]
struct Sized {
    /// The committed state it was sized from ([`Allocator::era`]): 0 for
    /// none.
    era: u64,
    layer: u16,
    /// The thresholds `lo..hi` over which every block of the precinct takes
    /// the points it took.
    lo: u32,
    hi: u32,
    bytes: usize,
    /// Whether the packet took nothing new of any block: its header says
    /// it is empty, in any layer, and it changes no state.
    empty: bool,
}

impl Sized {
    /// Whether a sizing of layer `layer` at threshold `t` from the state of
    /// `era` gives this packet's bytes.
    fn holds(&self, era: u64, layer: u16, t: u16) -> bool {
        self.era == era && self.layer == layer && (self.lo..self.hi).contains(&u32::from(t))
    }
}

/// What an allocation made.
#[derive(Debug, Default)]
pub(crate) struct Done {
    pub(crate) ends: Vec<u64>,
    pub(crate) thresholds: Vec<u16>,
    /// The threshold the last layer came to as its passes were chosen: its
    /// own among `thresholds`, or, where HT blocks are held to the points
    /// it leaves them, the one it came to allocated as though it were the
    /// only layer, at the lowest threshold any layer's target gives, its
    /// own being then of whole blocks.
    pub(crate) last: u16,
    pub(crate) plt_bytes: u64,
    /// Where the first packet written begins in the output, whose main
    /// header comes before it.
    pub(crate) header_bytes: u64,
}

/// The allocator's working memory.
#[derive(Debug, Default)]
pub(crate) struct Allocator {
    committed: State,
    trial: State,
    /// The shapes of the precinct bands' trees, an inclusion tree and a
    /// zero bit-plane tree for each, whose values the states hold. Like
    /// the allocator's other lists of the tiles allocated, its lists and
    /// the states' keep the storage of the largest allocation made, for
    /// the next to be made in, uncounted against what an image allows:
    /// four nodes of 12 bytes, and a third as many again, a code-block.
    forest: Forest,
    bits: BitWriter,
    /// Where the last block a precinct band's inclusion tree and zero
    /// bit-plane tree coded left the path to it.
    paths: [TreePath; 2],
    /// Every committed packet's bytes, its header (with EPH) first, and
    /// where each packet slot's lie: a slot per tile, layer and precinct,
    /// holding where its bytes start, its header's bytes and all its
    /// bytes, SOP aside.
    packets: Vec<u8>,
    slots: Vec<(usize, u32, u32)>,
    /// The markers asked for.
    markers: Markers,
    /// For PLM, each tile-part's packet lengths, and the bytes they take
    /// with each tile-part's Nplm; for PPM, every packet header in the
    /// order written, and each tile-part's bytes of them.
    plm: Vec<Vec<u32>>,
    plm_bytes: usize,
    ppm: Vec<u8>,
    ppm_heads: Vec<u32>,
    ppm_parts: Vec<u32>,
    /// Each tile-part's packet lengths in the order they are written, its
    /// packet headers' bytes and the headers themselves where they are
    /// packed apart; the lengths of the codestream's tile-parts written so
    /// far; and the order an allocation writes its tile-parts in.
    lens: Vec<u32>,
    heads: Vec<u32>,
    packed: Vec<u8>,
    psots: Vec<u32>,
    order: Vec<(usize, usize)>,
    /// The codeword bytes a packet's body takes from each block it holds.
    spans: Vec<(usize, usize)>,
    /// For blocks whose passes end codeword segments of their own, the
    /// passes and bytes of each codeword segment a contribution reaches
    /// into.
    pieces: Vec<(u32, u32)>,
    /// The hull points each block takes whatever the threshold: those the
    /// fill after each layer's search added.
    forced: Vec<u8>,
    /// Whether an HT code-block is written with one HT set, and then the
    /// hull points each block has after the last layer, once that is
    /// known: an HT block takes those, in one layer, or none.
    single: bool,
    last: Vec<u8>,
    /// For each HT block of those, the least threshold from 1 at which
    /// the error its points remove, over all their bytes, is not worth
    /// them ([`Sets::worth`]), or 2^16 where none is.
    flips: Vec<u32>,
    bound: bool,
    /// Whether an HT block's first packet gives the sets before the one
    /// it writes as placeholder passes rather than as zero bit-planes.
    placeholders: bool,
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
    /// For each precinct of the tiles allocated, in the order a sizing
    /// goes through them, what its packet came to the last two times it
    /// was sized, the later first; the precinct of each of their blocks;
    /// and the committed state the packets are sized from, counted up each
    /// time it changes, from 1.
    sizes: Vec<[Sized; 2]>,
    precinct_of: Vec<u32>,
    era: u64,
    /// Each of those precincts' tile, resolution in it and index in its
    /// layout.
    places: Vec<(usize, u32, u32)>,
    /// For each of those precincts, its packet as its last trial sizing
    /// wrote it ([`Kept`]), the header in `kept_bits`, of which the latest
    /// sizing of each takes `kept_live` bytes, with a list to make that
    /// one again in; and for each block, the state that sizing would leave
    /// it in.
    kept: Vec<Kept>,
    kept_bits: Vec<u8>,
    kept_spare: Vec<u8>,
    kept_live: usize,
    trial_sent: Vec<Sent>,
    /// What each block of the packet being sized takes, in the order its
    /// header gives them.
    takes: Vec<(u8, u32)>,
    /// Every hull point of the tiles allocated, steepest first, with the
    /// codeword bytes it adds to its block and those of the points before
    /// it summed: what a search estimates a layer's bytes from; and a
    /// list as long to sort it through.
    steps: Vec<(u16, u64)>,
    spare_steps: Vec<(u16, u64)>,
    /// Whether, for the tests, every sizing sizes every packet.
    #[cfg(test)]
    pub(crate) uncached: bool,
    /// For the tests, the packets a sizing took from what it kept rather
    /// than sized again.
    #[cfg(test)]
    pub(crate) reused: u64,
    /// For the tests, how each search that sized its layer between the
    /// ends ended.
    #[cfg(test)]
    pub(crate) searched: Vec<Searched>,
}

/// How a search ended: its room and the bytes it may leave of it, and the
/// thresholds either side of where it stopped, with their layers' sizes.
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Searched {
    pub(crate) room: i64,
    pub(crate) slack: i64,
    pub(crate) lo: u16,
    pub(crate) s_lo: i64,
    pub(crate) hi: u16,
    pub(crate) s_hi: i64,
}

/// The fraction of a layer's bytes above its headers that a search may
/// leave unused.
const TOLERANCE: f64 = 0.002;

/// The tries of a search taken at the threshold its estimate gives, before
/// it interpolates and bisects.
const ESTIMATES: u32 = 4;

/// A codestream begun ([`Allocator::begin`]): what its main header holds
/// that is known only once every tile-part is written.
#[derive(Debug)]
pub(crate) struct Frame {
    /// Where TLM gives each tile-part's length, in the order written.
    tlm_at: Vec<usize>,
    /// Where the main header ends, before PLM and PPM.
    main: usize,
}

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
        let frame = self.begin(coded, params, header, false, out);
        let mut order = std::mem::take(&mut self.order);
        write::tile_part_order(coded, false, &mut order);
        let span = 0..coded.tiles.len();
        let ran = self.run_span(coded, span, &order, targets, frame.main, 2, out);
        self.order = order;
        let mut done = ran?;
        self.finish(&frame, &mut done, out)?;
        Ok(done)
    }

    /// Readies the allocator for an encode with `params`' markers, and
    /// begins its codestream in `out`, in place of what it held, with the
    /// main header `header` gives. The tile-parts follow, by
    /// [`run_tile`](Self::run_tile), all of each tile's together where
    /// `by_tile`, and [`finish`](Self::finish) ends it.
    pub(crate) fn begin(
        &mut self,
        coded: &Coded,
        params: &EncodeParams,
        header: &Header<'_>,
        by_tile: bool,
        out: &mut Vec<u8>,
    ) -> Frame {
        self.work = 0;
        self.markers = params.markers;
        self.single = params.ht_sets == HtSets::Single;
        self.psots.clear();
        self.plm.clear();
        self.plm_bytes = 0;
        self.ppm.clear();
        self.ppm_heads.clear();
        self.ppm_parts.clear();
        out.clear();
        let tlm_at = write::main_header(out, header, coded, by_tile);
        Frame {
            tlm_at,
            main: out.len(),
        }
    }

    /// Ends the codestream `frame` began, whose tile-parts are written:
    /// fills in their lengths in TLM, writes PLM and PPM at the main
    /// header's end, and EOC. `done` says what the tile-parts came to, and
    /// takes in these bytes: PLM's and PPM's come before every layer's end
    /// and the first packet, and EOC before the last layer's end.
    pub(crate) fn finish(
        &mut self,
        frame: &Frame,
        done: &mut Done,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        write::patch_tlm(out, &frame.tlm_at, &self.psots);
        let mut segs = Vec::new();
        if self.markers.contains(Markers::PLM) {
            write::plm(&mut segs, &self.plm)?;
        }
        if self.markers.contains(Markers::PPM) {
            write::ppm(&mut segs, &self.ppm, &self.ppm_heads, &self.ppm_parts)?;
        }
        let added = segs.len() as u64;
        out.splice(frame.main..frame.main, segs);
        out.extend_from_slice(&EOC.to_be_bytes());
        for e in &mut done.ends {
            *e += added;
        }
        done.header_bytes += added;
        if let Some(last) = done.ends.last_mut() {
            *last += 2;
        }
        Ok(())
    }

    /// Allocates tile `t`'s passes to layers of `targets`, as though it
    /// were alone after `before` bytes, and writes its tile-parts onto
    /// `out`.
    pub(crate) fn run_tile(
        &mut self,
        coded: &Coded,
        t: usize,
        targets: &[Target],
        before: usize,
        out: &mut Vec<u8>,
    ) -> Result<Done, Error> {
        let mut order = std::mem::take(&mut self.order);
        order.clear();
        order.extend((0..coded.tiles[t].parts.len()).map(|k| (t, k)));
        let ran = self.run_span(coded, t..t + 1, &order, targets, before, 0, out);
        self.order = order;
        ran
    }

    /// The most bytes [`finish`](Self::finish) adds to the main header for
    /// the tile-parts written so far, as [`out_of_band`](Self::out_of_band)
    /// counts them.
    pub(crate) fn main_bytes(&self) -> usize {
        let plm = self.plm_bytes;
        let ppm = 4 * self.ppm_parts.len() + self.ppm.len();
        plm + segment_overhead(plm) + ppm + segment_overhead(ppm)
    }

    /// The least bytes tile `t` takes through each layer, as its
    /// allocation alone ([`run_tile`](Self::run_tile)) counts them where
    /// it takes no pass: those before its first packet, which every
    /// layer's end counts, and those each layer adds. The first are its
    /// tile-part headers and what describes its packets outside them
    /// ([`out_of_band`](Self::out_of_band)); the second, an empty packet
    /// for each of its precincts, a byte of header with its markers.
    pub(crate) fn least(&self, coded: &Coded, t: usize) -> (u64, u64) {
        let m = self.markers;
        let tile = &coded.tiles[t];
        let (parts, packets) = (tile.parts.len(), tile.packets.len());
        let sop = if m.contains(Markers::SOP) { 6 } else { 0 };
        let eph = if m.contains(Markers::EPH) { 2 } else { 0 };
        let packed = m.contains(Markers::PPT) || m.contains(Markers::PPM);
        let head = 1 + eph;
        // Each packet's length in the tile-part, which takes a byte of
        // PLT or PLM.
        let body = sop + if packed { 0 } else { head };
        let mut fixed = parts * write::tile_header_len(None);
        if m.contains(Markers::PLT) {
            fixed += packets * length_bytes(body as u32) + 5 * parts;
        }
        if m.contains(Markers::PPT) {
            fixed += packets * head + 5 * parts;
        }
        if m.contains(Markers::PLM) {
            let plm = parts + packets * length_bytes(body as u32);
            fixed += plm + segment_overhead(plm);
        }
        if m.contains(Markers::PPM) {
            let ppm = 4 * parts + packets * head;
            fixed += ppm + segment_overhead(ppm);
        }
        let layer = tile.layout.precincts.len() * body;
        (fixed as u64, layer as u64)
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
    ) -> Result<Done, Error> {
        let m = self.markers;
        // Lists kept from allocation to allocation; one that ends in an
        // error leaves them to be made again.
        let mut lens = std::mem::take(&mut self.lens);
        let mut heads = std::mem::take(&mut self.heads);
        let mut packed = std::mem::take(&mut self.packed);
        let mut psots = std::mem::take(&mut self.psots);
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
        psots.reserve(order.len());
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
            let ppt = m.contains(Markers::PPT).then_some((&*packed, &*heads));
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
                self.plm_bytes += 1 + lens.iter().map(|&l| length_bytes(l)).sum::<usize>();
                self.plm.push(lens.clone());
            }
            if m.contains(Markers::PPM) {
                self.ppm.extend_from_slice(&packed);
                self.ppm_heads.extend_from_slice(&heads);
                self.ppm_parts.push(heads.len() as u32);
            }
        }
        self.lens = lens;
        self.heads = heads;
        self.packed = packed;
        self.psots = psots;
        // The allocation counted the bytes it guessed, the main header's
        // PLM and PPM among them, which [`finish`] adds once written;
        // those it saved were left unused.
        let shift = headers as i64 - (tile_headers + guess) as i64;
        for e in &mut done.ends {
            *e = (*e as i64 + shift) as u64;
        }
        Ok(done)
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
                plm += 1 + lens.iter().map(|&l| length_bytes(l)).sum::<usize>();
            }
            if m.contains(Markers::PPM) {
                ppm += 4;
            }
        }
        let ppm_heads = if m.contains(Markers::PPM) {
            self.headers_total(coded, order, ones)
        } else {
            0
        };
        total + plm + segment_overhead(plm) + ppm + ppm_heads + segment_overhead(ppm + ppm_heads)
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
        self.bound = false;
        self.placeholders = !self.single && targets.len() > 1;
        self.reset(coded)?;
        // The search's estimate, made when a layer first has a size to meet.
        self.steps.clear();
        let mut alone = None;
        if targets.len() > 1 && self.single && self.bands(coded).iter().any(|b| b.style & HT != 0) {
            alone = Some(self.bind(coded, targets, fixed, eoc_bytes)?);
        }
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
        done.last = alone.unwrap_or(prev);
        Ok(done)
    }

    /// The bands of the tiles allocated, whose blocks follow one another.
    fn bands<'c>(&self, coded: &'c Coded) -> &'c [super::Band] {
        let first = coded.tiles[self.span.start].bands;
        let last = coded
            .tiles
            .get(self.span.end)
            .map_or(coded.bands.len(), |t| t.bands);
        &coded.bands[first..last]
    }

    /// What [`choose`] is told of `band`'s code-blocks.
    fn sets<'a>(&'a self, band: &super::Band) -> Option<Sets<'a>> {
        sets_of(band, self.bound_to(), self.placeholders)
    }

    /// The points each block has after the last layer, and the thresholds
    /// below which an HT block takes them, once the blocks are held to
    /// them.
    fn bound_to(&self) -> Option<(&[u8], &[u32])> {
        self.bound.then_some((&*self.last, &*self.flips))
    }

    /// Finds the points each block has after the last of the layers of
    /// `targets`, the first `fixed` bytes into the output and the last
    /// `eoc_bytes` before its end, and holds the HT blocks to them from
    /// here on. Gives the threshold the last layer comes to.
    ///
    /// No layer takes back what one before it took, each threshold at or
    /// below the one before, so the last layer comes to the lowest
    /// threshold any layer's target gives alone: none where a layer takes
    /// every pass; else the least of the slopes, of the threshold of the
    /// highest PSNR, and of that of the size with the most room, each size
    /// allocated as though its layer were the only one, after the empty
    /// packets of the layers before it.
    fn bind(
        &mut self,
        coded: &Coded,
        targets: &[Target],
        fixed: usize,
        eoc_bytes: usize,
    ) -> Result<u16, Error> {
        let mut t = u16::MAX;
        if targets.contains(&Target::All) {
            t = 0;
        } else {
            for target in targets {
                if let Target::Slope(s) = *target {
                    t = t.min(s);
                }
            }
            let psnr = targets
                .iter()
                .filter_map(|target| match *target {
                    Target::Psnr(db) => Some(db),
                    _ => None,
                })
                .max_by(f64::total_cmp);
            if let Some(db) = psnr {
                let (at, passes) = self.psnr_threshold(coded, db, t);
                self.spend(passes.saturating_mul(self.forced.len() as u64))?;
                t = at;
            }
            // Each layer before a size's has its packets, a byte each at
            // the least, with their markers; the codestream's end counts
            // against the last.
            let packet =
                1 + if self.markers.contains(Markers::SOP) {
                    6
                } else {
                    0
                } + if self.markers.contains(Markers::EPH) {
                    2
                } else {
                    0
                };
            let packets: usize = coded.tiles[self.span.clone()]
                .iter()
                .map(|t| t.layout.precincts.len())
                .sum();
            let last = targets.len() - 1;
            let room = targets
                .iter()
                .enumerate()
                .filter_map(|(l, target)| {
                    let Target::Bytes(size) = *target else {
                        return None;
                    };
                    let eoc = if l == last { eoc_bytes } else { 0 };
                    let before = fixed + l * packets * packet + eoc;
                    Some(size.min(i64::MAX as u64) as i64 - before as i64)
                })
                .max();
            if let Some(room) = room {
                t = self.search(coded, 0, t, room)?;
                self.fill(coded, 0, t, room)?;
            }
        }
        let blocks = &coded.blocks[self.block_base..self.block_base + self.forced.len()];
        self.last.clear();
        self.last.try_reserve_exact(blocks.len())?;
        for (b, &forced) in blocks.iter().zip(&self.forced) {
            self.last.push(taken(coded.points(b), forced, t) as u8);
        }
        // Where an HT block's points are worth their bytes, found once
        // rather than at each sizing.
        self.flips.clear();
        self.flips.try_reserve_exact(blocks.len())?;
        self.flips.resize(blocks.len(), 0);
        for band in self.bands(coded) {
            let Some(sets) = sets_of(band, None, false) else {
                continue;
            };
            let from = band.blocks as usize;
            for g in from..from + (band.bw * band.bh) as usize {
                let i = g - self.block_base;
                let points = coded.points(&coded.blocks[g]);
                if let Some(p) = points[..usize::from(self.last[i]).min(points.len())].last() {
                    self.flips[i] = sets.flip(p.removed, p.len);
                }
            }
        }
        self.bound = true;
        self.reset(coded)?;
        Ok(t)
    }

    /// Refuses layer `l`, of every pass, where some block has passes left
    /// out: more than its layers to `l` add at [`MAX_NEW_PASSES`] each.
    /// A block's passes are those a layer of every pass sends
    /// ([`Block::all`](super::Block::all)): of a reversible block, every
    /// pass it was coded with, which its hull ends at.
    fn check_every_pass(&self, coded: &Coded, l: usize) -> Result<(), Error> {
        let blocks = &coded.blocks[self.block_base..self.block_base + self.forced.len()];
        for (b, sent) in blocks.iter().zip(&self.committed.sent) {
            let all = b.all;
            debug_assert_eq!(
                coded.points(b).last().map_or(0, |p| p.passes),
                all,
                "a block's hull ends at the passes a layer of every pass sends"
            );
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
        let bands = self.bands(coded);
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
                    let k = choose(coded, &self.forced, g, i, t, sent, self.sets(band));
                    if let Some(p) = points.get(k.max(held(points, sent)).wrapping_sub(1)) {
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

    /// The steps the last allocation took, for the tests.
    #[cfg(test)]
    pub(crate) fn work(&self) -> u64 {
        self.work
    }

    /// Counts `steps` of the allocation, refusing the encode once it has
    /// taken more than the image allows.
    fn spend(&mut self, steps: u64) -> Result<(), Error> {
        self.work = self.work.saturating_add(steps);
        if self.work > self.budget {
            return Err(Error::LimitExceeded {
                what: "the number of code-blocks and packets sized to allocate the layers (fewer layers \
                       with a size or a PSNR to meet, or larger code-blocks and precincts, take \
                       fewer)",
                value: self.work,
                limit: self.budget,
            });
        }
        Ok(())
    }

    /// The threshold for layer `l` whose packets take the most bytes no
    /// more than `room`, to within [`TOLERANCE`], no higher than `prev`.
    ///
    /// Each try sizes the layer exactly. The first few are at the threshold
    /// an estimate gives: the codeword bytes of the hull points above the
    /// threshold ([`above`](Self::above)), less those the blocks have from
    /// the layers before, and what the last size came to beyond its own
    /// estimate, its packet headers mostly. A layer's header bytes change
    /// little near its threshold, so the second or third try is mostly
    /// within the tolerance. Where they are not, the search interpolates on
    /// log bytes and bisects in turn.
    fn search(&mut self, coded: &Coded, l: u16, prev: u16, room: i64) -> Result<u16, Error> {
        let size = |s: &mut Self, t: u16| s.layer(coded, l, t, false).map(|n| n as i64);
        // With no new passes the layer is its empty packets: where even they
        // do not fit, it takes nothing.
        let empty = size(self, prev)?;
        if empty > room {
            return Ok(prev);
        }
        // Every pass, where it fits, whatever the tolerance.
        let all = size(self, 0)?;
        if all <= room {
            return Ok(0);
        }
        if self.steps.is_empty() {
            self.sort_steps(coded)?;
        }
        let had: u64 = self.committed.sent.iter().map(|s| u64::from(s.len)).sum();
        let estimate = |s: &Self, t: u16| s.above(t).saturating_sub(had) as i64;
        // hi fits, lo does not.
        let (mut lo, mut hi) = (0, prev);
        let (mut s_lo, mut s_hi) = (all, empty);
        let mut over = empty - estimate(self, prev);
        let slack = ((room - empty).max(0) as f64 * TOLERANCE) as i64;
        let mut tries = 0;
        loop {
            if room - s_hi <= slack {
                break;
            }
            if hi - lo <= 1 {
                break;
            }
            let guess = if tries < ESTIMATES {
                self.lowest((room - over).max(0) as u64 + had)
            } else if tries % 2 == 0 && s_lo > s_hi {
                let f = |s: i64| ((s - empty).max(1) as f64).ln();
                let (a, b, r) = (f(s_lo), f(s_hi), f(room));
                let x = f64::from(lo) + (a - r) / (a - b) * f64::from(hi - lo);
                x.round() as u16
            } else {
                lo + (hi - lo) / 2
            };
            let guess = guess.clamp(lo + 1, hi - 1);
            tries += 1;
            let s = size(self, guess)?;
            over = s - estimate(self, guess);
            if s <= room {
                hi = guess;
                s_hi = s;
            } else {
                lo = guess;
                s_lo = s;
            }
        }
        #[cfg(test)]
        self.searched.push(Searched {
            room,
            slack,
            lo,
            s_lo,
            hi,
            s_hi,
        });
        Ok(hi)
    }

    /// Lists every hull point of the span's blocks in `steps`, as the
    /// codeword bytes it adds to its block, steepest first, the bytes
    /// summed from the first.
    fn sort_steps(&mut self, coded: &Coded) -> Result<(), Error> {
        let blocks = &coded.blocks[self.block_base..self.block_base + self.forced.len()];
        let points = blocks.iter().map(|b| usize::from(b.points)).sum();
        self.steps.clear();
        self.steps.try_reserve_exact(points)?;
        for b in blocks {
            let mut was = 0;
            for p in coded.points(b) {
                self.steps.push((p.slope, u64::from(p.len - was)));
                was = p.len;
            }
        }
        self.spare_steps.clear();
        self.spare_steps.try_reserve_exact(points)?;
        steepest_first(&mut self.steps, &mut self.spare_steps);
        let mut sum = 0;
        for s in &mut self.steps {
            sum += s.1;
            s.1 = sum;
        }
        Ok(())
    }

    /// The codeword bytes of the span's hull points whose slopes lie above
    /// `t`, from each block's first byte.
    fn above(&self, t: u16) -> u64 {
        match self.steps.partition_point(|s| s.0 > t) {
            0 => 0,
            k => self.steps[k - 1].1,
        }
    }

    /// The lowest threshold at which the hull points above it come to no
    /// more than `bytes` ([`above`](Self::above)).
    fn lowest(&self, bytes: u64) -> u16 {
        let k = self.steps.partition_point(|s| s.1 <= bytes);
        self.steps.get(k).map_or(0, |s| s.0)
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
        // Each block's next point: the one after those it has, or for an
        // HT block held to one set that has none, the last of the set.
        let next = |s: &Self, band: &super::Band, g: usize| {
            let i = g - s.block_base;
            let sent = s.committed.sent[i].passes;
            let points = coded.points(&coded.blocks[g]);
            let sets = s.sets(band);
            let k = choose(coded, &s.forced, g, i, t, sent, sets).max(held(points, sent));
            let (first, end) = sets.map_or((1, points.len()), |sets| sets.range(points, i));
            let next = if k == 0 { first } else { k + 1 };
            let now = if k == 0 { 0 } else { points[k - 1].len };
            (next <= end).then(|| (next, points[next - 1].len.saturating_sub(now)))
        };
        let bands = self.bands(coded);
        for band in bands {
            let from = band.blocks as usize;
            for g in from..from + (band.bw * band.bh) as usize {
                if let Some((k, _)) = next(self, band, g) {
                    let slope = coded.points(&coded.blocks[g])[k - 1].slope;
                    cands.push((slope, (g - self.block_base) as u32));
                }
            }
        }
        // Blocks of one slope keep the order this sort has always given
        // them, which the bytes of every encode with a fill depend on: the
        // candidates stay a slope and a block.
        cands.sort_unstable_by_key(|c| std::cmp::Reverse(c.0));
        let mut tries = 0;
        let mut tried = Ok(());
        for &(_, i) in &cands {
            let i = i as usize;
            let g = self.block_base + i;
            // The band whose blocks hold this one: the last that starts at
            // or before it.
            let band = &bands[bands.partition_point(|b| b.blocks as usize <= g) - 1];
            let Some((k, bytes)) = next(self, band, g) else {
                continue;
            };
            if used + i64::from(bytes) > room {
                continue;
            }
            let before = self.forced[i];
            self.forced[i] = k as u8;
            // The block's precinct is sized again for it; where it is not
            // kept, its packet is what it was.
            let at = self.precinct_of[i] as usize;
            let was = self.sizes[at];
            // Every packet was sized at this threshold for `used`, and each
            // since kept as it was or as its trial made it.
            debug_assert!(was[0].holds(self.era, l, t), "a packet of the fill's layer");
            self.sizes[at] = [Sized::default(); 2];
            // Adding passes can also grow packet headers. Measure the whole
            // layer before keeping a candidate that passed the payload-only
            // size check: what it came to, but for this precinct's packet,
            // which is sized again.
            let size = match self.layer_but(coded, l, t, at, used as usize - was[0].bytes) {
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
                self.sizes[at] = was;
                // The trial state holds the trial's trees.
                self.kept[at].ok = false;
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
        // What was sized is of another state, or another span.
        self.era += 1;
        self.sizes.clear();
        self.sizes.try_reserve_exact(packets as usize)?;
        self.sizes.resize(packets as usize, [Sized::default(); 2]);
        self.kept.clear();
        self.kept.try_reserve_exact(packets as usize)?;
        self.kept.resize(packets as usize, Kept::default());
        self.kept_bits.clear();
        self.kept_live = 0;
        self.trial_sent.clear();
        self.trial_sent.try_reserve_exact(end - first.blocks)?;
        self.trial_sent.resize(end - first.blocks, Sent::default());
        self.precinct_of.clear();
        self.precinct_of.try_reserve_exact(end - first.blocks)?;
        self.precinct_of.resize(end - first.blocks, 0);
        let mut at = 0u32;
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
        // The trees are made again in the lists of the last allocation's:
        // their shapes, in the precinct bands' order, then their values.
        let forest = &mut self.forest;
        forest.clear();
        for tile in tiles {
            let lay = &tile.layout;
            for pb in &lay.precinct_bands {
                forest.add(pb.bx1 - pb.bx0, pb.by1 - pb.by0)?;
            }
        }
        forest.fill(&mut st.inclusion, UNKNOWN)?;
        forest.fill(&mut st.zero_planes, UNKNOWN)?;
        self.places.clear();
        self.places.try_reserve_exact(packets as usize)?;
        for (t, tile) in tiles.iter().enumerate() {
            let lay = &tile.layout;
            for (r, res) in lay.resolutions.iter().enumerate() {
                let p0 = res.precincts as usize;
                for (j, p) in lay.precincts[p0..p0 + (res.pw * res.ph) as usize]
                    .iter()
                    .enumerate()
                {
                    self.places
                        .push((self.span.start + t, r as u32, (p0 + j) as u32));
                    for b in 0..usize::from(res.band_count) {
                        let pb = lay.precinct_bands[p.bands as usize + b];
                        let band = &coded.bands[tile.bands + res.bands as usize + b];
                        let (w, h) = (pb.bx1 - pb.bx0, pb.by1 - pb.by0);
                        let tree = tile.precinct_bands + p.bands as usize + b - self.tree_base;
                        let mut zp = forest.tree(tree, &mut st.zero_planes);
                        for y in 0..h {
                            for x in 0..w {
                                let i = block_index(band, pb.bx0 + x, pb.by0 + y);
                                self.precinct_of[i - first.blocks] = at;
                                let b = &coded.blocks[i];
                                if b.planes == 0 {
                                    continue;
                                }
                                // Below Mb plus the region of interest's
                                // shift (B.10.5, H.1).
                                let lacking = u32::from(band.mb + band.roi - b.planes);
                                // An HT code-block's count the sets before
                                // the one it is written with as well, but
                                // where its packet gives those as
                                // placeholder passes. They are set here
                                // where that set is known, and otherwise
                                // as its one packet includes it.
                                let sets = if band.style & HT == 0 || self.placeholders {
                                    Some(0)
                                } else if self.bound {
                                    let points = coded.points(b);
                                    let end = usize::from(self.last[i - first.blocks]);
                                    points[..end.min(points.len())]
                                        .last()
                                        .map(|p| set_of(p.passes))
                                } else {
                                    None
                                };
                                if let Some(sets) = sets {
                                    zp.lower(x, y, lacking + sets);
                                }
                            }
                        }
                    }
                    at += 1;
                }
            }
        }
        // The trial state's trees are of the committed state's shape from
        // here on, each precinct's made the committed state's again before
        // that precinct is sized ([`restore`](Self::restore)).
        self.trial.trees_from(&self.committed);
        Ok(())
    }

    /// The bytes of layer `l`'s packets at threshold `t`. Where `commit`,
    /// the packets are written and the state moves on; otherwise a copy of
    /// it is used and thrown away, and a precinct whose packet's bytes
    /// hold from when it was last sized ([`Sized`]) is not sized again.
    /// Each call is a sizing of the layer, and counts against what the
    /// image allows as one that sized every packet.
    fn layer(&mut self, coded: &Coded, l: u16, t: u16, commit: bool) -> Result<usize, Error> {
        self.spend(self.sized)?;
        let mut bytes = 0;
        #[cfg(test)]
        let uncached = self.uncached;
        #[cfg(not(test))]
        let uncached = false;
        if commit {
            let mut st = std::mem::take(&mut self.committed);
            // A packet whose last trial sizing is the one its precinct
            // keeps for this threshold is written as that sizing wrote it
            // ([`Kept`]); the rest are sized again.
            let era = self.era + 1;
            for at in 0..self.sizes.len() {
                let kept = !uncached && self.kept[at].ok && self.sizes[at][0].holds(self.era, l, t);
                #[cfg(test)]
                if kept {
                    self.reused += 1;
                }
                let empty = if kept {
                    bytes += self.commit_kept(coded, &mut st, at, l);
                    self.sizes[at][0].empty
                } else {
                    let (tile, r, p) = self.places[at];
                    let tile = &coded.tiles[tile];
                    let res = &tile.layout.resolutions[r as usize];
                    let (n, _, _, empty) =
                        self.packet(coded, tile, &mut st, res, p, l, t, true, at);
                    bytes += n;
                    empty
                };
                // A precinct whose packet changed nothing keeps what it
                // knows of its empty packets for the next layer, whose
                // packets are of the state this one leaves: an empty
                // packet is the same in every layer.
                if empty {
                    for s in &mut self.sizes[at] {
                        if s.empty && s.era == self.era && s.layer == l {
                            s.era = era;
                            s.layer = l.wrapping_add(1);
                        }
                    }
                }
            }
            self.committed = st;
            // What the trial sizings kept is of the state before, but for
            // those empty packets.
            self.era = era;
            return Ok(bytes);
        }
        let mut st = std::mem::take(&mut self.trial);
        // The precincts in the order the tiles and their resolutions give
        // them, one list rather than three loops: a layer of many tiles
        // has a precinct or so a resolution.
        for at in 0..self.sizes.len() {
            let [later, earlier] = self.sizes[at];
            if !uncached && later.holds(self.era, l, t) {
                bytes += later.bytes;
                #[cfg(test)]
                {
                    self.reused += 1;
                }
            } else if !uncached && earlier.holds(self.era, l, t) {
                bytes += earlier.bytes;
                self.sizes[at] = [earlier, later];
                // The trial state holds the later sizing's trees.
                self.kept[at].ok = false;
                #[cfg(test)]
                {
                    self.reused += 1;
                }
            } else {
                bytes += self.size(coded, &mut st, at, l, t);
            }
        }
        self.trial = st;
        Ok(bytes)
    }

    /// Sizes precinct `at`'s packet of layer `l` at threshold `t` in the
    /// trial state `st`, from the committed state, and keeps what it came
    /// to as the later of the two its precinct keeps. Gives its bytes.
    fn size(&mut self, coded: &Coded, st: &mut State, at: usize, l: u16, t: u16) -> usize {
        let (tile, r, p) = self.places[at];
        let tile = &coded.tiles[tile];
        let res = &tile.layout.resolutions[r as usize];
        self.restore(tile, st, res, p);
        let (n, lo, hi, empty) = self.packet(coded, tile, st, res, p, l, t, false, at);
        let now = Sized {
            era: self.era,
            layer: l,
            lo,
            hi,
            bytes: n,
            empty,
        };
        self.sizes[at] = [now, self.sizes[at][0]];
        // The headers kept hold no more than twice those of the latest
        // sizings, and a few kilobytes.
        if self.kept_bits.len() > 2 * self.kept_live + 4096 {
            self.compact_kept();
        }
        n
    }

    /// Drops the headers kept of all but each precinct's latest sizing,
    /// copying those into the spare list, which then takes their place.
    fn compact_kept(&mut self) {
        let spare = &mut self.kept_spare;
        spare.clear();
        for k in &mut self.kept {
            let at = spare.len();
            spare.extend_from_slice(&self.kept_bits[k.at..k.at + k.len as usize]);
            k.at = at;
        }
        std::mem::swap(&mut self.kept_bits, spare);
    }

    /// The bytes of layer `l`'s packets at threshold `t`, as
    /// [`layer`](Self::layer) sizes them, where every packet but precinct
    /// `at`'s holds from when it was last sized and those come to `others`
    /// bytes: so that one packet alone is sized. A fill's trial changes
    /// what one block takes, every other packet having been sized at its
    /// threshold already, and a layer of many precincts went through every
    /// one of them for each.
    fn layer_but(
        &mut self,
        coded: &Coded,
        l: u16,
        t: u16,
        at: usize,
        others: usize,
    ) -> Result<usize, Error> {
        #[cfg(test)]
        if self.uncached {
            return self.layer(coded, l, t, false);
        }
        self.spend(self.sized)?;
        debug_assert!(
            !self.sizes[at][0].holds(self.era, l, t),
            "the packet to size again holds"
        );
        let mut st = std::mem::take(&mut self.trial);
        let n = self.size(coded, &mut st, at, l, t);
        self.trial = st;
        Ok(others + n)
    }

    /// Makes precinct `p` of resolution `res` of `tile` in `st` what it is
    /// in the committed state: its precinct bands' trees, which with its
    /// blocks' committed states are all a sizing of its packet reads and
    /// changes.
    fn restore(&self, tile: &super::TileCoded, st: &mut State, res: &crate::tile::Res, p: u32) {
        let precinct = tile.layout.precincts[p as usize];
        // The precinct's bands' trees follow one another, and so do their
        // nodes.
        let first = tile.precinct_bands + precinct.bands as usize - self.tree_base;
        let nodes = self.forest.span(first..first + usize::from(res.band_count));
        st.inclusion[nodes.clone()].copy_from_slice(&self.committed.inclusion[nodes.clone()]);
        st.zero_planes[nodes.clone()].copy_from_slice(&self.committed.zero_planes[nodes]);
    }

    /// Writes (or sizes) the packet of layer `l` of precinct `p` of
    /// resolution `res` of `tile`, the allocation's precinct `at`, at
    /// threshold `t`, giving its bytes and the thresholds `lo..hi` over
    /// which its blocks take what they take at `t`. Where `commit`, `st`
    /// is the committed state and moves on; otherwise its trees are a
    /// copy, the blocks' states are read from the committed state and left
    /// as they are, and what the packet would write is kept ([`Kept`]).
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
        at: usize,
    ) -> (usize, u32, u32, bool) {
        let lay = &tile.layout;
        let precinct = lay.precincts[p as usize];
        let last = self.bound.then_some((&*self.last, &*self.flips));
        let placeholders = self.placeholders;
        let forest = &self.forest;
        let bits = &mut self.bits;
        let spans = &mut self.spans;
        let pieces = &mut self.pieces;
        let trial_sent = &mut self.trial_sent;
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
        // The thresholds over which every block takes what it takes at
        // `t` ([`choose_over`]).
        let (mut lo, mut hi) = (0u32, 1u32 << 16);
        let takes = &mut self.takes;
        takes.clear();
        for b in 0..usize::from(res.band_count) {
            let (pb, tree, band) = band_of(b);
            let sets = sets_of(band, last, placeholders);
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    let g = block_index(band, x, y);
                    let i = g - self.block_base;
                    let sent = if commit {
                        &st.sent
                    } else {
                        &self.committed.sent
                    }[i]
                        .passes;
                    let points = coded.points(&coded.blocks[g]);
                    let k = if sets.is_some() {
                        let (k, from, to) = choose_over(points, self.forced[i], i, t, sent, sets);
                        (lo, hi) = (lo.max(from), hi.min(to));
                        k
                    } else {
                        // As `choose_over` takes a T.800 code-block's
                        // points, from the points above the threshold found
                        // once.
                        let above = above(points, t);
                        if let Some(q) = above.checked_sub(1).map(|k| points[k]) {
                            hi = hi.min(u32::from(q.slope));
                        }
                        if let Some(q) = points.get(above) {
                            lo = lo.max(u32::from(q.slope));
                        }
                        let most = u32::from(sent) + MAX_NEW_PASSES;
                        within(points, above.max(usize::from(self.forced[i])), most)
                    };
                    let taken = match k {
                        0 => (0, 0),
                        k => (points[k - 1].passes, points[k - 1].len),
                    };
                    takes.push(taken);
                    let (passes, len) = taken;
                    if !commit {
                        // Its Lblock once its header bits are written.
                        trial_sent[i] = Sent {
                            passes,
                            len,
                            lblock: self.committed.sent[i].lblock,
                        };
                    }
                    if passes > sent {
                        any = true;
                        if sent == 0 {
                            let (lx, ly) = (x - pb.bx0, y - pb.by0);
                            forest
                                .tree(tree, &mut st.inclusion)
                                .lower(lx, ly, u32::from(l));
                            if band.style & HT != 0 && !placeholders {
                                // The bit-planes above its HT set's cleanup
                                // pass: its zero bit-planes, and one for
                                // each set before the one written, which
                                // stand for that set's placeholder passes
                                // (T.814 B.3).
                                let skipped =
                                    u32::from(band.mb + band.roi - coded.blocks[g].planes)
                                        + u32::from(passes - 1) / 3;
                                forest
                                    .tree(tree, &mut st.zero_planes)
                                    .lower(lx, ly, skipped);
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
            } else {
                self.keep(at, 0);
            }
            return (n + sop - packed(self.markers, n), lo, hi, true);
        }
        bits.put(1);
        let mut body = 0usize;
        // The blocks in the order of the loop above, which took their
        // points from the states this one reads: each block's own is
        // changed only after its header bits.
        let mut taken = self.takes.iter();
        let [included, planes] = &mut self.paths;
        for b in 0..usize::from(res.band_count) {
            let (pb, tree, band) = band_of(b);
            // Each tree's leaves are coded in turn, at one threshold.
            included.clear();
            planes.clear();
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    let g = block_index(band, x, y);
                    let i = g - self.block_base;
                    let (lx, ly) = (x - pb.bx0, y - pb.by0);
                    let sent = if commit {
                        &st.sent
                    } else {
                        &self.committed.sent
                    }[i];
                    let (passes, len) = *taken.next().expect("a take for every block");
                    let new = passes.saturating_sub(sent.passes);
                    if sent.passes == 0 {
                        forest.tree(tree, &mut st.inclusion).encode_next(
                            bits,
                            lx,
                            ly,
                            u32::from(l) + 1,
                            included,
                        );
                        if new == 0 {
                            continue;
                        }
                        // No value reaches this threshold, so P is coded in
                        // full (B.10.5).
                        forest.tree(tree, &mut st.zero_planes).encode_next(
                            bits,
                            lx,
                            ly,
                            u32::MAX,
                            planes,
                        );
                    } else {
                        bits.put(u32::from(new > 0));
                        if new == 0 {
                            continue;
                        }
                    }
                    let block = &coded.blocks[g];
                    let lens = if band.style & (HT | SEGMENTED) == 0 {
                        &[]
                    } else {
                        &coded.lens[block.lens as usize..]
                    };
                    let (new, bytes) = codeword_segments(
                        band.style,
                        placeholders,
                        lens,
                        (sent.passes, sent.len),
                        (passes, len),
                        pieces,
                        commit.then_some((&mut *spans, block.data)),
                    );
                    bits.passes(new);
                    // Each length takes Lblock + floor(log2 passes) bits
                    // (B-19). One Lblock serves every segment, raised once
                    // before the first until each length fits (B.10.7.2).
                    // So it rises to the least that fits each, a 1 bit for
                    // each step, then a 0.
                    let log = |take: u32| take.ilog2();
                    let was = u32::from(sent.lblock);
                    let lblock = pieces
                        .iter()
                        .map(|&(take, b)| bit_len(b).saturating_sub(log(take)))
                        .fold(was, u32::max);
                    bits.bits(u32::MAX, lblock - was);
                    bits.put(0);
                    for &(take, b) in pieces.iter() {
                        bits.bits(b, lblock + log(take));
                    }
                    if commit {
                        st.sent[i] = Sent {
                            passes,
                            len,
                            lblock: lblock as u8,
                        };
                    } else {
                        trial_sent[i].lblock = lblock as u8;
                    }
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
        } else {
            self.keep(at, body);
        }
        (n + sop - packed(self.markers, head), lo, hi, false)
    }

    /// Keeps the header in `bits` of precinct `at`'s packet, just sized
    /// for a trial, with its body's `body` bytes ([`Kept`]).
    fn keep(&mut self, at: usize, body: usize) {
        let k = &mut self.kept[at];
        self.kept_live = self.kept_live - k.len as usize + self.bits.out.len();
        *k = Kept {
            ok: true,
            at: self.kept_bits.len(),
            len: self.bits.out.len() as u32,
            body,
        };
        self.kept_bits.extend_from_slice(&self.bits.out);
    }

    /// Writes precinct `at`'s packet of layer `l` into the committed state
    /// `st` as its last trial sizing wrote it ([`Kept`]), giving its bytes
    /// as [`packet`](Self::packet) does. Its trees are the trial state's,
    /// and each block's state is what that sizing took and coded; its
    /// header is the one kept, and its body the codeword bytes from the
    /// block's state to what it takes, as [`codeword_segments`] gives them.
    fn commit_kept(&mut self, coded: &Coded, st: &mut State, at: usize, l: u16) -> usize {
        let (ti, r, p) = self.places[at];
        let tile = &coded.tiles[ti];
        let lay = &tile.layout;
        let res = &lay.resolutions[r as usize];
        let precinct = lay.precincts[p as usize];
        let first = tile.precinct_bands + precinct.bands as usize - self.tree_base;
        let nodes = self.forest.span(first..first + usize::from(res.band_count));
        st.inclusion[nodes.clone()].copy_from_slice(&self.trial.inclusion[nodes.clone()]);
        st.zero_planes[nodes.clone()].copy_from_slice(&self.trial.zero_planes[nodes]);
        let k = self.kept[at];
        let eph: &[u8] = if self.markers.contains(Markers::EPH) {
            &[0xFF, 0x92]
        } else {
            &[]
        };
        let head = k.len as usize + eph.len();
        let slot = tile.slots + usize::from(l) * lay.precincts.len() + p as usize;
        self.slots[slot] = (self.packets.len(), len32(head), len32(head + k.body));
        self.packets
            .extend_from_slice(&self.kept_bits[k.at..k.at + k.len as usize]);
        self.packets.extend_from_slice(eph);
        for b in 0..usize::from(res.band_count) {
            let pb = lay.precinct_bands[precinct.bands as usize + b];
            let band = &coded.bands[tile.bands + res.bands as usize + b];
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    let g = block_index(band, x, y);
                    let i = g - self.block_base;
                    let (sent, now) = (st.sent[i], self.trial_sent[i]);
                    if now.passes <= sent.passes {
                        continue;
                    }
                    let block = &coded.blocks[g];
                    let lens = if band.style & (HT | SEGMENTED) == 0 {
                        &[]
                    } else {
                        &coded.lens[block.lens as usize..]
                    };
                    self.spans.clear();
                    codeword_segments(
                        band.style,
                        self.placeholders,
                        lens,
                        (sent.passes, sent.len),
                        (now.passes, now.len),
                        &mut self.pieces,
                        Some((&mut self.spans, block.data)),
                    );
                    for &(a, b) in &self.spans {
                        self.packets.extend_from_slice(&coded.data[a..b]);
                    }
                    st.sent[i] = now;
                }
            }
        }
        self.sizes[at][0].bytes
    }
}

/// A precinct's packet as its last trial sizing wrote it: whether that
/// sizing is still the one its precinct keeps as the later of its two
/// ([`Sized`]), so that the trial state holds its trees as it left them
/// and each of its blocks' [`Allocator::trial_sent`] what it took; where
/// its header lies in [`Allocator::kept_bits`], and how long it is; and
/// its body's bytes. A layer's commit writes the packet so where that
/// sizing's are the bytes it would size, rather than size it again.
#[derive(Clone, Copy, Debug, Default)]
struct Kept {
    ok: bool,
    at: usize,
    len: u32,
    body: usize,
}

/// The bytes the main header segments that hold `n` bytes of PLM or of PPM
/// add: each its marker, length and index, as many as the bytes need, and
/// one more for where a packet's do not split.
fn segment_overhead(n: usize) -> usize {
    if n == 0 { 0 } else { (n / 60_000 + 2) * 5 }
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

/// Sorts `steps` by their slopes, steepest first, by the slope's low byte
/// and then its high byte, each pass a count and a scatter through
/// `spare`, which ends as long: a sort of no comparisons. Points of one
/// slope may come in any order, as they did by the sort of comparisons
/// this replaces: what a search reads of the list, the bytes above a
/// threshold ([`Allocator::above`]) and the threshold of some bytes
/// ([`Allocator::lowest`]), comes out the same for every order of them.
fn steepest_first(steps: &mut Vec<(u16, u64)>, spare: &mut Vec<(u16, u64)>) {
    spare.clear();
    spare.resize(steps.len(), (0, 0));
    for shift in [0, 8] {
        let byte = |s: &(u16, u64)| usize::from(!s.0 >> shift & 0xFF);
        let mut at = [0usize; 257];
        for s in steps.iter() {
            at[byte(s) + 1] += 1;
        }
        for d in 1..257 {
            at[d] += at[d - 1];
        }
        for s in steps.iter() {
            let d = byte(s);
            spare[at[d]] = *s;
            at[d] += 1;
        }
        std::mem::swap(steps, spare);
    }
    debug_assert!(steps.windows(2).all(|w| w[0].0 >= w[1].0));
}

/// The number of points of a hull a block takes at threshold `t`: those
/// whose slope lies above it, and at least `forced`.
fn taken(points: &[super::Point], forced: u8, t: u16) -> usize {
    above(points, t).max(usize::from(forced))
}

/// How many of a hull's first points have slopes above `t`. A hull's
/// slopes fall from point to point ([`hull_points`](super::hull_points)),
/// so these are the points before the first at or below it, found by
/// halves rather than one by one from the first.
#[inline]
fn above(points: &[super::Point], t: u16) -> usize {
    debug_assert!(
        points.windows(2).all(|w| w[0].slope > w[1].slope),
        "a hull's slopes fall"
    );
    points.partition_point(|q| q.slope > t)
}

/// The most coding passes a packet adds to a code-block (T.800 Table B.4).
const MAX_NEW_PASSES: u32 = 164;

/// What [`choose`] is told of a band of HT code-blocks, whose points are
/// HT sets and their refinement passes.
#[derive(Clone, Copy)]
struct Sets<'a> {
    /// The band's [`weight`](super::Band::weight) and
    /// [`plain`](super::Band::plain), whose ratio is what a unit of
    /// [`Point::removed`] is in the units of a point's slope
    /// ([`scale`](Self::scale)): worked out where a choice weighs a set's
    /// error, which one written with one set and held to its points never
    /// does.
    weight: f64,
    plain: f64,
    /// Where a block is written with one HT set, the points each block of
    /// the tiles allocated has after the last layer, and the threshold
    /// below which an HT block's are worth their bytes
    /// ([`flip`](Self::flip)).
    last: Option<(&'a [u8], &'a [u32])>,
    /// Whether a block's first packet gives the sets before the one it
    /// holds as placeholder passes, rather than counting them with its
    /// zero bit-planes.
    placeholders: bool,
}

impl Sets<'_> {
    /// The points block `i` may hold, of `points`, from the least of
    /// them, counted from 1, to the most: any, or where it is written
    /// with one HT set, those the last layer leaves it with and no fewer.
    /// None, the least past the most, where that layer leaves it nothing.
    fn range(&self, points: &[super::Point], i: usize) -> (usize, usize) {
        let Some((last, _)) = self.last else {
            return (1, points.len());
        };
        match usize::from(last[i]).min(points.len()) {
            0 => (1, 0),
            end => (end, end),
        }
    }

    /// What a unit of [`Point::removed`] is in the units of a point's
    /// slope.
    fn scale(&self) -> f64 {
        if self.plain > 0.0 {
            self.weight / self.plain
        } else {
            f64::INFINITY
        }
    }

    /// Whether the error `removed` that `len` bytes remove is worth them
    /// at threshold `t` ([`worth`]).
    #[cfg(test)]
    fn worth(&self, removed: f32, len: u32, t: u16) -> bool {
        worth(self.scale(), removed, len, t, slope_of(t))
    }

    /// The least threshold from 1 at which the error `removed` that `len`
    /// bytes remove is not worth them, or 2^16 where it is at every one:
    /// [`worth`] at `t` is `t < flip`. A threshold's slope
    /// grows with it, each a 256th of an octave above the one below,
    /// which no rounding of a power of two comes near; so it is worth them
    /// below one threshold and not from it on.
    fn flip(&self, removed: f32, len: u32) -> u32 {
        let worth = f64::from(removed) * self.scale() / f64::from(len.max(1));
        let above = |t: u32| worth > slope_of(t as u16);
        if !above(1) {
            return 1;
        }
        if above(u32::from(u16::MAX)) {
            return 1 << 16;
        }
        // Where the slope's log puts it, then a threshold at a time to
        // the first that is not worth them, whose one below is.
        let mut t = (worth.log2() * 256.0 + 32768.0).ceil().clamp(2.0, 65535.0) as u32;
        while !above(t - 1) {
            t -= 1;
        }
        while above(t) {
            t += 1;
        }
        t
    }
}

/// Whether the error `removed` that `len` bytes remove, a unit of which is
/// `scale` in the units of a slope ([`Sets::scale`]), is worth them at
/// threshold `t`, whose slope is `slope` ([`slope_of`]): worked out once
/// for the points a choice weighs.
#[inline]
fn worth(scale: f64, removed: f32, len: u32, t: u16, slope: f64) -> bool {
    t == 0 || f64::from(removed) * scale / f64::from(len.max(1)) > slope
}

/// The HT set a point of `passes` passes lies in: its cleanup pass, or a
/// refinement pass after it.
fn set_of(passes: u8) -> u32 {
    (u32::from(passes) - 1) / 3
}

/// What [`choose`] is told of `band`: `None` for a band of T.800's
/// code-blocks.
fn sets_of<'a>(
    band: &super::Band,
    last: Option<(&'a [u8], &'a [u32])>,
    placeholders: bool,
) -> Option<Sets<'a>> {
    (band.style & HT != 0).then_some(Sets {
        weight: band.weight,
        plain: band.plain,
        last,
        placeholders,
    })
}

/// The code-block styles whose passes end codeword segments of their own
/// (T.800 Table D.9).
const SEGMENTED: u8 = BYPASS | TERMALL;

/// The codeword segments a code-block's contribution to a packet reaches
/// into, onto `pieces`, each as the passes the contribution adds to it and
/// their bytes, a length in the packet's header for each (T.800 B.10.7.2);
/// and, where `spans` gives a list and where the block's codeword starts in
/// [`Coded::data`], the codeword bytes the packet's body takes, onto the
/// list. Gives the passes the header counts and the bytes the body takes.
///
/// The block, of code-block style `style`, was sent `sent` passes of `had`
/// bytes, and takes `passes` passes of `len` bytes, each from its
/// codeword's first byte as its hull's points count them. `lens` is the
/// block's in [`Coded::lens`]: for an HT block each of its sets'
/// [`SET_VALUES`], and for a block of a [`SEGMENTED`] style each pass's
/// length.
///
/// A T.800 contribution is one segment, or where passes end segments of
/// their own, a piece of each it reaches into, as [`segment_end`] splits
/// them. An HT contribution writes the set its last pass lies in: its
/// cleanup pass, a segment of its own, and the refinement passes kept of
/// it, which share one (T.814 B.2), the second of them a segment of its
/// own where the first was sent before. A block's first contribution
/// counts the sets before its own with its zero bit-planes, or gives them
/// as `placeholders`, passes that go with the cleanup pass in its segment
/// (T.814 B.3). A later one that writes another set first ends the last
/// set's refinement segment and gives the sets between, in segments of no
/// bytes.
fn codeword_segments(
    style: u8,
    placeholders: bool,
    lens: &[u32],
    (sent, had): (u8, u32),
    (passes, len): (u8, u32),
    pieces: &mut Vec<(u32, u32)>,
    mut spans: Option<(&mut Vec<(usize, usize)>, usize)>,
) -> (u32, u32) {
    pieces.clear();
    if style & HT == 0 {
        if style & SEGMENTED == 0 {
            pieces.push((u32::from(passes - sent), len - had));
        } else {
            let (mut done, mut at) = (u32::from(sent), had);
            while done < u32::from(passes) {
                let end = segment_end(style, done);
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
        }
        if let Some((spans, data)) = spans {
            spans.push((data + had as usize, data + len as usize));
        }
        return (u32::from(passes - sent), len - had);
    }
    // The set a point lies in, and the refinement passes it keeps of it.
    let place = |passes: u8| {
        let cut = u32::from(passes) - 1;
        (cut / 3, cut % 3)
    };
    let (set, refinements) = place(passes);
    let v = &lens[SET_VALUES * set as usize..][..SET_VALUES];
    // The set's segments, as their bytes from its cleanup segment's start:
    // the cleanup segment; the refinement segment of the first refinement
    // pass alone, then that of both, then that of the second alone.
    let cleanup = (0, v[1]);
    let (alone, both) = ((v[1], v[2]), (v[1] + v[2], v[3]));
    let second = (both.0 + both.1, v[4]);
    let mut piece = |pieces: &mut Vec<(u32, u32)>, n: u32, (from, size): (u32, u32)| {
        pieces.push((n, size));
        if let Some((spans, data)) = &mut spans {
            let from = *data + (v[0] + from) as usize;
            spans.push((from, from + size as usize));
        }
    };
    // Where the contribution writes the set whole, the passes before its
    // cleanup pass in that pass's segment.
    let whole = if sent == 0 {
        Some(if placeholders { 3 * set } else { 0 })
    } else {
        let (was, kept) = place(sent);
        if was == set {
            match kept {
                0 if refinements == 1 => piece(pieces, 1, alone),
                0 => piece(pieces, 2, both),
                _ => piece(pieces, 1, second),
            }
            None
        } else {
            if kept < 2 {
                pieces.push((2 - kept, 0));
            }
            for _ in was + 1..set {
                pieces.extend([(1, 0), (2, 0)]);
            }
            Some(0)
        }
    };
    if let Some(before) = whole {
        piece(pieces, before + 1, cleanup);
        match refinements {
            0 => {}
            1 => piece(pieces, 1, alone),
            _ => piece(pieces, 2, both),
        }
    }
    pieces
        .iter()
        .fold((0, 0), |(n, bytes), &(p, b)| (n + p, bytes + b))
}

/// How many points of `points` a block that was sent `sent` passes holds.
fn held(points: &[super::Point], sent: u8) -> usize {
    points
        .iter()
        .rposition(|p| p.passes <= sent)
        .map_or(0, |j| j + 1)
}

/// How many points of its hull block `g` has after a layer at threshold
/// `t`, its forced points `forced[i]`, having sent `sent` passes: no more
/// than [`MAX_NEW_PASSES`] past them.
///
/// The points of an HT code-block, whose band gives `sets`, are HT sets
/// and their refinement passes. Where the sets before the one a block
/// holds are counted with its zero bit-planes, a packet adds three passes
/// to it at most, whichever set that is.
///
/// Written with one set, a block takes the points the last layer leaves
/// it with or none: those points where the threshold gives it them, or
/// where the error they remove, over all their bytes, lies above the
/// threshold, and nothing otherwise.
///
/// Written with several, a block that has been sent a set takes another
/// only whole, whatever of it the set sent already says, so it takes the
/// last the threshold gives it for which the error the set removes beyond
/// what was sent, over all its bytes, lies above the threshold as well;
/// and with none, the passes the threshold gives it of the set it has.
///
/// Either way a lower threshold never takes less, and a layer of every
/// pass and a point forced take theirs regardless.
fn choose(
    coded: &Coded,
    forced: &[u8],
    g: usize,
    i: usize,
    t: u16,
    sent: u8,
    sets: Option<Sets<'_>>,
) -> usize {
    let points = coded.points(&coded.blocks[g]);
    choose_over(points, forced[i], i, t, sent, sets).0
}

/// What [`choose`] chooses of block `i`'s `points`, its forced points
/// `forced`, and the thresholds `lo..hi` over which it chooses as many.
///
/// A T.800 code-block takes the points whose slopes lie above the
/// threshold, the forced and the most a packet adds aside, which depend
/// on the points alone: so as many from its first point's slope at or
/// below `t` to its last's above. So does an HT code-block that has been
/// sent nothing, or that takes the points the last layer leaves it with,
/// or more, by those slopes; one that takes them only where they are worth
/// their bytes takes as many on that side of where they cease to be
/// ([`Sets::flip`]) as well. One that has been sent a set, whose choice
/// weighs each set's error against the threshold, is given `t` alone.
#[inline]
fn choose_over(
    points: &[super::Point],
    forced: u8,
    i: usize,
    t: u16,
    sent: u8,
    sets: Option<Sets<'_>>,
) -> (usize, u32, u32) {
    let most = if sets.is_some_and(|s| !s.placeholders) {
        u32::MAX
    } else {
        u32::from(sent) + MAX_NEW_PASSES
    };
    let above = above(points, t);
    let hi = above
        .checked_sub(1)
        .map_or(1 << 16, |k| u32::from(points[k].slope));
    let lo = points.get(above).map_or(0, |q| u32::from(q.slope));
    let mut k = within(points, above.max(usize::from(forced)), most);
    let Some(sets) = sets else {
        return (k, lo, hi);
    };
    if let Some((_, flips)) = sets.last {
        let (first, end) = sets.range(points, i);
        let k = k.min(end);
        if k >= first || sent > 0 || end == 0 {
            return (k, lo, hi);
        }
        // Whether the points are worth their bytes ([`Sets::worth`]).
        let flip = flips[i];
        return if u32::from(t) < flip {
            (first, lo, hi.min(flip))
        } else {
            (0, lo.max(flip), hi)
        };
    }
    if sent == 0 {
        return (k, lo, hi);
    }
    let had = points
        .iter()
        .find(|q| q.passes == sent)
        .map_or(0.0, |q| q.removed);
    // The scale and the threshold's slope, worked out for the first set
    // weighed and kept for the rest.
    let mut weigh = None;
    while k > usize::from(forced) {
        let p = points[k - 1];
        if p.passes <= sent || set_of(p.passes) == set_of(sent) {
            break;
        }
        let &mut (scale, slope) = weigh.get_or_insert_with(|| (sets.scale(), slope_of(t)));
        if worth(scale, p.removed - had, p.len, t, slope) {
            break;
        }
        k -= 1;
    }
    (k, u32::from(t), u32::from(t) + 1)
}

/// The first `k` points of `points`, less those past `most` passes from
/// the block's first.
fn within(points: &[super::Point], mut k: usize, most: u32) -> usize {
    while k > 0 && u32::from(points[k - 1].passes) > most {
        k -= 1;
    }
    k
}

/// The threshold below which passes add nothing visible: the slope, in
/// squared error per byte, at which a coder spends its bytes when its mean
/// squared error per sample is `mse` (16 ln 2 times the error, from the
/// high-rate slope of 6 dB per bit).
pub(crate) fn visually_lossless(mse: f64) -> u16 {
    log_slope(16.0 * std::f64::consts::LN_2 * mse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Each threshold's slope lies above the one below it, which is what
    /// lets [`Sets::flip`] stand for [`Sets::worth`] at every threshold.
    #[test]
    fn slopes_grow_with_their_thresholds() {
        for t in 1..=u16::MAX {
            assert!(slope_of(t) > slope_of(t - 1), "{t}");
        }
    }

    /// Whether [`Sets::worth`] holds below the threshold [`Sets::flip`]
    /// finds and at none from it on, every threshold tried.
    fn turns_at_flip(removed: f32, scale: f64, len: u32) -> Result<(), TestCaseError> {
        // A plain of 1 makes the weight the scale; one of 0, as a band of
        // no plain error has, makes it infinite.
        let (weight, plain) = if scale.is_infinite() {
            (1.0, 0.0)
        } else {
            (scale, 1.0)
        };
        let sets = Sets {
            weight,
            plain,
            last: None,
            placeholders: false,
        };
        prop_assert_eq!(sets.scale().to_bits(), scale.to_bits());
        let flip = sets.flip(removed, len);
        prop_assert!((1..=1 << 16).contains(&flip), "{flip}");
        for t in 0..=u16::MAX {
            prop_assert_eq!(
                sets.worth(removed, len, t),
                u32::from(t) < flip,
                "{} over {} bytes at {}, threshold {}, flip {}",
                removed,
                len,
                scale,
                t,
                flip
            );
        }
        Ok(())
    }

    /// For errors and scales of every kind: none, negative, not a number,
    /// infinite, and past either end of the thresholds' slopes.
    #[test]
    fn worth_turns_where_flip_says() {
        let removed = [
            0.0,
            -1.0,
            1e-30,
            0.5,
            3.0,
            1e6,
            3e38,
            f32::NAN,
            f32::INFINITY,
        ];
        let scales = [0.0, 1e-12, 0.25, 1.0, 7.5, 1e12, f64::INFINITY];
        for &r in &removed {
            for &scale in &scales {
                for len in [0, 1, 7, 1000, u32::MAX] {
                    turns_at_flip(r, scale, len).unwrap();
                }
            }
        }
    }

    /// Whether each of `pieces` lies within one codeword segment, as
    /// [`segment_end`] gives them for passes counted from `from`, and ends
    /// where its segment does or at the contribution's end, `to`.
    fn split_as_segments(style: u8, from: u32, to: u32, pieces: &[(u32, u32)]) -> bool {
        let mut q = from;
        for &(n, _) in pieces {
            let end = segment_end(style, q);
            if n == 0 || (q..q + n).any(|p| segment_end(style, p) != end) {
                return false;
            }
            q += n;
            if q != end.min(to) {
                return false;
            }
        }
        q == to
    }

    /// A T.800 code-block's contribution is one codeword segment, or where
    /// its passes end segments of their own, a piece of each segment it
    /// reaches into as the decoder splits them, each of the bytes its
    /// passes take, the body taking the codeword bytes between the two
    /// ends: from every pass sent to every later one, under every style.
    #[test]
    fn a_contribution_is_split_as_its_codeword_segments() {
        // Each pass's length from the codeword's start, 3 to 9 bytes a pass.
        let lens: Vec<u32> = (1..=40u32)
            .scan(0, |at, p| {
                *at += 3 + p * 5 % 7;
                Some(*at)
            })
            .collect();
        let (mut pieces, mut spans) = (Vec::new(), Vec::new());
        for style in [0, BYPASS, TERMALL, BYPASS | TERMALL] {
            for sent in 0..40u8 {
                for passes in sent + 1..=40 {
                    let at = |p: u8| if p == 0 { 0 } else { lens[usize::from(p) - 1] };
                    let (had, len) = (at(sent), at(passes));
                    spans.clear();
                    let taken = codeword_segments(
                        style,
                        false,
                        if style == 0 { &[] } else { &lens },
                        (sent, had),
                        (passes, len),
                        &mut pieces,
                        Some((&mut spans, 1000)),
                    );
                    let whole = (u32::from(passes - sent), len - had);
                    let place = format!("style {style:#x}, {sent} to {passes}: {pieces:?}");
                    assert_eq!(taken, whole, "{place}");
                    if style == 0 {
                        assert_eq!(pieces, [whole], "{place}");
                    } else {
                        let from = u32::from(sent);
                        assert!(
                            split_as_segments(style, from, u32::from(passes), &pieces),
                            "{place}"
                        );
                        let mut p = sent;
                        for &(n, bytes) in &pieces {
                            assert_eq!(bytes, at(p + n as u8) - at(p), "{place}");
                            p += n as u8;
                        }
                    }
                    assert_eq!(
                        spans,
                        [(1000 + had as usize, 1000 + len as usize)],
                        "{place}"
                    );
                }
            }
        }
    }

    /// An HT code-block's contribution, after every contribution that
    /// could come before it: the passes the header counts are those of the
    /// sets it gives placeholder passes for and of what it adds, split as
    /// the decoder splits them from the block's first cleanup pass on
    /// (T.814 B.2), the passes of sets not written in segments of no bytes
    /// (B.3); and the body takes, of the set written alone, as many bytes
    /// as the segments say.
    #[test]
    fn an_ht_contribution_is_split_as_its_codeword_segments() {
        let sets = 5u32;
        // Each set's values: where it starts, then its cleanup segment's
        // bytes, its refinement segments' of the first pass alone, of both,
        // and of the second alone, which follow one another.
        let mut lens = Vec::new();
        let mut at = 0;
        for s in 0..sets {
            let v = [at, 20 + s, 3 + s, 7 + 2 * s, 5 + s];
            at += v[1] + v[2] + v[3] + v[4];
            lens.extend(v);
        }
        let set = |p: u8| (u32::from(p) - 1) / 3;
        let range = |s: u32| {
            let v = &lens[SET_VALUES * s as usize..][..SET_VALUES];
            v[0] as usize..(v[0] + v[1] + v[2] + v[3] + v[4]) as usize
        };
        let most = 3 * sets as u8 - 2;
        let (mut pieces, mut spans) = (Vec::new(), Vec::new());
        // A contribution after the first, from `sent` passes to `passes`,
        // whose first was of set `first`.
        let mut check = |first: u32, sent: u8, passes: u8, placeholders: bool| {
            spans.clear();
            let (new, bytes) = codeword_segments(
                HT,
                placeholders,
                &lens,
                (sent, 0),
                (passes, 0),
                &mut pieces,
                Some((&mut spans, 0)),
            );
            let place = format!("{sent} to {passes}, placeholders {placeholders}: {pieces:?}");
            let sum = pieces.iter().fold((0, 0), |(n, b), &(p, l)| (n + p, b + l));
            assert_eq!((new, bytes), sum, "{place}");
            // Passes from the first cleanup pass the block was sent.
            let skipped = if sent == 0 && placeholders {
                3 * set(passes)
            } else {
                0
            };
            let from = if sent == 0 {
                0
            } else {
                u32::from(sent) - 3 * first
            };
            let to = u32::from(passes) - 3 * first;
            assert_eq!(new, to - from + skipped, "{place}");
            let mut split = pieces.clone();
            split[0].0 -= skipped;
            assert!(split_as_segments(HT, from, to, &split), "{place}");
            // The passes of sets not written are of no bytes. Those of the
            // one written take its segments: the cleanup pass its own, the
            // first refinement pass the one it has alone, both the one
            // they share, and the second after the first the one it has
            // alone; and the body holds those bytes.
            let written = 3 * set(passes) - 3 * first;
            let own = range(set(passes));
            let v = &lens[SET_VALUES * set(passes) as usize..][..SET_VALUES];
            let mut q = from;
            let mut held = spans.iter();
            for &(n, b) in &split {
                if q < written {
                    assert_eq!(b, 0, "{place}");
                } else {
                    let (a, z) = match (q % 3, n) {
                        (0, 1) => (0, v[1]),
                        (1, 1) => (v[1], v[1] + v[2]),
                        (1, 2) => (v[1] + v[2], v[1] + v[2] + v[3]),
                        (2, 1) => (v[1] + v[2] + v[3], v[1] + v[2] + v[3] + v[4]),
                        other => panic!("{place}: {other:?} at {q}"),
                    };
                    let span = held.next().expect("a span for each segment written");
                    let at = |x: u32| own.start + x as usize;
                    assert_eq!((*span, b), ((at(a), at(z)), z - a), "{place}");
                }
                q += n;
            }
            assert!(held.next().is_none(), "{place}");
        };
        for first in 1..=most {
            for placeholders in [false, true] {
                check(set(first), 0, first, placeholders);
            }
            for passes in first + 1..=most {
                check(set(first), first, passes, false);
            }
        }
    }

    proptest! {
        /// Steps sorted with no comparisons fall steepest first, and what a
        /// search reads of them, the bytes above every threshold and the
        /// threshold of any bytes, is what it reads of them sorted by
        /// comparisons with points of one slope in either order.
        #[test]
        fn a_search_reads_any_order_of_one_slope_alike(
            points in proptest::collection::vec((0u16..12, 0u64..40), 0..80),
            high in any::<bool>(),
        ) {
            // Slopes that differ in their high byte too.
            let points: Vec<(u16, u64)> = points
                .iter()
                .map(|&(s, b)| (if high { s.wrapping_mul(997) } else { s }, b))
                .collect();
            let summed = |mut steps: Vec<(u16, u64)>| {
                let mut sum = 0;
                for s in &mut steps {
                    sum += s.1;
                    s.1 = sum;
                }
                Allocator {
                    steps,
                    ..Allocator::default()
                }
            };
            let mut fast = points.clone();
            steepest_first(&mut fast, &mut Vec::new());
            let mut first = points.clone();
            first.sort_by_key(|s| std::cmp::Reverse(s.0));
            let mut last = points.clone();
            last.reverse();
            last.sort_by_key(|s| std::cmp::Reverse(s.0));
            let (fast, first, last) = (summed(fast), summed(first), summed(last));
            let total: u64 = points.iter().map(|p| p.1).sum();
            let ts: Vec<u16> = points.iter().flat_map(|p| [p.0, p.0.wrapping_sub(1), p.0.wrapping_add(1)]).chain([0, u16::MAX]).collect();
            for &t in &ts {
                prop_assert_eq!(fast.above(t), first.above(t));
                prop_assert_eq!(last.above(t), first.above(t));
            }
            for b in 0..=total + 1 {
                prop_assert_eq!(fast.lowest(b), first.lowest(b));
                prop_assert_eq!(last.lowest(b), first.lowest(b));
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn worth_turns_where_flip_says_anywhere(
            removed in 0f32..1e9,
            scale in 1e-6f64..1e6,
            len in 1u32..1 << 20,
        ) {
            turns_at_flip(removed, scale, len)?;
        }
    }
}
