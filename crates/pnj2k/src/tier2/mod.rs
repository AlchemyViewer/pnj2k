//! Tier-2 (T.800 Annex B.9 to B.12): packets, read in their progression,
//! give each code-block its coding passes and the bytes that hold them.
//!
//! A tile's packets are read in order across its tile-parts. Each packet
//! header lists, for every code-block of its precinct, whether the block
//! is included, its zero bit-planes when first included, the passes it
//! gains and their lengths; the bodies that follow hold the bytes. Packet
//! headers come from the packet data itself, or from PPM or PPT marker
//! segments where those hold them.
//!
//! Truncation and damage are handled as `docs/behaviour.md` describes:
//!
//! - A code-block's header state is committed only after its complete
//!   header entry has been read. A truncated entry leaves that state
//!   unchanged. Tag-tree updates remain, but a resumable read logs their
//!   previous states and restores them before retrying with a longer prefix.
//! - Input ending in a packet header, SOP or EPH marker, or body stops
//!   reading of that tile-part. A longer prefix retries the packet. With
//!   PPT, headers and bodies can continue in later tile-parts; exhausting
//!   either while the codestream is truncated also leaves the packet
//!   incomplete.
//! - So does the data of a tile's last tile-part, whole, ending inside a
//!   packet: T.800 B.11 lets the tile's last packet be cut short, its
//!   tile-part's length saying where. In a codestream whole that ends the
//!   tile's reading; while the codestream is truncated, a longer prefix
//!   may bring a later tile-part of the tile, and reads the packet again.
//! - Contributions whose bytes are all present are retained. Of the first
//!   incomplete one, the bytes present are kept, marked cut ([`Cut`]),
//!   where the cut is truncation rather than damage;
//!   every later contribution to that block is dropped, as are passes
//!   beyond the block's bit-plane limit.
//! - Invalid header values, or bodies extending beyond a complete
//!   tile-part a later one of the tile follows, are treated as damage and
//!   stop the tile's reading. If SOP markers are enabled and headers are
//!   not in PPT, reading can resume at a later tile-part's first SOP.
//!   Precincts with missing earlier packets remain unreadable because
//!   their packet-header state is no longer known.
//!
//! Resumable reading logs each packet's changes until the packet is
//! complete. Once an incomplete packet is found, its changes and all later
//! changes remain logged. The current prefix still produces the same result
//! as a fresh read; extending it first rolls back those changes and resumes
//! at the incomplete packet.

mod bits;
mod progression;
mod tagtree;

use std::ops::ControlFlow;

pub(crate) use bits::Bits;
pub(crate) use tagtree::TagTrees;

use crate::codestream::{Codestream, PPM, PPT, Rect, block_style};
use crate::error::{Mark, Warnings};
use crate::tile::{CodeBlock, Contribution, Kind, NONE, Precinct, Tile, TileParams, items};
use crate::{Error, Mode, Warning, limits};
use bits::Bad;
pub(crate) use progression::{Order, Packet, Walk, position_order_off_powers_of_two};
use tagtree::Node;

/// What a transcode's record of a tile's packets ([`Scratch::record`]) sets
/// in the index of a packet's tile-part where the read could not read the
/// packet: a damaged one, and each the read passes over to take up again at
/// a later tile-part's SOP marker segment. A transcode writes each as an
/// empty packet, so that those read after it keep their places, and gives
/// it no contribution, as a decode gives it none.
pub(crate) const LOST: u32 = 1 << 31;

/// The SOP marker (T.800 A.8.1), which begins a six-byte segment.
const SOP: [u8; 2] = [0xFF, 0x91];
/// The EPH marker (T.800 A.8.2).
const EPH: [u8; 2] = [0xFF, 0x92];

/// Whether `rest`, fewer bytes than a marker segment takes, is where the
/// data ends inside `marker`'s segment: it is empty or begins as `marker`
/// does.
fn marker_prefix(rest: &[u8], marker: [u8; 2]) -> bool {
    marker.starts_with(&rest[..rest.len().min(2)])
}

/// Whether `len` bytes from `pos` lie within `end`, measured as the room
/// left rather than as `pos + len`, which can wrap where `usize` is 32
/// bits.
fn fits(pos: usize, len: usize, end: usize) -> bool {
    end.checked_sub(pos).is_some_and(|room| len <= room)
}

/// One past the last pass of the codeword segment holding pass `p` (T.800
/// Table D.9); `u32::MAX` when passes are not terminated. For an HT
/// code-block, from its first HT cleanup pass on (T.814 B.2): a cleanup
/// pass, every third, is a segment of its own, and the two passes after it
/// share one.
pub(crate) fn segment_end(style: u8, p: u32) -> u32 {
    if style & block_style::HT != 0 {
        if p % 3 == 1 { p + 2 } else { p + 1 }
    } else if style & block_style::TERMALL != 0 {
        p + 1
    } else if style & block_style::BYPASS != 0 {
        if p < 10 {
            10
        } else if (p - 10).is_multiple_of(3) {
            p + 2
        } else {
            p + 1
        }
    } else {
        u32::MAX
    }
}

/// Which code-blocks' data a decode keeps: components and the resolutions
/// up to a limit for each, and layers up to a count.
pub(crate) struct Keep<'k> {
    /// The highest resolution kept for each component, or `None` for a
    /// component whose data is not needed.
    pub(crate) resolutions: &'k [Option<u8>],
    /// Layers kept; a contribution from a later layer closes its
    /// code-block.
    pub(crate) layers: u16,
    /// Where a read for a decode that discards this many levels stops: at
    /// the packet after the last of every component's resolutions up to
    /// its levels less this many, the components the decode leaves out
    /// among them, so that what the data holds of those resolutions is
    /// counted whole. What comes after it is no part of such a decode.
    /// `None` reads every packet, as a resumable read always does.
    pub(crate) stop: Option<u8>,
}

/// A T.800 code-block's contribution that the end of the data, or of its
/// tile (B.11), cuts short, which the read keeps, marked
/// [`Contribution::cut`]: its code-block, the passes its packet header
/// counts, the bytes the data holds of it, and its layer.
#[derive(Clone, Debug)]
struct Cut {
    block: u32,
    passes: u32,
    range: std::ops::Range<usize>,
    layer: u16,
}

/// One code-block's entry in a packet header.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// The code-block's index in [`Tile::blocks`].
    block: u32,
    /// Where its (passes, byte length) pairs start in [`Scratch::lens`],
    /// one pair per codeword segment it adds to.
    lens: u32,
    /// How many pairs it has.
    count: u32,
    /// The most coding passes the code-block's bit-planes allow (T.800
    /// D.1): its data past them is never decoded.
    max_passes: u32,
    /// Whether its first pair holds the code-block's first bytes, in a
    /// length that left it of [either](Kind::Either) kind.
    either: bool,
}

/// A code-block a packet header includes, and its leaf in its precinct's
/// zero bit-plane tree.
#[derive(Clone, Copy, Debug)]
struct Included {
    /// The code-block's index in [`Tile::blocks`].
    block: u32,
    /// The tree, and the leaf's column and row in it.
    tree: u32,
    x: u32,
    y: u32,
    /// Its subband's magnitude bit-planes, Mb (T.800 E.1.1.1).
    mb: i32,
}

/// How to handle a packet while resynchronising after damage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Resync {
    /// Resume reading at this packet.
    Read,
    /// Skip this packet because it precedes the resynchronisation point.
    Skip,
    /// Wait for more data to locate a resynchronisation point.
    Wait,
    /// No resynchronisation point is available; stop reading this tile.
    End,
}

/// What follows a packet header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Eph {
    /// The coding style promises no EPH marker.
    Unpromised,
    /// The EPH marker the coding style promises.
    Found,
    /// The data or packed headers end where the marker would be.
    Cut,
    /// Something other than the marker.
    Missing,
}

/// A change a packet made, as the state before it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Change {
    /// A tag-tree node, by its index in the tile's [`TagTrees`], and its
    /// state before.
    Node(u32, Node),
    /// A code-block, by its index in [`Tile::blocks`], and its state
    /// before.
    Block(u32, CodeBlock),
    /// A precinct, by its index in [`Tile::precincts`], and its state
    /// before.
    Precinct(u32, Precinct),
    /// A precinct, by its index in [`Tile::precincts`], marked as one whose
    /// later headers cannot be read.
    Broken(u32),
}

/// Where packet headers come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Headers {
    /// From the packet data, before each body.
    Inline,
    /// From PPM, one run per tile-part.
    PerPart,
    /// From PPT, one run per tile.
    PerTile,
}

/// A place in a tile's packet data: a tile-part, a byte in the data, and a
/// byte in the packed headers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct At {
    part: usize,
    pos: usize,
    packed_pos: usize,
}

/// A tile-part's packet data in the data read.
#[derive(Clone, Copy, Debug)]
struct Part {
    start: usize,
    /// Where its data ends: where its length says, or the data's end.
    end: usize,
    /// Whether all the data its length claims is present.
    whole: bool,
}

/// Working memory a decoder keeps for reading packets.
#[derive(Debug, Default)]
pub(crate) struct Scratch {
    parts: Vec<Part>,
    packed: Vec<u8>,
    entries: Vec<Entry>,
    lens: Vec<(u32, u32)>,
    walk: progression::Walk,
    log: Vec<Change>,
    /// The layout bytes of the tiles read resumably with this scratch, by
    /// tile, as their last read found them, and their sum: one codestream
    /// keeps every such tile, so the limit bounds them together.
    held: Vec<u64>,
    held_total: u64,
    /// Where set, the most bytes a tile's layout may come to as its packets
    /// are read, where that is less than the codestream's limit: a tile
    /// decoded beside others, each with a share of the limit.
    pub(crate) layout_share: Option<u64>,
    /// Where asked for, for each layer, the furthest byte at which a
    /// precinct's packet of that layer, read whole, ends.
    pub(crate) ends: Option<Vec<usize>>,
    /// Where each run of the packed headers came from: its first byte in
    /// them and in the data.
    packed_from: Vec<(usize, usize)>,
    /// Packets the reader has been asked to read.
    #[cfg(test)]
    packets: usize,
    /// Where set, each packet whose header was read, in the order read,
    /// with the index among the tile's tile-parts of the one it was read
    /// from: what a transcode writes again, packet for packet. A packet the
    /// read could not read after damage is among them, [`LOST`] set in its
    /// index.
    pub(crate) record: Option<Vec<(Packet, u32)>>,
}

impl Scratch {
    pub(crate) fn held_bytes(&self) -> u64 {
        use crate::limits::held;
        held(&self.parts)
            + held(&self.packed)
            + held(&self.entries)
            + held(&self.lens)
            + self.walk.held_bytes()
            + held(&self.log)
            + held(&self.held)
            + self.ends.as_ref().map_or(0, held)
            + held(&self.packed_from)
            + self.record.as_ref().map_or(0, held)
    }

    /// Counts the layouts of the tiles a codestream keeps from a shorter
    /// prefix's read, `layouts` the bytes of each by tile, so that the
    /// limit bounds them with those of the tiles read again before them.
    pub(crate) fn hold(&mut self, layouts: impl Iterator<Item = u64>) {
        self.held.clear();
        self.held.extend(layouts);
        self.held_total = self.held.iter().fold(0, |sum, &h| sum.saturating_add(h));
    }

    /// The bytes of the layouts held of the tiles other than `t`, as a read
    /// begins and as a tile's contributions grow beside them.
    fn others(&self, t: usize) -> u64 {
        self.held.get(t).map_or(0, |&h| self.held_total - h)
    }

    /// Counts tile `t`'s layout no longer, as it is given up; gives the
    /// bytes of the other tiles' layouts.
    pub(crate) fn release(&mut self, t: usize) -> u64 {
        if let Some(h) = self.held.get_mut(t) {
            self.held_total -= std::mem::take(h);
        }
        self.held_total
    }
}

/// The refusal of a tile's layout in what `others`, the bytes of the other
/// tiles' layouts, leave of `limit`, as one of all the layouts together
/// where the tile's alone is within the limit. Any other refusal, such as
/// one of the tile's precincts or code-blocks past their limit, is the
/// tile's alone, whatever the other tiles hold.
pub(crate) fn across_tiles(e: Error, others: u64, limit: u64) -> Error {
    match e {
        Error::LimitExceeded {
            what: "layout bytes in a tile",
            value,
            ..
        } if others > 0 && value <= limit => Error::LimitExceeded {
            what: "layout bytes across tiles",
            value: others.saturating_add(value),
            limit,
        },
        e => e,
    }
}

/// Where a resumable read stopped: the tile-part, byte and packed-header
/// position to read on from, and the changes made from the packet there
/// on, to put back before reading again from it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Resume {
    at: At,
    undo: Vec<Change>,
    /// The contributions and warnings there were before the packet `at`
    /// names, or at the end of the read where none was cut.
    contributions: usize,
    warnings: Mark,
    /// Whether every packet of the tile has been read, or damage ended the
    /// tile's reading.
    pub(crate) done: bool,
    /// Whether damage left reading to take up again at the SOP marker
    /// segment that begins the tile-part `at` names, or a later one.
    lost: bool,
    /// While `lost`, the bytes passed over since the damage.
    passed: usize,
    /// While `lost`, the last tile-part `passed` counts, and where its data
    /// ended then.
    counted: Option<(usize, usize)>,
    /// Where the reads so far found packet headers, and the tile's PPT
    /// segments: a longer prefix that finds them elsewhere, or other PPT
    /// segments before those, reads the tile again from its start.
    headers: Option<Headers>,
    ppt: Vec<std::ops::Range<usize>>,
    /// For each number of discarded levels from one up, where a read for a
    /// decode that discards that many stops ([`Keep::stop`]), once the
    /// reads so far have given the first packet past the last it counts:
    /// how many warnings came before that packet.
    stops: [Option<u32>; MOST_LEVELS],
    /// The first byte of tile-part data the reads so far left behind them
    /// unread ([`Reader::unread`]).
    unread: Option<usize>,
    /// Where the reads so far stopped, a tile-part and a byte in its data,
    /// where they gave every packet, or every one the data and packed
    /// headers held, with no damage: once the codestream is whole and
    /// brings no more of the tile, what its tile-parts hold past it is no
    /// packet's.
    walked: Option<(usize, usize)>,
}

impl Resume {
    /// Puts back what the packet `at` names, and those after it, changed.
    fn undo(&mut self, tile: &mut Tile) {
        for change in self.undo.drain(..).rev() {
            match change {
                Change::Node(i, n) => tile.tags.restore(i, n),
                Change::Block(i, b) => {
                    tile.blocks[i as usize] = b;
                    if b.last != NONE {
                        tile.contributions[b.last as usize].next = NONE;
                    }
                }
                Change::Precinct(i, p) => tile.precincts[i as usize] = p,
                Change::Broken(i) => tile.set_broken(i, false),
            }
        }
        tile.contributions.truncate(self.contributions);
    }
}

/// Every tile's packets, of every layer and resolution, read resumably by
/// `Codestream::extend`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Packets {
    /// The length of the data read.
    pub(crate) len: usize,
    /// Each tile's, by index, where the tile has a tile-part.
    pub(crate) tiles: Vec<Option<Box<TilePackets>>>,
    /// The working memory the read left, for the next.
    pub(crate) spare: Spare,
}

/// Working memory a read of every tile's packets leaves for the next, as a
/// codestream is extended prefix by prefix: the packet reader's, and the
/// lists made for each tile. A read takes it in place of allocating its
/// own and holds nothing in it that the read before left; a clone of the
/// packets takes none of it.
#[derive(Debug, Default)]
pub(crate) struct Spare {
    pub(crate) scratch: Scratch,
    /// The start and claimed end of each of a tile's tile-parts.
    pub(crate) parts: Vec<(usize, usize)>,
    /// Each component's resolutions to keep, all of them.
    pub(crate) resolutions: Vec<Option<u8>>,
    /// Each component's code-block style.
    pub(crate) styles: Vec<u8>,
}

impl Clone for Spare {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// One tile's packets: its code-blocks' contributions from every layer and
/// resolution, where reading stopped, and what it warned of.
#[derive(Clone, Debug, Default)]
pub(crate) struct TilePackets {
    /// The tile, laid out, with its code-blocks' Tier-2 state and
    /// contributions.
    pub(crate) tile: Tile,
    /// Where the reads so far stopped.
    pub(crate) resume: Resume,
    /// What the reads so far warned of.
    pub(crate) warnings: Vec<Warning>,
    /// The start and claimed end of each tile-part read, to tell whether a
    /// longer prefix still holds the same tile-parts.
    pub(crate) parts: Vec<(usize, usize)>,
}

impl TilePackets {
    /// Where a read for a decode that discards `reduce` levels, which stops
    /// at the first packet past the last of the resolutions it counts
    /// ([`Keep::stop`]), stops in these packets: how many of their warnings
    /// came before it. `None` where the reads so far gave no packet past
    /// it, so that such a read reads all they read.
    pub(crate) fn stop(&self, reduce: u8) -> Option<usize> {
        // A read for more discards than any tile-component has levels
        // counts resolution 0 alone, as one for that many does.
        let top = self.tile.comps.iter().map(|c| c.levels).max().unwrap_or(0);
        let r = usize::from(reduce.min(top));
        let at = self.resume.stops.get(r.checked_sub(1)?)?;
        at.map(|w| w as usize)
    }
}

/// The most decomposition levels a tile-component has (T.800 Table A.15),
/// as the parse holds it to.
const MOST_LEVELS: usize = 32;

/// The most bit-planes a code-block codes: its subband's Mb, at most 37
/// (T.800 E-2, of 3 guard bits and a 5-bit exponent), and a region of
/// interest's shift, at most 255 (Table A.26, Annex H). Zero bit-planes
/// as many leave it none.
const MOST_PLANES: u32 = 37 + 255;

/// Where reads for decodes that discard levels stop ([`Keep::stop`]), as a
/// resumable read, which reads every packet, finds them. Such a read for
/// `r` discards stops at the first packet the walk gives once it has given
/// every packet of each component's resolutions up to its levels less `r`:
/// it warns of what came before that packet alone, and none from there on
/// is read whole.
#[derive(Clone, Copy, Debug)]
struct Stops {
    /// The tile-components' most levels.
    top: usize,
    /// For each number of discards `d`, the packets the walk has still to
    /// give that reads for up to `d` discards count and reads for more do
    /// not: of each component, those of its resolution at its levels less
    /// `d`; and at `top`, those of resolution 0, which every read counts.
    left: [u64; MOST_LEVELS + 1],
    /// The most discards whose reads count packets still to come, or 0.
    open: usize,
    /// The fewest discards whose reads have been found to stop, as have all
    /// those for more; `top + 1` where none has.
    found: usize,
    /// For each number of discards from 1 up, where its read stops: the
    /// warnings before the first packet past the last it counts.
    at: [Option<u32>; MOST_LEVELS],
}

impl Stops {
    /// Counts the packets of `layers` layers that `tile`'s walk has still
    /// to give, and drops from `at` where the reads that count some of them
    /// stop: whatever was found past their packets has been undone. `None`
    /// where no tile-component has levels to discard.
    fn new(tile: &Tile, layers: u16, at: &mut [Option<u32>; MOST_LEVELS]) -> Option<Self> {
        let top = tile.comps.iter().map(|c| usize::from(c.levels)).max()?;
        if top == 0 || top > MOST_LEVELS {
            return None;
        }
        let mut left = [0u64; MOST_LEVELS + 1];
        for (c, tc) in tile.comps.iter().enumerate() {
            for (r, rr) in tile.comp_resolutions(c).iter().enumerate() {
                let d = if r == 0 {
                    top
                } else {
                    usize::from(tc.levels).saturating_sub(r)
                };
                for p in tile.res_precincts(rr) {
                    left[d] += u64::from(layers.saturating_sub(p.visited));
                }
            }
        }
        let open = (1..=top).rev().find(|&d| left[d] > 0).unwrap_or(0);
        at[..open].fill(None);
        let found = (1..=top)
            .rev()
            .take_while(|&r| at[r - 1].is_some())
            .last()
            .unwrap_or(top + 1);
        Some(Self {
            top,
            left,
            open,
            found,
            at: *at,
        })
    }

    /// Counts a packet the walk gives, of resolution `res` of a
    /// tile-component of `levels` levels, with `warned` warnings recorded
    /// before it: it lies past the last packet that the reads for more
    /// discards than [`open`](Self::open) count.
    fn given(&mut self, res: u8, levels: u8, warned: usize) {
        if self.open + 1 < self.found {
            let warned = u32::try_from(warned).unwrap_or(u32::MAX);
            self.at[self.open..self.found - 1].fill(Some(warned));
            self.found = self.open + 1;
        }
        let d = if res == 0 {
            self.top
        } else {
            usize::from(levels.saturating_sub(res))
        };
        self.left[d] = self.left[d].saturating_sub(1);
        while self.open > 0 && self.left[self.open] == 0 {
            self.open -= 1;
        }
    }
}

/// Reads one tile's packets as its walk gives them.
struct Reader<'a, 'w> {
    cs: &'a Codestream,
    data: &'a [u8],
    /// The tile's index.
    tile: u32,
    /// Whether the coding style allows SOP marker segments, and promises
    /// EPH markers.
    sop: bool,
    eph: bool,
    /// The tile-part being read, as an index into the scratch's parts.
    part: usize,
    /// The next byte of packet data to read.
    pos: usize,
    headers: Headers,
    /// The next byte of the packed headers to read, under PPM or PPT.
    packed_pos: usize,
    params: &'a TileParams,
    styles: &'a [u8],
    keep: &'a Keep<'a>,
    s: &'a mut Scratch,
    w: &'w mut Warnings,
    error: Option<Error>,
    /// Whether the data ends before the codestream does, so that a longer
    /// prefix may bring more tile-parts of the tile.
    truncated: bool,
    /// Whether changes are logged.
    logging: bool,
    /// Whether the header being read gives a code-block more coding passes
    /// than its bit-planes allow.
    too_many_passes: bool,
    /// Whether the header being read gives an HT code-block passes past
    /// its first HT set.
    past_first_set: bool,
    /// Where a longer prefix reads again from: the start of the first
    /// packet the data's end cut short, or of the packet the walk stopped
    /// at for more data. From there every change stays logged.
    reread: Option<At>,
    /// The contributions there were before the packet being read, or
    /// before the one `reread` names.
    contributions_before: usize,
    /// The warnings there were before the packet being read, or before the
    /// one `reread` names.
    warnings_before: Mark,
    /// The sequence number of the next packet the walk gives: how many it
    /// has given before, which an SOP marker segment's Nsop counts modulo
    /// 65536 (T.800 A.8.1).
    seq: u64,
    /// Whether damage, or the end of the tile's data inside its last packet
    /// (T.800 B.11), ended the tile's reading, for every longer prefix too.
    ended: bool,
    /// Whether damage left reading to take up again at a later tile-part's
    /// SOP marker segment.
    lost: bool,
    /// While `lost`, the Nsop of the SOP marker segment found to take up
    /// again at.
    target: Option<u16>,
    /// While `lost`, the bytes of packet data and packed headers passed
    /// over since the damage, from the damaged packet's start. Every
    /// packet passed over takes at least one of them, which bounds how
    /// far an SOP marker segment may move the walk on.
    passed: usize,
    /// While `lost`, the last tile-part `passed` counts, and where its data
    /// ended: the only one a longer prefix can lengthen, the last there was.
    counted: Option<(usize, usize)>,
    /// While `lost`, the tile-part a longer prefix is to bring before
    /// reading can take up again.
    wait: usize,
    /// The packets still to come of the resolutions [`Keep::stop`] names,
    /// the walk stopping at the packet after their last; `None` where it
    /// reads every packet.
    left: Option<u64>,
    /// Where a resumable read finds that reads for decodes discarding
    /// levels stop.
    stops: Option<&'w mut Stops>,
    /// Whether the walk stopped at a packet of which the tile's data and
    /// packed headers hold nothing: in a codestream whole, the packets
    /// left are dropped (T.800 B.11).
    drained: bool,
    /// The first byte of a tile-part's data that a move to the next left
    /// unread, its packed headers (PPM) run out first.
    unread: Option<usize>,
}

/// Reads tile `t`'s packets from `data` into `tile`'s code-blocks, keeping
/// the contributions `keep` names.
///
/// `cs` is a parse of `data`, `rect` and `p` are tile `t`'s area and
/// coding parameters, and `styles` holds each component's code-block
/// style. Without `resume`, `tile` is laid out for them and holds no
/// packets yet. With `resume`, reading is resumable: `tile` and `w` are
/// those the reads with the same `resume` left, or a fresh layout with
/// `Resume::default()`; `resume` says where the last read, of a shorter
/// prefix of the same data, stopped, and on return where this one did;
/// and `w` holds what the reads so far warned of. A parse of the longer
/// prefix that puts the tile's packet headers elsewhere lays the tile out
/// again and reads it from its start.
///
/// With `resume`, the layouts of every tile read with `s` are held to the
/// limits together.
#[expect(
    clippy::too_many_arguments,
    reason = "a decode's inputs and running state, grouped by no other call"
)]
pub(crate) fn read(
    cs: &Codestream,
    data: &[u8],
    t: u32,
    rect: Rect,
    p: &TileParams,
    tile: &mut Tile,
    keep: &Keep<'_>,
    styles: &[u8],
    w: &mut Warnings,
    s: &mut Scratch,
    mut resume: Option<&mut Resume>,
) -> Result<(), Error> {
    let _parse = crate::timing::scope(crate::timing::Stage::Parse);
    let Some(ct) = cs.tiles[t as usize].as_deref() else {
        return Ok(());
    };
    s.parts.clear();
    for &i in &ct.parts {
        let tp = &cs.tile_parts[i as usize];
        let end = tp.claimed_end.min(data.len());
        s.parts.push(Part {
            start: tp.data_start.min(end),
            end,
            whole: end == tp.claimed_end,
        });
    }
    let headers = if !cs.ppm.is_empty() {
        Headers::PerPart
    } else if !ct.ppt.is_empty() {
        Headers::PerTile
    } else {
        Headers::Inline
    };
    let mut at = At {
        part: 0,
        pos: s.parts.first().map_or(0, |p| p.start),
        packed_pos: 0,
    };
    let (mut lost, mut passed, mut counted) = (false, 0, None);
    let mut unread = None;
    let mut stops = None;
    if let Some(r) = resume.as_deref_mut() {
        let ppt = ct.ppt.iter().map(|(_, range)| range);
        if r.headers.is_some_and(|h| h != headers) || !r.ppt.iter().eq(ppt.take(r.ppt.len())) {
            // Again from its start, in what the other tiles' layouts leave
            // of the limit.
            let limit = cs.limits.max_layout_bytes;
            let others = s.others(t as usize);
            tile.layout_within(cs, rect, p, limit.saturating_sub(others))
                .map_err(|e| across_tiles(e, others, limit))?;
            w.truncate(Mark::default());
            *r = Resume::default();
        }
        let held = tile.layout_bytes();
        let t = t as usize;
        if s.held.len() <= t {
            s.held.resize(t + 1, 0);
        }
        s.held_total = s.held_total - s.held[t] + held;
        s.held[t] = held;
        let limit = cs.limits.max_layout_bytes;
        limits::check("layout bytes across tiles", s.held_total, limit)?;
        if r.done {
            // Once the codestream is whole, the data its tile-parts hold
            // past a walk that gave every packet of a prefix, which a read
            // of it whole warns of.
            if let Some((part, pos)) = r.walked.filter(|_| !cs.truncated)
                && let Some(offset) = trailing_at(&s.parts, part, pos, r.unread)
            {
                w.push(Warning::TrailingPacketData { offset })?;
                r.warnings = w.mark();
            }
            return Ok(());
        }
        r.undo(tile);
        unread = r.unread;
        w.truncate(r.warnings);
        stops = Stops::new(tile, p.layers, &mut r.stops);
        (lost, passed) = (r.lost, r.passed);
        // The bytes a longer prefix adds to the last tile-part passed over
        // are passed over too.
        if let Some((part, end)) = r.counted.filter(|&(part, _)| part < s.parts.len()) {
            let now = s.parts[part].end;
            passed += now.saturating_sub(end);
            counted = Some((part, now));
        }
        if r.at.part < s.parts.len() {
            at = At {
                pos: r.at.pos.max(s.parts[r.at.part].start),
                ..r.at
            };
        } else if r.at.part > 0 {
            // A tile-part that had not yet begun: start there, PPT's
            // headers, which run through the tile, where they were.
            at = At {
                part: r.at.part,
                packed_pos: if headers == Headers::PerTile {
                    r.at.packed_pos
                } else {
                    0
                },
                ..At::default()
            };
        }
    }
    if at.part >= s.parts.len() {
        if let Some(r) = resume {
            r.at.part = at.part;
            // Nothing new of the tile: once the codestream is whole, the
            // data past where its reading stopped, as for a walk done.
            if let Some((part, pos)) = r.walked.filter(|_| !cs.truncated)
                && let Some(offset) = trailing_at(&s.parts, part, pos, r.unread)
            {
                w.push(Warning::TrailingPacketData { offset })?;
                r.warnings = w.mark();
            }
        }
        return Ok(());
    }
    s.packed.clear();
    s.packed_from.clear();
    match headers {
        Headers::PerPart => {
            let i = ct.parts[at.part];
            gather(data, &cs.tile_parts[i as usize].ppm, s);
        }
        Headers::PerTile => {
            for (_, r) in &ct.ppt {
                gather(data, std::slice::from_ref(r), s);
            }
        }
        Headers::Inline => {}
    }
    // Where layers' ends are asked for, the tile's first tile-part's header
    // too: without it the tile holds no layer.
    if let (Some(ends), Some(first)) = (&mut s.ends, s.parts.first()) {
        if ends.is_empty() {
            ends.push(0);
        }
        ends[0] = ends[0].max(first.start);
    }
    // The walk takes no more volumes than the limit allows.
    let max_volumes = usize::try_from(cs.limits.max_progression_volumes).unwrap_or(usize::MAX);
    let limited = p.pocs.len() > max_volumes;
    if limited {
        w.push(Warning::TooManyVolumes { tile: t })?;
    }
    // RPCL and PCRL step through the reference grid by each component's
    // sample separations, which they hold to powers of two (B.12.1.3,
    // B.12.1.4); the walk follows B.12's loops whatever they are.
    let components = &cs.siz.components;
    if progression::position_order_off_powers_of_two(
        components,
        p.progression,
        &p.pocs,
        max_volumes,
    ) {
        w.push(Warning::ProgressionSampling { tile: t })?;
    }
    let strict = w.mode() == Mode::Strict;
    let mut r = Reader {
        cs,
        data,
        tile: t,
        sop: p.sop,
        eph: p.eph,
        part: at.part,
        pos: at.pos,
        headers,
        packed_pos: at.packed_pos,
        params: p,
        styles,
        keep,
        s,
        w,
        error: None,
        truncated: cs.truncated,
        logging: resume.is_some(),
        too_many_passes: false,
        past_first_set: false,
        reread: None,
        contributions_before: 0,
        warnings_before: Mark::default(),
        seq: tile.precincts.iter().map(|p| u64::from(p.visited)).sum(),
        ended: false,
        lost,
        target: None,
        passed,
        counted,
        wait: 0,
        left: keep
            .stop
            .filter(|_| resume.is_none())
            .map(|reduce| packets_up_to(tile, reduce, p.layers)),
        stops: stops.as_mut(),
        drained: false,
        unread,
    };
    let mut walk = std::mem::take(&mut r.s.walk);
    let mut order = Order::new(
        rect,
        p.layers,
        p.progression,
        &p.pocs,
        max_volumes,
        &mut walk,
    );
    // Strict mode's checks are a reader of their own, so that lenient
    // mode's reads none of their code.
    let walked = if strict {
        order.visit(tile, |tile, pkt| r.packet::<true>(pkt, tile))
    } else {
        order.visit(tile, |tile, pkt| r.packet::<false>(pkt, tile))
    };
    r.s.walk = walk;
    // A walk that takes fewer volumes than the tile's POCs give leaves
    // their packets' data unread.
    if (walked.is_continue() || r.drained) && !limited {
        r.trailing();
    }
    if let Some(res) = resume {
        if let Some(stops) = &r.stops {
            res.stops = stops.at;
        }
        res.undo.clear();
        res.headers = Some(headers);
        res.unread = r.unread;
        res.walked = None;
        res.ppt.clear();
        res.ppt
            .extend(ct.ppt.iter().map(|(_, range)| range.clone()));
        if let Some(at) = r.reread {
            // The changes made from the packet to read again on: the log
            // itself, which the next packet read starts anew.
            std::mem::swap(&mut res.undo, &mut r.s.log);
            res.contributions = r.contributions_before;
            res.warnings = r.warnings_before;
            res.at = at;
            res.done = false;
            res.lost = false;
        } else {
            res.contributions = tile.contributions.len();
            res.warnings = r.w.mark();
            res.done = walked.is_continue() || r.ended;
            if (walked.is_continue() || r.drained) && !r.ended && !r.lost && !limited {
                res.walked = Some((r.part, r.pos));
            }
            res.lost = r.lost;
            res.passed = r.passed;
            res.counted = r.counted;
            // On at a later tile-part: PPM's headers are its own, but
            // PPT's run through the tile, and carry on where they were.
            res.at = At {
                part: if r.lost { r.wait } else { r.part + 1 },
                packed_pos: if r.headers == Headers::PerTile {
                    r.packed_pos
                } else {
                    0
                },
                ..At::default()
            };
        }
    }
    match r.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The packets of `layers` layers of each component's resolutions up to its
/// levels less `reduce`, of every precinct the walk visits
/// ([`Order::visit`]): all a read that stops for a decode discarding
/// `reduce` levels reads before it stops ([`Keep::stop`]). The walk gives
/// no packet twice, so once it has given as many of them it has given them
/// all; where progression changes leave some out, it never has, and the
/// read goes on to the end.
fn packets_up_to(t: &Tile, reduce: u8, layers: u16) -> u64 {
    let mut packets = 0u64;
    for tc in &t.comps {
        let full = t.resolutions[(tc.res + u32::from(tc.levels)) as usize];
        if full.pw == 0 || full.ph == 0 {
            continue;
        }
        for r in 0..=tc.levels.saturating_sub(reduce) {
            let rr = t.resolutions[(tc.res + u32::from(r)) as usize];
            if rr.pw > 0 && rr.ph > 0 {
                let precincts = t.res_precincts(&rr).len() as u64;
                packets = packets.saturating_add(precincts.saturating_mul(u64::from(layers)));
            }
        }
    }
    packets
}

/// Appends the bytes of `ranges` that `data` holds to the scratch's packed
/// headers, as one run, noting where each came from.
fn gather(data: &[u8], ranges: &[std::ops::Range<usize>], s: &mut Scratch) {
    for r in ranges {
        if let Some(b) = data.get(r.start..r.end.min(data.len())) {
            s.packed_from.push((s.packed.len(), r.start));
            s.packed.extend_from_slice(b);
        }
    }
}

/// The first byte of tile-part data that no packet holds, of a tile whose
/// tile-parts' data `parts` holds, its reading ended at byte `pos` of
/// tile-part `part` having left `unread` unread before: the rest of that
/// tile-part's data, or the first of a later one's.
fn trailing_at(parts: &[Part], part: usize, pos: usize, unread: Option<usize>) -> Option<usize> {
    let here = parts.get(part).filter(|p| pos < p.end).map(|_| pos);
    let later = parts
        .get(part + 1..)
        .and_then(|p| p.iter().find(|p| p.start < p.end));
    unread.or(here).or(later.map(|p| p.start))
}

/// Where in the data the packed headers' byte before `pos` lies, plus one:
/// the end in the data of packed headers read up to `pos`.
fn packed_end(from: &[(usize, usize)], pos: usize) -> usize {
    let i = from.partition_point(|&(at, _)| at < pos);
    match i.checked_sub(1) {
        Some(i) => from[i].1 + (pos - from[i].0),
        None => 0,
    }
}

/// Where in the data the run that holds the packed headers' byte before
/// `pos` ends, of packed headers `len` bytes long. Under PPT each run is
/// one segment's headers, so that is where the segment ends.
fn run_end(from: &[(usize, usize)], len: usize, pos: usize) -> usize {
    let i = from.partition_point(|&(at, _)| at < pos);
    match i.checked_sub(1) {
        Some(i) => {
            let next = from.get(i + 1).map_or(len, |&(at, _)| at);
            from[i].1 + (next - from[i].0)
        }
        None => 0,
    }
}

impl Reader<'_, '_> {
    fn warn(&mut self, warning: Warning) -> ControlFlow<()> {
        match self.w.push(warning) {
            Ok(()) => ControlFlow::Continue(()),
            Err(e) => {
                self.error = Some(e);
                ControlFlow::Break(())
            }
        }
    }

    fn note(&mut self, change: Change) {
        if self.logging {
            self.s.log.push(change);
        }
    }

    /// Warns of the POC marker segment in the header of the tile's
    /// tile-part of index `part` whose progression gives a packet of an
    /// earlier tile-part.
    #[cold]
    #[inline(never)]
    fn late_progression(&mut self, part: u8) -> ControlFlow<()> {
        let ct = self.cs.tiles[self.tile as usize].as_deref();
        let at = ct.and_then(|t| t.pocs_at.iter().find(|&&(p, _)| p == part));
        self.warn(Warning::MisplacedMarker {
            code: crate::codestream::markers::POC,
            offset: at.map_or(0, |&(_, at)| at),
        })
    }

    /// Warns of the tile's tile-part data that no packet holds, once its
    /// reading has given every packet, or every one its data and packed
    /// headers hold, of a codestream whole: a tile's tile-parts hold its
    /// packets (T.800 B.11). Damage, which ends or loses the tile's
    /// reading, is warned of instead.
    fn trailing(&mut self) {
        if self.truncated || self.ended || self.lost || self.error.is_some() {
            return;
        }
        if let Some(offset) = trailing_at(&self.s.parts, self.part, self.pos, self.unread) {
            let _ = self.warn(Warning::TrailingPacketData { offset });
        }
    }

    /// Moves to the next tile-part, or gives `false` where there is none.
    fn next_part(&mut self) -> bool {
        if self.part + 1 >= self.s.parts.len() {
            return false;
        }
        self.part += 1;
        self.pos = self.s.parts[self.part].start;
        if self.headers == Headers::PerPart {
            let t = self.cs.tiles[self.tile as usize].as_deref();
            let ranges = t
                .map(|t| &self.cs.tile_parts[t.parts[self.part] as usize].ppm)
                .map_or(&[][..], |v| &**v);
            self.s.packed.clear();
            self.s.packed_from.clear();
            gather(self.data, ranges, self.s);
            self.packed_pos = 0;
        }
        true
    }

    /// Ends the current tile-part: nothing more is read from it. Packed
    /// headers end with it, those of the tile-part (PPM) or of the whole
    /// tile (PPT), so that no later packet reads the same header again.
    fn end_part(&mut self) {
        self.pos = self.s.parts[self.part].end;
        if self.headers != Headers::Inline {
            self.packed_pos = self.s.packed.len();
        }
    }

    /// Records `at`, the start of the packet being read, as where a longer
    /// prefix reads again from, unless an earlier packet was recorded.
    fn reread_from(&mut self, at: At) {
        if self.logging && self.reread.is_none() {
            self.reread = Some(at);
        }
    }

    /// Drops the changes logged for a packet, unless a longer prefix is to
    /// read again from an earlier one: from there on every change stays
    /// logged.
    fn forget(&mut self) {
        if self.reread.is_none() {
            self.s.log.clear();
        }
    }

    /// Where the reader is.
    fn at(&self) -> At {
        At {
            part: self.part,
            pos: self.pos,
            packed_pos: self.packed_pos,
        }
    }

    /// Gives back a packet the walk reached but that cannot be read yet,
    /// stopping the walk: a later walk reaches it again. With `reread`, a
    /// longer prefix reads again from there.
    fn give_back(&mut self, tile: &mut Tile, pkt: Packet, reread: Option<At>) -> ControlFlow<()> {
        if let Some(at) = reread {
            self.reread_from(at);
        }
        self.forget();
        tile.precincts[pkt.index as usize].visited -= 1;
        self.seq -= 1;
        ControlFlow::Break(())
    }

    /// The data ends inside the packet that began at `start`: a longer
    /// prefix reads it again, and nothing more of the tile-part is read.
    fn cut_data(&mut self, start: At) -> ControlFlow<()> {
        self.pos = self.s.parts[self.part].end;
        self.reread_from(start);
        ControlFlow::Continue(())
    }

    /// The contribution of `passes` to `entry`'s code-block, of a packet
    /// of layer `layer` whose bodies the data of its tile-part, ending at
    /// `end`, cuts short at the reader, where the read keeps it ([`Cut`]):
    /// of a code-block of T.800's passes under component style `style`, of
    /// its own kind in a tile-component of both ([`CodeBlock::style`]),
    /// that takes more passes, with bytes in the data. Called before the
    /// cut closes the block, and kept only if the read takes the cut for
    /// truncation ([`keep_cut`](Self::keep_cut)).
    fn cut_short(
        &self,
        tile: &Tile,
        entry: Entry,
        style: u8,
        layer: u16,
        passes: u32,
        end: usize,
    ) -> Option<Cut> {
        let cb = &tile.blocks[entry.block as usize];
        let takes = !cb.closed && cb.passes < entry.max_passes && layer < self.keep.layers;
        let part1 = cb.style(style) & block_style::HT == 0;
        (part1 && takes && passes > 0 && self.pos < end).then_some(Cut {
            block: entry.block,
            passes,
            range: self.pos..end,
            layer,
        })
    }

    /// Adds `cut`, the contribution the data's end cut short in the packet
    /// just read, to its code-block, marked as such, where the read takes
    /// the cut for truncation. Its block was noted before it was closed,
    /// so that a longer prefix, which reads the packet again, puts both
    /// back.
    fn keep_cut(&mut self, tile: &mut Tile, cut: Option<Cut>, style: u8) -> ControlFlow<()> {
        if let Some(c) = cut {
            if tile.contributions.len() == tile.contributions.capacity() {
                self.grow_list(tile)?;
            }
            add(tile, c.block, style, c.passes, c.range, c.layer, true);
        }
        ControlFlow::Continue(())
    }

    /// Makes room for more contributions in `tile`'s list, whose capacity
    /// is used up. The list doubles as it grows, counted with the layout
    /// before it does, and with the walk the limit counts beside the
    /// layout as laying it out does, so that a layout kept for the same
    /// tile again fits as it did.
    #[cold]
    #[inline(never)]
    fn grow_list(&mut self, tile: &mut Tile) -> ControlFlow<()> {
        let more = tile.contributions.capacity().max(4);
        let walk = Walk::bytes_for(tile.resolutions.len() as u64);
        let mut bytes = tile
            .layout_bytes()
            .saturating_add(items::<Contribution>(more as u64));
        let limit = self.cs.limits.max_layout_bytes;
        let limit = self.s.layout_share.map_or(limit, |s| s.min(limit));
        // Read resumably, the tile is held beside every other a codestream
        // keeps, which the limit bounds together as the list grows.
        let t = self.tile as usize;
        let others = self.s.others(t);
        if bytes.saturating_add(others).saturating_add(walk) > limit {
            tile.shrink_to_fit();
            bytes = tile
                .layout_bytes()
                .saturating_add(items::<Contribution>(more as u64));
        }
        let checked = limits::check("layout bytes in a tile", bytes.saturating_add(walk), limit)
            .and_then(|()| {
                let total = others.saturating_add(bytes).saturating_add(walk);
                limits::check("layout bytes across tiles", total, limit)
            });
        if let Err(e) = checked {
            self.error = Some(e);
            return ControlFlow::Break(());
        }
        if let Err(e) = tile.contributions.try_reserve_exact(more) {
            self.error = Some(e.into());
            return ControlFlow::Break(());
        }
        if let Some(h) = self.s.held.get_mut(t) {
            *h = bytes;
            self.s.held_total = others + bytes;
        }
        ControlFlow::Continue(())
    }

    /// The data of tile-part `part` ends inside the packet that began at
    /// `start`: truncation, or `None` where it is damage.
    ///
    /// Where the data ends before the tile-part does, a longer prefix holds
    /// more of it. Where the tile-part is whole and the last of its tile,
    /// T.800 B.11 lets its last packet be cut short, its length saying
    /// where: that ends the tile's reading. While the data ends before the
    /// codestream does, a longer prefix may yet bring a later tile-part of
    /// the tile, and reads the packet again. A tile-part a later one
    /// follows holds whole packets.
    ///
    /// Reached only where a packet runs past its data, and kept out of the
    /// reader's way: inlined, it slowed the reading of headers of many
    /// small packets by about 2%.
    #[cold]
    #[inline(never)]
    fn cut_tile(&mut self, start: At, part: Part) -> Option<ControlFlow<()>> {
        let last = self.part + 1 == self.s.parts.len();
        if !part.whole || last && self.truncated {
            Some(self.cut_data(start))
        } else if last {
            self.end_part();
            self.ended = true;
            Some(ControlFlow::Break(()))
        } else {
            None
        }
    }

    /// The data of tile-part `part` ends inside what may be the SOP marker
    /// segment of the packet that began at `start`: truncation, damage
    /// (`None`), or, where the packet's header is packed elsewhere and the
    /// data ends before the tile-part does, nothing yet. An SOP marker
    /// segment holds nothing such a packet needs (T.800 A.8.1), so it is
    /// read as one the data ends before, as where the data ends where the
    /// packet begins: its header is read, an empty one is whole, and bodies
    /// are cut short. A longer prefix reads it again from its start.
    #[cold]
    #[inline(never)]
    fn cut_sop(&mut self, start: At, part: Part) -> Option<ControlFlow<()>> {
        if self.headers != Headers::Inline && !part.whole {
            self.pos = part.end;
            self.reread_from(start);
            return None;
        }
        self.cut_tile(start, part)
    }

    /// Strict mode's warning of the SOP marker segment at the reader where
    /// its length (Lsop) is not 4 (T.800 Table A.40), or its packet number
    /// (Nsop) not that of the packet numbered `seq` in its tile, modulo
    /// 65,536 (A.8.1).
    fn check_sop(&mut self, seq: u64) -> ControlFlow<()> {
        let at = self.pos;
        let segment = &self.data[at..at + 6];
        let number = u16::from_be_bytes([segment[4], segment[5]]);
        if segment[2..4] != [0, 4] {
            let offset = at;
            self.warn(Warning::BadSegmentLength {
                code: 0xFF91,
                offset,
            })?;
        }
        if u64::from(number) != seq % 65536 {
            let offset = at;
            self.warn(Warning::InvalidSegment {
                code: 0xFF91,
                offset,
            })?;
        }
        ControlFlow::Continue(())
    }

    /// The packed headers end inside the header of the packet that began
    /// at `start`, where a later tile-part's PPT segment may hold the rest
    /// of it: a longer prefix reads it again.
    fn cut_headers(&mut self, start: At) -> ControlFlow<()> {
        self.packed_pos = self.s.packed.len();
        self.reread_from(start);
        ControlFlow::Continue(())
    }

    /// Warns of each PPM or PPT marker segment that ends inside the packed
    /// headers from `start` to `end`, a packet header with its EPH marker.
    /// Every segment of either series ends with a completed packet header
    /// (T.800 A.7.4, A.7.5), and an EPH marker goes together with its
    /// header (B.10).
    fn warn_of_cut_segments(&mut self, start: usize, end: usize) -> ControlFlow<()> {
        // The runs gathered each lie in one segment, and every run after
        // the first begins one: a segment ends where each of those begins.
        let mut next = self.s.packed_from.partition_point(|&(at, _)| at <= start);
        while let Some(&(at, _)) = self.s.packed_from.get(next)
            && at < end
        {
            if let Some(warning) = self.cut_segment(next - 1, start) {
                self.warn(warning)?;
            }
            next += 1;
        }
        ControlFlow::Continue(())
    }

    /// The warning of the segment that holds run `run` of the packed
    /// headers, from `start` on, where its end cuts a packet header.
    fn cut_segment(&self, run: usize, start: usize) -> Option<Warning> {
        let (at, pos) = self.s.packed_from[run];
        let byte = pos + start.saturating_sub(at);
        let (code, segment) = if self.headers == Headers::PerPart {
            (PPM, self.cs.ppm.iter().find(|r| r.contains(&byte))?)
        } else {
            let ct = self.cs.tiles[self.tile as usize].as_deref()?;
            let mut ppt = ct.ppt.iter().map(|(_, r)| r);
            (PPT, ppt.find(|r| r.contains(&byte))?)
        };
        // Its packet headers follow the marker, its length and its index.
        Some(Warning::PackedHeaderSplit {
            code,
            offset: segment.start - 5,
        })
    }

    /// Strict mode's warning of the PPT marker segment holding the packet
    /// header at `at` in the packed headers, of a packet that begins in the
    /// data of a tile-part ending at `end`, where the segment lies past
    /// that: in a later tile-part's header. A PPT segment appears in the
    /// header of the tile-part whose data holds its packets or of an
    /// earlier one of the tile (T.800 A.7.5).
    fn check_ppt_placement(&mut self, at: usize, end: usize) -> ControlFlow<()> {
        let run = self.s.packed_from.partition_point(|&(from, _)| from <= at);
        if let Some(&(_, pos)) = run.checked_sub(1).and_then(|r| self.s.packed_from.get(r))
            && pos >= end
        {
            // Its packet headers follow the marker, its length and its
            // index.
            self.warn(Warning::MisplacedMarker {
                code: PPT,
                offset: pos - 5,
            })?;
        }
        ControlFlow::Continue(())
    }

    /// Marks precinct `p` as one whose later headers cannot be read.
    fn break_precinct(&mut self, tile: &mut Tile, p: u32) {
        if !tile.is_broken(p) {
            tile.set_broken(p, true);
            self.note(Change::Broken(p));
        }
    }

    /// A packet that began at `from` holds values that cannot be right, so
    /// where it and the packets after it in its tile-part begin is not
    /// known: none of them is read, nor any later packet of its precinct.
    /// Where SOP marker segments may mark packets and the headers are not
    /// PPT's, reading takes up again at a later tile-part's first;
    /// otherwise the tile's reading ends, for every longer prefix too.
    fn damage(&mut self, tile: &mut Tile, pkt: Packet, from: At) -> ControlFlow<()> {
        // A packet whose bodies run past its tile-part was recorded with
        // its header; any other the damage leaves unread.
        if let Some(rec) = self.s.record.as_mut()
            && rec.last().is_none_or(|&(last, _)| last != pkt)
        {
            rec.push((pkt, self.part as u32 | LOST));
        }
        self.break_precinct(tile, pkt.index);
        let end = self.s.parts[self.part].end;
        self.passed = end.saturating_sub(from.pos);
        self.counted = Some((self.part, end));
        if self.headers != Headers::Inline {
            self.passed += self.s.packed.len().saturating_sub(from.packed_pos);
        }
        self.end_part();
        if self.sop && self.headers != Headers::PerTile {
            self.lost = true;
            self.target = None;
        } else {
            self.ended = true;
        }
        self.warn(Warning::BadPacketHeader { tile: self.tile })?;
        if self.ended {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    /// While damage leaves reading lost, finds where it takes up again for
    /// the packet numbered `seq`: the SOP marker segment that begins a
    /// later tile-part numbers the packet there, and the walk passes over
    /// those before it. A number further on than the bytes passed over
    /// could hold packets is not taken.
    fn resync(&mut self, seq: u64) -> Resync {
        loop {
            if let Some(target) = self.target {
                if seq % 65536 != u64::from(target) {
                    return Resync::Skip;
                }
                self.lost = false;
                self.target = None;
                return Resync::Read;
            }
            let part = self.s.parts[self.part];
            if self.pos == part.start {
                let rest = &self.data[part.start..part.end];
                if rest.len() >= 6 && rest[..4] == [SOP[0], SOP[1], 0, 4] {
                    let target = u16::from_be_bytes([rest[4], rest[5]]);
                    let ahead = target.wrapping_sub(seq as u16);
                    if usize::from(ahead) <= self.passed {
                        self.target = Some(target);
                        continue;
                    }
                } else if !part.whole && rest.len() < 6 && marker_prefix(rest, SOP) {
                    self.wait = self.part;
                    return Resync::Wait;
                }
                // Reading does not take up here: its bytes are passed over.
                self.passed += rest.len() + self.s.packed.len() - self.packed_pos;
                self.counted = Some((self.part, part.end));
            }
            if !self.next_part() {
                if !self.truncated {
                    self.ended = true;
                    return Resync::End;
                }
                self.wait = self.part + 1;
                return Resync::Wait;
            }
        }
    }

    /// Reads the packet `pkt` of `tile`; with `STRICT`, holds it to rules
    /// lenient mode reads past.
    fn packet<const STRICT: bool>(&mut self, pkt: Packet, tile: &mut Tile) -> ControlFlow<()> {
        // A read that stops for a decode discarding levels has read every
        // packet of the resolutions it counts: nothing after is the
        // decode's.
        if let Some(left) = &mut self.left {
            if *left == 0 {
                return ControlFlow::Break(());
            }
            let levels = tile.comps[usize::from(pkt.comp)].levels;
            if self
                .keep
                .stop
                .is_some_and(|reduce| pkt.res <= levels.saturating_sub(reduce))
            {
                *left -= 1;
            }
        }
        #[cfg(test)]
        {
            self.s.packets += 1;
        };
        self.forget();
        // What a longer prefix that reads this packet again puts back; a
        // read that is not resumable keeps none of it.
        if self.logging {
            let mut before = tile.precincts[pkt.index as usize];
            before.visited -= 1;
            self.s.log.push(Change::Precinct(pkt.index, before));
            if self.reread.is_none() {
                self.contributions_before = tile.contributions.len();
                self.warnings_before = self.w.mark();
            }
            if let Some(stops) = self.stops.as_deref_mut() {
                let levels = tile.comps[usize::from(pkt.comp)].levels;
                stops.given(pkt.res, levels, self.w.len());
            }
        }
        let seq = self.seq;
        self.seq += 1;
        if self.lost {
            match self.resync(seq) {
                Resync::Read => {}
                Resync::Skip => {
                    // Passed over, so its precinct's state is not known.
                    if let Some(rec) = self.s.record.as_mut() {
                        rec.push((pkt, self.part as u32 | LOST));
                    }
                    self.break_precinct(tile, pkt.index);
                    self.forget();
                    return ControlFlow::Continue(());
                }
                Resync::Wait | Resync::End => return self.give_back(tile, pkt, None),
            }
        }
        if tile.is_broken(pkt.index) {
            return self.damage(tile, pkt, self.at());
        }
        // Find a tile-part with something left to read.
        loop {
            let end = self.s.parts[self.part].end;
            let exhausted = match self.headers {
                Headers::Inline => self.pos >= end,
                Headers::PerPart => self.packed_pos >= self.s.packed.len(),
                Headers::PerTile => self.pos >= end && self.part + 1 < self.s.parts.len(),
            };
            if !exhausted {
                break;
            }
            // Its PPM headers run out before its data.
            if self.pos < end && self.unread.is_none() {
                self.unread = Some(self.pos);
            }
            if !self.next_part() {
                // Nothing left: a longer prefix may bring more of this
                // tile-part, or a tile-part after.
                let more = !self.s.parts[self.part].whole;
                let at = more.then(|| self.at());
                self.drained = true;
                return self.give_back(tile, pkt, at);
            }
        }
        if self.headers != Headers::Inline && self.packed_pos >= self.s.packed.len() {
            // A later tile-part may bring more PPT headers, to carry on
            // from this one.
            let more = self.headers == Headers::PerTile && self.truncated;
            let at = more.then(|| self.at());
            self.drained = true;
            return self.give_back(tile, pkt, at);
        }
        // A progression is described in a tile-part header before any of
        // its packets (T.800 A.6.6, B.12.3): none lies in a tile-part
        // before the one whose header describes it. Strict mode has the
        // tile's tile-parts in the order of their index.
        if STRICT && usize::from(pkt.part) > self.part {
            self.late_progression(pkt.part)?;
        }
        let start = self.at();
        let part = self.s.parts[self.part];
        if self.headers == Headers::PerTile && self.pos >= part.end {
            // A PPT header past the last tile-part's data: a later
            // tile-part may hold its packet's bodies.
            self.reread_from(start);
        }
        let data = self.data;
        if self.sop {
            let rest = &data[self.pos..part.end];
            if rest.starts_with(&SOP) && fits(self.pos, 6, part.end) {
                if STRICT {
                    self.check_sop(seq)?;
                }
                self.pos += 6;
            } else if !rest.is_empty() && rest.len() < 6 && marker_prefix(rest, SOP) {
                // The data ends inside what may be an SOP marker segment.
                if let Some(flow) = self.cut_sop(start, part) {
                    return flow;
                }
            } else if !part.whole && rest.is_empty() {
                // The data ends where the packet begins, and does not say
                // whether an SOP marker segment begins it. A packet whose
                // header is packed elsewhere is read as it stands, as one
                // with none; a longer prefix may hold the marker segment,
                // and reads again from here, or it would take the segment
                // for a later packet's data.
                self.reread_from(start);
            }
        }

        let c = usize::from(pkt.comp);
        let style = self.styles[c];
        self.s.entries.clear();
        self.s.lens.clear();
        self.too_many_passes = false;
        self.past_first_set = false;
        let packed = std::mem::take(&mut self.s.packed);
        let header = match self.headers {
            Headers::Inline => &data[self.pos..part.end],
            _ => &packed[self.packed_pos..],
        };
        let mut bits = Bits::new(header);
        let outcome = self
            .read_header(&mut bits, pkt, tile, style)
            .and_then(|nonempty| bits.align().map(|()| nonempty));
        let consumed = bits.consumed();
        let rest = &header[consumed..];
        let eph = if !self.eph {
            Eph::Unpromised
        } else if rest.starts_with(&EPH) {
            Eph::Found
        } else if rest.len() < 2 && marker_prefix(rest, EPH) {
            Eph::Cut
        } else {
            Eph::Missing
        };
        self.s.packed = packed;
        // Where the data, or the packed headers, end inside a packet that a
        // longer prefix may hold whole, or the data where its tile's does,
        // that is truncation; otherwise the packet is damaged.
        let cut = |r: &mut Self| match r.headers {
            Headers::Inline => r.cut_tile(start, part),
            Headers::PerTile if r.truncated => Some(r.cut_headers(start)),
            _ => None,
        };
        let nonempty = match outcome {
            Ok(n) => n,
            Err(Bad::Short) => return cut(self).unwrap_or_else(|| self.damage(tile, pkt, start)),
            Err(Bad::Invalid) => return self.damage(tile, pkt, start),
        };
        if let Some(rec) = self.s.record.as_mut() {
            rec.push((pkt, self.part as u32));
        }
        let taken = consumed + if eph == Eph::Found { 2 } else { 0 };
        match self.headers {
            Headers::Inline => self.pos += taken,
            _ => self.packed_pos += taken,
        }
        if eph == Eph::Cut
            && let Some(flow) = cut(self)
        {
            return flow;
        }
        if self.headers != Headers::Inline {
            self.warn_of_cut_segments(start.packed_pos, self.packed_pos)?;
        }
        if STRICT && self.headers == Headers::PerTile && start.pos < part.end {
            self.check_ppt_placement(start.packed_pos, part.end)?;
        }
        if matches!(eph, Eph::Cut | Eph::Missing) {
            self.warn(Warning::MissingEph { tile: self.tile })?;
        }
        if self.too_many_passes {
            self.warn(Warning::TooManyPasses { tile: self.tile })?;
        }
        // Bit 13 of Ccap15 clear puts the codestream in the SINGLEHT set
        // (T.814 A.3.3), whose HT code-blocks hold one HT set at most (8.3).
        // Warnings are recorded once.
        if self.past_first_set && self.cs.single_ht {
            self.warn(Warning::HtRestriction {
                restriction: "SINGLEHT set",
            })?;
        }

        // The bodies: each code-block's contributions, in header order.
        let bodies = self.pos;
        let kept = self.keep.resolutions[c].is_some_and(|max| pkt.res <= max);
        let mut overrun = false;
        // The contribution the data's end cuts, which truncation keeps.
        let mut cut = None;
        if nonempty {
            for e in 0..self.s.entries.len() {
                let entry = self.s.entries[e];
                let bi = entry.block as usize;
                for k in 0..entry.count {
                    let (passes, len) = self.s.lens[(entry.lens + k) as usize];
                    let len = len as usize;
                    if overrun || !fits(self.pos, len, part.end) {
                        if !overrun && kept {
                            cut = self.cut_short(tile, entry, style, pkt.layer, passes, part.end);
                        }
                        overrun = true;
                        if !tile.blocks[bi].closed {
                            self.note(Change::Block(entry.block, tile.blocks[bi]));
                            tile.blocks[bi].closed = true;
                        }
                        continue;
                    }
                    let range = self.pos..self.pos + len;
                    self.pos += len;
                    // The first bytes of a code-block left of either kind
                    // would be an HT code-block's first cleanup segment,
                    // whose last two bytes give a length within it (T.814
                    // 7.1.1). Where they give no such length the bytes are
                    // of T.800's passes, and the code-block is told for
                    // one of T.800's here, before a later packet's lengths
                    // are read as either kind's.
                    if entry.either
                        && k == 0
                        && crate::tier1::ht::suffix_len(&self.data[range.clone()]).is_none()
                    {
                        tile.blocks[bi].kind = Kind::Part1;
                    }
                    let cb = tile.blocks[bi];
                    if !kept || cb.closed {
                        continue;
                    }
                    self.note(Change::Block(entry.block, cb));
                    // A layer past those kept, or passes past the bit-planes,
                    // which are never decoded, close the block.
                    if pkt.layer >= self.keep.layers || cb.passes >= entry.max_passes {
                        tile.blocks[bi].closed = true;
                    } else {
                        let list = &tile.contributions;
                        if list.len() == list.capacity() {
                            self.grow_list(tile)?;
                        }
                        add(tile, entry.block, style, passes, range, pkt.layer, false);
                    }
                }
            }
        }
        if overrun {
            // The bodies run past the data the tile-part holds: where the
            // data's end cut it short, or where, under PPT, they lie in a
            // later tile-part a longer prefix may bring, that is
            // truncation; and so it is where the packet began in the data
            // and the tile's data ends inside it. Bodies wholly past the
            // data, their header packed elsewhere, are not of a packet the
            // data's end cuts: B.11 drops such a packet whole, its header
            // too.
            let later = self.headers == Headers::PerTile && start.pos >= part.end;
            if !part.whole || later && self.truncated {
                self.keep_cut(tile, cut, style)?;
                return self.cut_data(start);
            }
            if start.pos < part.end
                && let Some(flow) = self.cut_tile(start, part)
            {
                self.keep_cut(tile, cut, style)?;
                return flow;
            }
            return self.damage(tile, pkt, start);
        }
        let precinct = &mut tile.precincts[pkt.index as usize];
        if precinct.complete == pkt.layer {
            precinct.complete += 1;
            // Where the packet ends: its bodies, after its header where the
            // header lies with them. Where its header lies apart, the later
            // of its header and its bodies; with no bodies, its header, and
            // under PPM its tile-part's header too: its headers are that
            // tile-part's (T.800 A.7.4), and none is read before it. Under
            // PPT a header ends with the segment that holds it, which the
            // parse takes only whole.
            if self.s.ends.is_some() {
                let end = if self.headers == Headers::Inline {
                    self.pos
                } else {
                    let header = if self.headers == Headers::PerTile {
                        run_end(&self.s.packed_from, self.s.packed.len(), self.packed_pos)
                    } else {
                        packed_end(&self.s.packed_from, self.packed_pos)
                    };
                    if self.pos > bodies {
                        header.max(self.pos)
                    } else if self.headers == Headers::PerPart {
                        header.max(part.start)
                    } else {
                        header
                    }
                };
                if let Some(ends) = &mut self.s.ends {
                    let l = usize::from(pkt.layer);
                    if ends.len() <= l {
                        ends.resize(l + 1, 0);
                    }
                    ends[l] = ends[l].max(end);
                }
            }
        }
        self.forget();
        ControlFlow::Continue(())
    }

    /// Reads one packet header's code-block entries (T.800 B.10), giving
    /// whether the packet is non-empty. A code-block's state changes only
    /// once its whole entry has been read; tag-tree nodes change as their
    /// bits are read, and are logged.
    fn read_header(
        &mut self,
        bits: &mut Bits<'_>,
        pkt: Packet,
        tile: &mut Tile,
        style: u8,
    ) -> Result<bool, Bad> {
        if bits.bit()? == 0 {
            return Ok(false);
        }
        let logging = self.logging;
        let precinct = tile.precincts[pkt.index as usize];
        let res =
            tile.resolutions[tile.comps[usize::from(pkt.comp)].res as usize + usize::from(pkt.res)];
        let threshold = u32::from(pkt.layer) + 1;
        for b in 0..u32::from(res.band_count) {
            let pb = tile.precinct_bands[(precinct.bands + b) as usize];
            let band = &tile.bands[(res.bands + b) as usize];
            let (blocks, bx0, by0, bw, mb) = (band.blocks, band.bx0, band.by0, band.bw, band.mb);
            if pb.bx1.wrapping_sub(pb.bx0) == 1 && pb.by1.wrapping_sub(pb.by0) == 1 {
                // One code-block, as every subband of a small image has in
                // its precinct: its trees are of one node, and nothing is
                // passed over but the block itself.
                let index = blocks + (pb.by0 - by0) * bw + (pb.bx0 - bx0);
                let included = if tile.blocks[index as usize].included {
                    bits.bit()? == 1
                } else {
                    let log = &mut self.s.log;
                    let mut note = |i, n| {
                        if logging {
                            log.push(Change::Node(i, n));
                        }
                    };
                    let tags = &mut tile.tags;
                    tags.include(pb.inclusion, bits, 0, 0, threshold, &mut note)? == Ok(true)
                };
                if included {
                    let at = Included {
                        block: index,
                        tree: pb.zero_planes,
                        x: 0,
                        y: 0,
                        mb,
                    };
                    self.entry(bits, tile, pkt.comp, at, style)?;
                }
                continue;
            }
            // The blocks in raster order, past those under an inclusion
            // node already proved at or above the threshold: none of them
            // is included, and decoding them would read no bit. A node gets
            // there only by reading a bit of this packet, so the blocks
            // visited follow the bits read, not the precinct's blocks. A
            // row whose blocks all lie under such nodes is passed with the
            // rows below it they cover.
            let mut by = pb.by0;
            while by < pb.by1 {
                let ly = by - pb.by0;
                let mut covered = pb.by1;
                let mut live = false;
                let mut next = pb.bx0;
                while next < pb.bx1 {
                    let bx = next;
                    next += 1;
                    let lx = bx - pb.bx0;
                    let index = blocks + (by - by0) * bw + (bx - bx0);
                    let included = if tile.blocks[index as usize].included {
                        bits.bit()? == 1
                    } else {
                        let log = &mut self.s.log;
                        let mut note = |i, n| {
                            if logging {
                                log.push(Change::Node(i, n));
                            }
                        };
                        let tags = &mut tile.tags;
                        match tags.include(pb.inclusion, bits, lx, ly, threshold, &mut note)? {
                            Ok(included) => included,
                            Err(level) => {
                                let end = ((lx >> level) + 1) << level;
                                next = pb.bx0 + end.min(pb.bx1 - pb.bx0);
                                covered = covered.min(pb.by0 + (((ly >> level) + 1) << level));
                                continue;
                            }
                        }
                    };
                    live = true;
                    if included {
                        let at = Included {
                            block: index,
                            tree: pb.zero_planes,
                            x: lx,
                            y: ly,
                            mb,
                        };
                        self.entry(bits, tile, pkt.comp, at, style)?;
                    }
                }
                by = if live { by + 1 } else { covered.max(by + 1) };
            }
        }
        Ok(true)
    }

    /// Reads the entry of a code-block a packet header includes, after its
    /// inclusion: its zero bit-planes where this is its first, its coding
    /// passes and their lengths (T.800 B.10.5 to B.10.7). Its state
    /// changes only once the whole entry has been read.
    #[inline(never)]
    fn entry(
        &mut self,
        bits: &mut Bits<'_>,
        tile: &mut Tile,
        comp: u16,
        at: Included,
        style: u8,
    ) -> Result<(), Bad> {
        let logging = self.logging;
        let (index, lx, ly) = (at.block, at.x, at.y);
        let cb = tile.blocks[index as usize];
        let zero_planes = if cb.included {
            None
        } else {
            let log = &mut self.s.log;
            let mut note = |i, n| {
                if logging {
                    log.push(Change::Node(i, n));
                }
            };
            // The whole value at once (T.800 B.10.5): the same bits as raising
            // the threshold one at a time. A value up to the most bit-planes
            // a code-block codes is read whole, one that leaves it none
            // among them; past those, the header cannot be read on.
            let tags = &mut tile.tags;
            if !tags.decode(at.tree, bits, lx, ly, MOST_PLANES + 1, &mut note)? {
                return Err(Bad::Invalid);
            }
            tags.value(at.tree, lx, ly)
        };
        let passes = bits.passes()?;
        // Lblock rises by every 1 before a 0 (T.800 B.10.7.1), and lengths
        // may be written in more bits than they need (its NOTE 2): it is
        // held to 16 bits, as many ones as the header holds before.
        let mut lblock = u32::from(cb.lblock);
        while bits.bit()? == 1 {
            lblock += 1;
            if lblock > u32::from(u16::MAX) {
                return Err(Bad::Invalid);
            }
        }
        let lens = self.s.lens.len() as u32;
        let mut done = cb.signalled;
        let mut left = passes;
        let mixed = style & block_style::MIXED != 0;
        let mut kind = cb.kind;
        // The passes of its first HT set, from its first HT cleanup pass.
        let mut set = 0;
        if style & block_style::HT != 0 && kind == Kind::Unknown {
            // No HT cleanup pass has come yet: the passes before the first are
            // placeholders, three to a bit-plane skipped, that hold no bytes,
            // and the packet that brings the first brings no second (T.814 B.1,
            // B.3). So the cleanup pass, if it is here, is the last of these
            // passes that lies where one can, and ends a codeword segment of
            // the placeholders before it and itself. A length of zero there
            // says it is not here: the passes are all placeholders, one segment
            // of them, whose length is zero in its remaining bits too.
            let after = (done + passes - 1) % 3;
            let first = if passes > after {
                passes - after
            } else {
                passes
            };
            let n = lblock + first.ilog2();
            let len = bits.length(n)?;
            // Where the tile-component's code-blocks are of either kind, an HT
            // code-block's first segment of bytes holds more than one, in a
            // length of more than three bits that begins with a 0 (T.814 A.4),
            // and what is not one is a segment of T.800's passes: the packet's,
            // in one length. A length of more than 32 bits begins with a 0.
            let ht = len != 0
                && passes > after
                && (!mixed || len > 1 && lblock > 3 && (n > 32 || len >> (n - 1) == 0));
            let (take, len) = if ht {
                // A.4 asks that much of an HT code-block and nothing of
                // T.800's, whose length may be written in more bits than it
                // needs and so pass for one. Where the cleanup pass is the
                // packet's last, the two readings are of the same bits, passes
                // and bytes, and the bytes are left to tell (A.4's NOTE). Where
                // passes follow it, an HT code-block's lie in a segment of
                // their own and the readings part here, in the header's bits:
                // it is read as the HT code-block its length says, as T.804's
                // decoder reads it.
                kind = if mixed && first == passes {
                    Kind::Either
                } else {
                    Kind::Ht
                };
                set = passes - first + 1;
                (first, len)
            } else {
                // The rest of the one length, which must fit 32 bits.
                let more = passes.ilog2() - first.ilog2();
                let rest = if more > 0 { bits.bits(more)? } else { 0 };
                let len = u64::from(len) << more | u64::from(rest);
                let len = u32::try_from(len).map_err(|_| Bad::Invalid)?;
                if len != 0 {
                    // Bytes in passes of which none is a cleanup pass, or none
                    // can be.
                    if !mixed {
                        return Err(Bad::Invalid);
                    }
                    kind = Kind::Part1;
                }
                (passes, len)
            };
            self.s.lens.push((take, len));
            done = done.saturating_add(take);
            left -= take;
        } else if kind.lies_as_ht() {
            set = u32::from(cb.set_passes).saturating_add(passes);
        }
        // The segments after: an HT code-block's lie by its passes' places,
        // T.800's by the style's flags.
        let segments = if kind.lies_as_ht() {
            block_style::HT
        } else {
            style & !(block_style::HT | block_style::MIXED)
        };
        // A code-block of either kind stays one while a packet's passes are an
        // HT code-block's in one segment, as T.800's are: past that the two
        // readings are of different bits, and it is the HT code-block it was
        // read as.
        if kind == Kind::Either && left > segment_end(segments, done).saturating_sub(done).max(1) {
            kind = Kind::Ht;
        }
        // An HT set holds three passes (T.814 B.1): past them, an HT
        // code-block holds a second set.
        self.past_first_set |= set > 3 && kind == Kind::Ht;
        while left > 0 {
            let take = left
                .min(segment_end(segments, done).saturating_sub(done))
                .max(1);
            let n = lblock + take.ilog2();
            self.s.lens.push((take, bits.length(n)?));
            done = done.saturating_add(take);
            left -= take;
        }
        // Mb plus the ROI shift, less the zero bit-planes, are coded; each
        // takes three passes but the first, one. Zero bit-planes that reach
        // them leave none.
        let zero = zero_planes.unwrap_or(u32::from(cb.zero_planes));
        let roi = i32::from(self.params.comps[usize::from(comp)].roi_shift);
        let planes = at.mb + roi - zero as i32;
        let max_passes = if planes > 0 { 3 * planes as u32 - 2 } else { 0 };
        self.too_many_passes |= done > max_passes;
        if logging {
            self.s.log.push(Change::Block(index, cb));
        }
        let either = kind == Kind::Either && cb.kind != Kind::Either;
        let cb = &mut tile.blocks[index as usize];
        cb.included = true;
        cb.lblock = lblock as u16;
        cb.zero_planes = zero as u16;
        cb.kind = kind;
        cb.set_passes = set.min(u32::from(u8::MAX)) as u8;
        cb.signalled = done;
        self.s.entries.push(Entry {
            block: index,
            lens,
            count: self.s.lens.len() as u32 - lens,
            max_passes,
            either,
        });
        Ok(())
    }
}

/// Adds `passes` coding passes held in `range` to code-block `block`,
/// marked [`Contribution::cut`] where `cut`.
fn add(
    tile: &mut Tile,
    block: u32,
    style: u8,
    passes: u32,
    range: std::ops::Range<usize>,
    layer: u16,
    cut: bool,
) {
    let cb = &mut tile.blocks[block as usize];
    let start = cb.passes;
    let mixed = style & block_style::MIXED != 0;
    let new_segment = if style & block_style::HT != 0 && (!mixed || cb.kind.lies_as_ht()) {
        // An HT code-block's passes begin a segment but for a refinement
        // pass, which goes on that of the significance propagation pass
        // before it (T.814 B.2). Placeholder passes hold no bytes, and
        // whichever segment they count with, the first that holds any ends
        // with the first cleanup pass.
        cb.first == NONE || start % 3 != 2
    } else {
        // T.800's passes, and those of no bytes that come before a
        // code-block of either kind is told for one: counted as T.800's,
        // which they are if its bytes turn out to be.
        let style = style & !(block_style::HT | block_style::MIXED);
        let new = cb.first == NONE || segment_end(style, start - cb.segment_passes) <= start;
        if new {
            cb.segment_passes = 0;
        }
        cb.segment_passes += passes;
        new
    };
    cb.passes += passes;
    let index = tile.contributions.len() as u32;
    let last = cb.last;
    if last == NONE {
        cb.first = index;
    }
    cb.last = index;
    tile.contributions.push(Contribution {
        start: range.start,
        len: range.len() as u32,
        passes: passes.min(u32::from(u16::MAX)) as u16,
        layer,
        new_segment,
        next: NONE,
        cut,
    });
    if last != NONE {
        tile.contributions[last as usize].next = index;
    }
}

#[cfg(test)]
mod tests;
