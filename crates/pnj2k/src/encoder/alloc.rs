//! Rate allocation: which coding passes each quality layer takes, and the
//! packets that carry them.
//!
//! Each code-block's passes are cut at the points of its hull. A layer
//! takes, from every block, the passes up to its last point whose slope
//! lies above the layer's threshold; thresholds never rise from one layer
//! to the next. The threshold of each layer in turn is searched for so
//! that the codestream up to the end of the layer's packets, the main and
//! tile-part headers and every packet header counted (the tag trees and
//! length codes run as they will be written, empty packets included),
//! lands within a tolerance below the layer's size. A layer that even
//! empty packets overshoot takes no passes.

use super::packets::{BitWriter, TagTree, UNKNOWN, bit_len};
use super::params::EncodeParams;
use super::write::{self, Header};
use super::{Coded, log_slope};
use crate::Error;
use crate::codestream::block_style;
use crate::tier2::segment_end;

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

/// Everything the packets change: each block's state and each band's
/// trees.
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
    /// Every packet's bytes, in progression order, and their lengths.
    packets: Vec<u8>,
    lens: Vec<u32>,
    /// The codeword bytes a packet's body takes from each block it holds.
    spans: Vec<(usize, usize)>,
    /// Under bypass, the passes and bytes of each codeword segment a
    /// block's contribution reaches into.
    pieces: Vec<(u32, u32)>,
    /// The hull points each block takes whatever the threshold: those the
    /// fill after each layer's search added.
    forced: Vec<u8>,
    candidates: Vec<(u16, u32)>,
}

/// The fraction of a layer's bytes above its headers that a search may
/// leave unused.
const TOLERANCE: f64 = 0.002;

impl Allocator {
    /// Allocates `coded`'s passes to layers of `targets` and writes the
    /// codestream into `out`.
    pub(crate) fn run(
        &mut self,
        coded: &Coded,
        targets: &[Option<u32>],
        params: &EncodeParams,
        header: &Header<'_>,
        out: &mut Vec<u8>,
    ) -> Result<Done, Error> {
        let layers = targets.len() as u16;
        out.clear();
        write::main_header(out, header, coded, layers);
        let main = out.len();
        // With packet lengths, the tile-part header grows with the packets
        // it describes: allocate, measure it, and allocate again until it
        // fits what was allowed for it.
        let mut plt_guess = if params.plt {
            write::plt_len(&vec![1; packet_count(coded, layers)])
        } else {
            0
        };
        let mut done;
        loop {
            let fixed = main + write::tile_header_len(None) + plt_guess;
            done = self.allocate(coded, targets, fixed);
            if !params.plt {
                break;
            }
            let actual = write::plt_len(&self.lens);
            if actual <= plt_guess {
                break;
            }
            plt_guess = actual;
        }
        let plt = params.plt.then_some(&self.lens[..]);
        write::tile_header(out, plt, self.packets.len())?;
        let header_bytes = out.len() as u64;
        // The allocation counted the PLT it guessed; the bytes it saved
        // were left unused.
        let shift = header_bytes as i64 - (main + write::tile_header_len(None) + plt_guess) as i64;
        for e in &mut done.ends {
            *e = (*e as i64 + shift) as u64;
        }
        out.extend_from_slice(&self.packets);
        out.extend_from_slice(&[0xFF, 0xD9]);
        if let Some(last) = done.ends.last_mut() {
            *last += 2;
        }
        done.plt_bytes = plt.map_or(0, |l| write::plt_len(l) as u64);
        done.header_bytes = header_bytes;
        Ok(done)
    }

    /// Chooses every layer's threshold, leaving the packets in
    /// `self.packets`. `fixed` bytes precede the first packet.
    fn allocate(&mut self, coded: &Coded, targets: &[Option<u32>], fixed: usize) -> Done {
        self.reset(coded);
        self.packets.clear();
        self.lens.clear();
        let mut done = Done::default();
        let mut end = fixed;
        let mut prev = u16::MAX;
        let last = targets.len() - 1;
        for (l, target) in targets.iter().enumerate() {
            // The codestream's last two bytes, EOC, count against the last
            // layer.
            let eoc = if l == last { 2 } else { 0 };
            let t = match target {
                None => 0,
                Some(target) => {
                    let room = *target as i64 - (end + eoc) as i64;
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
        for (i, b) in coded.blocks.iter().enumerate() {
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
            let points = coded.points(&coded.blocks[i]);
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

    /// Lays out the trees and block states for the first layer.
    fn reset(&mut self, coded: &Coded) {
        self.forced.clear();
        self.forced.resize(coded.blocks.len(), 0);
        let st = &mut self.committed;
        st.sent.clear();
        st.sent.resize(coded.blocks.len(), Sent::default());
        st.inclusion.clear();
        st.zero_planes.clear();
        for band in &coded.bands {
            st.inclusion.push(TagTree::new(band.bw, band.bh, UNKNOWN));
            let mut zp = TagTree::new(band.bw, band.bh, UNKNOWN);
            for y in 0..band.bh {
                for x in 0..band.bw {
                    let b = &coded.blocks[(band.blocks + y * band.bw + x) as usize];
                    if b.planes > 0 {
                        zp.lower(x, y, u32::from(band.mb - b.planes));
                    }
                }
            }
            st.zero_planes.push(zp);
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
        for r in 0..=usize::from(coded.levels) {
            for c in 0..usize::from(coded.comps) {
                bytes += self.packet(coded, &mut st, l, t, c, r, commit);
            }
        }
        if commit {
            std::mem::swap(&mut st, &mut self.committed);
        }
        self.trial = st;
        bytes
    }

    /// Writes (or sizes) the packet of layer `l`, component `c` and
    /// resolution `r` at threshold `t`, giving its bytes.
    #[allow(clippy::too_many_arguments)]
    fn packet(
        &mut self,
        coded: &Coded,
        st: &mut State,
        l: u16,
        t: u16,
        c: usize,
        r: usize,
        commit: bool,
    ) -> usize {
        let (first, bands) = coded.res(c, r);
        let bits = &mut self.bits;
        let spans = &mut self.spans;
        let pieces = &mut self.pieces;
        bits.clear();
        spans.clear();
        // What each block takes, and whether any takes anything.
        let mut any = false;
        for (k, band) in bands.iter().enumerate() {
            for y in 0..band.bh {
                for x in 0..band.bw {
                    let i = (band.blocks + y * band.bw + x) as usize;
                    let (passes, _) = take(coded, &self.forced, i, t);
                    if passes > st.sent[i].passes {
                        any = true;
                        if st.sent[i].passes == 0 {
                            st.inclusion[first + k].lower(x, y, u32::from(l));
                        }
                    }
                }
            }
        }
        if !any {
            bits.put(0);
            bits.finish();
            let n = bits.out.len();
            if commit {
                self.packets.extend_from_slice(&bits.out);
                self.lens.push(n as u32);
            }
            return n;
        }
        bits.put(1);
        let mut body = 0usize;
        for (k, band) in bands.iter().enumerate() {
            for y in 0..band.bh {
                for x in 0..band.bw {
                    let i = (band.blocks + y * band.bw + x) as usize;
                    let (passes, len) = take(coded, &self.forced, i, t);
                    let sent = st.sent[i];
                    let new = passes.saturating_sub(sent.passes);
                    if sent.passes == 0 {
                        st.inclusion[first + k].encode(bits, x, y, u32::from(l) + 1);
                        if new == 0 {
                            continue;
                        }
                        st.zero_planes[first + k].encode(bits, x, y, u32::MAX);
                    } else {
                        bits.put(u32::from(new > 0));
                        if new == 0 {
                            continue;
                        }
                    }
                    let new = u32::from(new);
                    bits.passes(new);
                    let bytes = len - sent.len;
                    // The contribution's codeword segments: under bypass
                    // each it reaches into has a length of its own
                    // (B.10.7.2), else it has one.
                    pieces.clear();
                    if coded.bypass {
                        let lens = &coded.lens[coded.blocks[i].lens as usize..];
                        let (mut done, mut at) = (u32::from(sent.passes), sent.len);
                        while done < u32::from(passes) {
                            let end = segment_end(block_style::BYPASS, done);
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
                    let data = coded.blocks[i].data;
                    spans.push((data + sent.len as usize, data + len as usize));
                    body += bytes as usize;
                }
            }
        }
        bits.finish();
        let n = bits.out.len() + body;
        if commit {
            self.packets.extend_from_slice(&bits.out);
            for &(a, b) in spans.iter() {
                self.packets.extend_from_slice(&coded.data[a..b]);
            }
            self.lens.push(n as u32);
        }
        n
    }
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

/// The passes and bytes block `i` takes at threshold `t`.
fn take(coded: &Coded, forced: &[u8], i: usize, t: u16) -> (u8, u32) {
    let points = coded.points(&coded.blocks[i]);
    match taken(points, forced[i], t) {
        0 => (0, 0),
        k => (points[k - 1].passes, points[k - 1].len),
    }
}

/// The packets a codestream of `layers` layers has.
fn packet_count(coded: &Coded, layers: u16) -> usize {
    usize::from(layers) * usize::from(coded.comps) * (usize::from(coded.levels) + 1)
}

/// The threshold below which passes add nothing visible: the slope, in
/// squared error per byte, at which a coder spends its bytes when its mean
/// squared error per sample is `mse` (16 ln 2 times the error, from the
/// high-rate slope of 6 dB per bit).
pub(crate) fn visually_lossless(mse: f64) -> u16 {
    log_slope(16.0 * std::f64::consts::LN_2 * mse)
}
