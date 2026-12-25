//! The codestream syntax (T.800 Annex A) and JP2 files (Annex I).
//!
//! [`Codestream::parse`] reads the main header, any JP2 boxes around it,
//! and every tile-part header it reaches. It keeps where each tile-part's
//! packet data lies, never those bytes: each decode is handed the data
//! again.
//!
//! Marker segments are read as Annex A defines them. Where the data departs
//! from it, lenient mode works around what it can and records a
//! [`Warning`]; strict mode fails instead:
//!
//! - Codes 0xFF30 to 0xFF3F carry no segment and are skipped, as A.1.3
//!   requires, with no warning, however many come in a row.
//! - Part 2 capabilities flagged in SIZ fail the parse with
//!   [`Error::Unsupported`] in either mode. Part 2's marker segments
//!   (T.801 Table A.19) are present only where SIZ flags the capability
//!   each carries, so that elsewhere they are segments Part 1 does not
//!   specify, which a decoder discards by their length (A.1); so are
//!   Part 8's and Part 11's.
//! - In a main or tile-part header, a code Part 1 does not assign
//!   ([`Warning::UnknownMarker`]) or a marker segment Part 1 assigns that
//!   the header may not hold ([`Warning::MisplacedMarker`]) is skipped: by
//!   its length where that lands exactly on a marker valid at that point,
//!   or on the end of the data or of its tile-part, and otherwise by
//!   searching forward from it for the next valid marker. An SOT or EOC
//!   marker in a tile-part header, which a length lands on and a search
//!   stops at as at a valid marker, ends that header instead.
//! - A main header segment whose length ends neither on a marker nor at the
//!   end of the data runs to the next marker valid there, found by
//!   searching forward ([`Warning::BadSegmentLength`]). One whose length
//!   runs past the end of the data is a prefix cut short
//!   ([`Error::Truncated`]), whatever byte pairs that look like markers it
//!   holds, unless the codestream ends with the data: in a codestream box
//!   that is whole, or with an EOC marker on which the last tile-part's
//!   length lands. Only there is such a length wrong, and searched past.
//! - A tile-part whose length (Psot) runs past the data is read to the end,
//!   as a truncated tile-part. One whose length lands neither on an SOT nor
//!   on an EOC marker, or is zero before the last tile-part, ends at the
//!   next SOT or EOC marker found by searching forward; packet data cannot
//!   hold either, but for an SOP marker segment's packet number, which the
//!   search passes over. So does one whose length lands on one but spans
//!   another, and with it the tile-parts after it. So does one whose length
//!   lands inside its header, in or on a segment from which the header's
//!   segments run on by their lengths to SOD, but on an EOC marker or an
//!   SOT marker segment a tile-part may begin with: that length is wrong,
//!   and the header is read on to SOD and the search begins after it, never
//!   in the bodies the segments' lengths cover.
//! - A tile-part header segment that runs past the end of its tile-part
//!   where the header does not run on so, or past the end of the data, has
//!   a length below 2, or holds a value the standard does not allow ends
//!   that header, and the tile-part has no packet data. One that runs past
//!   its tile-part gives way to the tile-part's length, and the search for
//!   the tile-part's end begins where that length lands. After a value not
//!   allowed, the segments that follow are passed by their lengths where
//!   those land on markers, and searched past from where one lands on
//!   bytes that are no marker, as in an undamaged header, so that the
//!   search for the tile-part's end begins after them, never in their
//!   bodies.
//! - A POC progression whose bounds Table A.32 does not allow, in either
//!   header, gives the packets its bounds cover in the tile
//!   ([`Warning::InvalidSegment`]).
//! - The main header ends at its first SOT or EOC marker. Data that ends
//!   before one is truncated ([`Error::Truncated`]): a longer prefix may
//!   hold more of the main header's segments. It may end anywhere after
//!   it; bytes after EOC are ignored.
//! - A codestream that declares Profile 0 or Profile 1 in Rsiz but breaks
//!   one of the profile's restrictions (Table A.45) is warned of
//!   ([`Warning::ProfileRestriction`]), once for each it breaks, and
//!   decoded all the same. So is an HTJ2K codestream that breaks a
//!   restriction of T.814 Annex A a parse can see: an RGN shift past 37,
//!   or a set its CAP marker segment says it belongs to and its
//!   tile-components' coding styles, its RGN marker segments or its
//!   tile-part headers show it does not ([`Warning::HtRestriction`]).
//! - A PPM marker segment that ends inside a tile-part's Nppm, which A.7.4
//!   does not allow, is read across ([`Warning::PackedHeaderSplit`]); one
//!   that ends inside a packet header is found as the packets are read.

pub(crate) mod jp2;
pub(crate) mod markers;
mod options;
mod params;
mod probe;
mod profile;
mod reader;
mod segments;

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fearless_simd::prelude::*;
use fearless_simd::{Level, dispatch, u8x64};

pub use jp2::{ChannelDefinition, Colour, ComponentMapping, Jp2Header, Palette, Resolution};
pub(crate) use markers::{PPM, PPT};
pub use options::ParseOptions;
pub(crate) use params::{CodingParams, CompList};
pub use probe::{Info, probe, probe_with_limits};
pub(crate) use segments::{
    Cod, CodingStyle, MAGNITUDE_BOUNDS, Poc, Quant, RSIZ_HT, Rect, Siz, block_style, cap_body,
    cpf_body,
};
pub use segments::{Component, Progression};

use crate::error::{Kinds, WarningKind, Warnings};
use crate::few::Few;
use crate::output::Reach;
use crate::tier2::Packets;
use crate::tile::{TileParams, component_rect, rect_at_level};
use crate::{Error, Limits, Mode, Warning, limits};
use markers::{
    CAP, COC, COD, COM, CPF, CRG, EOC, PLM, PLT, POC, PRF, QCC, QCD, RGN, SIZ, SOC, SOD, SOT, TLM,
    defined_by, is_lengthless, is_main_header_segment, is_part1, is_tile_part_segment,
    valid_in_main_header, valid_in_tile_part_header,
};
use params::Resolver;
use reader::{u16_at, u32_at};

/// A tile-part: where its packet data lies.
#[derive(Clone, Debug)]
pub(crate) struct TilePart {
    pub(crate) data_start: usize,
    /// Where the tile-part's length says it ends, which may lie past the
    /// data parsed: a longer prefix of the same data holds more of it.
    /// `usize::MAX` for a length of 0 whose EOC the data has not reached.
    pub(crate) claimed_end: usize,
    /// The packet headers PPM gives this tile-part, as ranges of the data.
    pub(crate) ppm: Vec<Range<usize>>,
    /// Its index among its tile's tile-parts (TPsot).
    index: u8,
}

/// What a tile's tile-part headers say.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tile {
    /// The COD, COC, QCD, QCC and RGN marker segments of its first
    /// tile-part's header, or, where its tile-parts are read in the order
    /// of their indices, of the header of index 0 ([`Parser::settle`]), and
    /// the POC marker segments of each of its headers, in the order its
    /// tile-parts are read.
    pub(crate) params: CodingParams,
    /// Its tile-parts, as indices into [`Codestream::tile_parts`], in the
    /// order the codestream holds them; or, where they come out of order
    /// and the tile's tile-parts the codestream holds have the indices
    /// (TPsot) 0 to one less than their number, each once, in the order of
    /// those indices ([`Parser::rest`]).
    pub(crate) parts: Few<u32>,
    /// PPT marker segments' packet headers, in the order of their
    /// tile-parts and, within a tile-part, of their index (Zppt).
    pub(crate) ppt: Vec<(u8, Range<usize>)>,
    /// The POC marker segments its tile-part headers hold whose
    /// progressions it takes: the index (TPsot) of each one's tile-part,
    /// and where it starts.
    pub(crate) pocs_at: Vec<(u8, usize)>,
    /// How many of its tile-parts the codestream has held so far.
    pub(crate) parts_met: u32,
    /// The index (TPsot) of each of its tile-parts the codestream has held
    /// so far, in the order it holds them, once one has come out of order:
    /// empty while each has come in order. No more than 256 are noted,
    /// which is as many as there are indices.
    order: Vec<u8>,
    /// The first of its tile-parts that counts its tile-parts (TNsot not
    /// 0): the count, and where its SOT marker starts. Any later one is in
    /// the parser's `counts`.
    count: Option<(u8, usize)>,
    /// Its coding parameters, where its tile-part headers change any.
    pub(crate) own: Option<TileParams>,
    /// What its headers hold that the order its tile-parts are read in
    /// decides, once they have come out of order ([`Shuffled`]).
    shuffled: Option<Box<Shuffled>>,
}

/// What the headers of a tile whose tile-parts have come out of order hold
/// that the order the tile's tile-parts are read in decides: that of the
/// codestream, or that of their indices ([`Parser::settle`]). T.800 A.6.1
/// to A.6.5 put a tile's COD, COC, QCD, QCC and RGN marker segments in its
/// first tile-part, of index 0, and A.6.6 its first POC.
#[derive(Clone, Debug, Default)]
struct Shuffled {
    /// Whether its first tile-part has an index above 0, so that its first
    /// tile-part of index 0 comes later.
    aside: bool,
    /// Where the coding segments of its first tile-part's header lie, of an
    /// index above 0, which it takes where it is read in the codestream's
    /// order: each one's code and where it starts.
    first_at: Vec<(u16, usize)>,
    /// Where the SOT marker of its first tile-part of index 0 starts, after
    /// a first of another index.
    zero_sot: Option<usize>,
    /// The coding segments of that tile-part's header, read aside, which it
    /// takes where it is read in the order of its indices, and where each
    /// starts.
    zero: CodingParams,
    zero_at: Vec<(u16, usize)>,
    /// Whether its first POC marker segment came in the header of a
    /// tile-part of an index above 0 out of order, where the order of the
    /// indices may put another before it.
    late_poc: bool,
}

impl Tile {
    /// Notes `index`, the index (TPsot) of the tile-part of the tile the
    /// codestream holds next, whose SOT marker is at `sot`, which comes out
    /// of order or after one that did: those before the first that did
    /// came in order, 0, 1, 2 and on. A first tile-part of an index above
    /// 0 has its tile's first tile-part of index 0, where one comes, read
    /// aside ([`Shuffled`]).
    #[cold]
    fn note_index(&mut self, index: u8, sot: usize) {
        if self.order.is_empty() {
            let before = self.parts_met as usize;
            self.order.extend((0..=u8::MAX).take(before));
        }
        if self.order.len() < 256 {
            self.order.push(index);
        }
        if self.parts_met == 0 && index > 0 {
            let aside = Shuffled {
                aside: true,
                ..Shuffled::default()
            };
            self.shuffled = Some(Box::new(aside));
        } else if index == 0
            && let Some(s) = self.shuffled.as_deref_mut()
            && s.aside
            && s.zero_sot.is_none()
        {
            s.zero_sot = Some(sot);
        }
    }

    /// Whether the tile's tile-parts the codestream has held have the
    /// indices 0 to one less than their number, each once, though they
    /// came out of order ([`note_index`](Self::note_index)).
    fn indexed_once(&mut self) -> bool {
        let order = &mut self.order;
        if order.is_empty() || order.len() != self.parts_met as usize {
            return false;
        }
        order.sort_unstable();
        order.iter().enumerate().all(|(i, &x)| usize::from(x) == i)
    }
}

/// A comment (COM) marker segment.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Comment {
    /// The registration value (Rcom, T.800 Table A.44).
    ///
    /// 0 is binary data and 1 is ISO/IEC 8859-15 (Latin-9) text; other values
    /// are reserved.
    pub registration: u16,
    /// The comment's bytes.
    pub data: Vec<u8>,
}

impl Comment {
    /// Decodes Rcom 1 text as ISO/IEC 8859-15, one character per byte.
    ///
    /// Returns `None` for other registrations. ASCII text borrows the
    /// original bytes.
    pub fn text(&self) -> Option<Cow<'_, str>> {
        if self.registration != 1 {
            None
        } else if self.data.is_ascii() {
            std::str::from_utf8(&self.data).ok().map(Cow::Borrowed)
        } else {
            Some(Cow::Owned(
                self.data
                    .iter()
                    .map(|&b| crate::latin9::decode(b))
                    .collect(),
            ))
        }
    }
}

/// A marker a codestream holds outside its packet data, and how many times
/// the parse met it: an entry of [`Codestream::markers`].
#[cfg(feature = "markers")]
#[cfg_attr(docsrs, doc(cfg(feature = "markers")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MarkerCount {
    /// The marker's code (T.800 Table A.2): 0xFF4F for SOC, 0xFF90 for SOT.
    pub code: u16,
    /// How many times the parse met it.
    pub count: u32,
}

/// What a parse notes of the markers it meets outside packet data: nothing,
/// as every parse but `Codestream::markers`'s does (`()`, which compiles to
/// no code), or each of them (`Markers`, with the `markers` feature).
trait MarkerLog: Default {
    /// Notes a marker met.
    fn met(&mut self, code: u16);
}

impl MarkerLog for () {
    #[inline(always)]
    fn met(&mut self, _: u16) {}
}

/// Each marker a parse meets, in the order each is first met, with how many
/// times.
#[cfg(feature = "markers")]
#[derive(Default)]
struct Markers(Vec<MarkerCount>);

#[cfg(feature = "markers")]
impl MarkerLog for Markers {
    fn met(&mut self, code: u16) {
        // A codestream's headers hold some tens of kinds of marker at
        // most, however many tile-parts it has.
        match self.0.iter_mut().find(|m| m.code == code) {
            Some(m) => m.count = m.count.saturating_add(1),
            None => self.0.push(MarkerCount { code, count: 1 }),
        }
    }
}

/// A parsed codestream: its headers, and where its packet data lies.
///
/// It holds no reference to the data it was parsed from: every decode is
/// handed the data again, the same bytes or a longer prefix of them, so
/// that a buffer that grows as bytes arrive can be reallocated between
/// decodes. Each call that takes the data checks that it begins with every
/// byte parsed, by a 64-bit digest of them all, and fails with
/// [`Error::DataMismatch`] otherwise. One parse serves any number of
/// decodes, on any thread.
///
/// # Examples
///
/// ```
/// // An 8x8 mid-grey texture, encoded as Second Life uploads it.
/// let grey = vec![128u8; 8 * 8];
/// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
///     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
///
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
/// assert_eq!(cs.info().width, 8);
/// assert!(cs.warnings().is_empty());
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Codestream {
    /// Shared by clones, replaced whenever headers or cached packets change
    /// ([`new_identity`]).
    cache_identity: u64,
    pub(crate) siz: Siz,
    /// The main header's COD marker segment, which every main header holds.
    cod: Cod,
    /// The coding parameters of a tile whose tile-part headers change none.
    pub(crate) main_params: TileParams,
    pub(crate) tiles: Few<Option<Box<Tile>>>,
    pub(crate) tile_parts: Few<TilePart>,
    /// The main header's PPM marker segments, which then hold every packet
    /// header: where each one's packet headers lie in the data, in the
    /// order of their index (Zppm). None where it holds none.
    pub(crate) ppm: Vec<Range<usize>>,
    pub(crate) mode: Mode,
    pub(crate) limits: Limits,
    /// The magnitude bound B that the main header's CAP marker segment
    /// declares of an HTJ2K codestream's HT cleanup magnitudes (T.814
    /// A.3.7), where it gives Part 15's capabilities.
    pub(crate) magnitude_bound: Option<u8>,
    /// Whether that CAP marker segment says the codestream belongs to the
    /// SINGLEHT set (T.814 A.3.3, bit 13 of Ccap15 clear), which Tier-2
    /// holds it to as it reads the packets.
    pub(crate) single_ht: bool,
    warnings: Few<Warning>,
    /// The kinds of warning the parse met, of those `warnings` had no room
    /// for too: what is decided from what the parse worked around is
    /// decided from these.
    pub(crate) kinds: Kinds,
    /// Whether the data ends before the codestream does, so that a longer
    /// prefix may hold more of it: what [`Warning::Truncated`] says, kept
    /// apart from the warnings, of which only so many are kept.
    pub(crate) truncated: bool,
    comments: Few<Comment>,
    /// Each component's registration offset (CRG), or none.
    registration: Vec<(u16, u16)>,
    /// The corresponding profile a CPF marker segment gives (T.814 A.6).
    cpf: Option<u32>,
    /// The profile number a PRF marker segment gives (T.800 A.5.3).
    prf: Option<u32>,
    jp2: Option<Jp2Header>,
    /// Where the main header ends: at its first SOT or EOC marker, or at
    /// the end of a codestream box that is whole.
    main_end: usize,
    /// Whether the main header was read alone
    /// ([`parse_main_header`](Self::parse_main_header)), as
    /// [`markers`](Self::markers) reads it again: kept with that method's
    /// feature alone.
    #[cfg(feature = "markers")]
    alone: bool,
    /// The length of the data parsed, and its [`digest`].
    pub(crate) data_len: usize,
    data_digest: u64,
    /// Every tile's packets as read by [`extend`](Self::extend).
    pub(crate) packets: Option<Box<Packets>>,
    /// What [`parse_again`](Self::parse_again) keeps from one parse to the
    /// next.
    again: Kept,
}

/// What [`Codestream::parse_again`] keeps from one parse to the next: none
/// until it has run, and none in a clone.
#[derive(Default)]
struct Kept(Option<Box<Again>>);

impl Clone for Kept {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Not shown: storage, and a main header the codestream holds already.
impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kept")
    }
}

#[cfg(test)]
thread_local! {
    /// The main headers [`Codestream::parse_again`] has taken again on this
    /// thread, for tests of when it does.
    pub(crate) static HEADERS_TAKEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Set, makes the next packet read on this thread panic once it has
    /// begun ([`crate::decoder::read_packets`]), for tests of what a panic
    /// inside [`Codestream::extend`] leaves, as the C API promises it.
    pub(crate) static PANIC_IN_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The longest main header, and the four bytes after it, that
/// [`Codestream::parse_again`] keeps to take again. A texture's is a few
/// hundred bytes. One of many more holds packet headers or long comments,
/// whose parse takes far longer than comparing them would save.
const AGAIN_HEADER_BYTES: usize = 4096;

/// The tiles and comments whose storage [`Codestream::parse_again`] keeps
/// for the next parse: a texture's one, and another's, as many as a [`Few`]
/// holds in place.
const SPARE_ITEMS: usize = 2;

/// The most components whose storage [`Codestream::parse_again`] keeps for
/// the next parse: a texture's four or five, and more.
const SPARE_COMPONENTS: usize = 16;

/// The most bytes of a comment whose storage [`Codestream::parse_again`]
/// keeps for the next parse: a texture's encoder and asset names, and more.
const SPARE_COMMENT_BYTES: usize = 256;

/// What [`Codestream::parse_again`] keeps of the parse before it.
#[derive(Default)]
struct Again {
    /// The parse it was kept for ([`Codestream::cache_identity`]), or that
    /// parse's extension ([`Codestream::extend`]), which has the same main
    /// header: a parse made in any other way is not taken for it.
    identity: u64,
    /// The first bytes of the data parsed, through the length field of the
    /// SOT marker segment that ends the main header, where the main header
    /// can be taken again ([`takes`](Self::takes)); empty otherwise. It
    /// keeps its storage from parse to parse.
    bytes: Vec<u8>,
    /// The main header, where `bytes` holds it.
    head: Head,
    /// Storage of earlier parses for the next to fill.
    spare: Spare,
}

/// Storage of earlier parses, emptied, for the next to fill
/// ([`Codestream::parse_again`]): as much as a texture's parse takes.
#[derive(Default)]
struct Spare {
    tiles: Few<Box<Tile>>,
    components: Vec<Component>,
    comments: Few<Vec<u8>>,
}

impl Spare {
    /// Keeps the storage of `tiles`, emptied, where fewer than
    /// [`SPARE_ITEMS`] are kept.
    fn keep_tiles(&mut self, tiles: &mut [Option<Box<Tile>>]) {
        for t in tiles.iter_mut() {
            if self.tiles.len() == SPARE_ITEMS {
                break;
            }
            if let Some(mut t) = t.take() {
                *t = Tile::default();
                self.tiles.push(t);
            }
        }
    }

    /// Keeps the storage of `cs`'s tiles, components and comments, which a
    /// parse is about to replace, where it is a texture's.
    fn keep(&mut self, cs: &mut Codestream) {
        self.keep_tiles(&mut cs.tiles);
        if cs.siz.components.capacity() <= SPARE_COMPONENTS {
            self.components = std::mem::take(&mut cs.siz.components);
            self.components.clear();
        }
        for comment in cs.comments.iter_mut() {
            if self.comments.len() == SPARE_ITEMS {
                break;
            }
            if comment.data.capacity() <= SPARE_COMMENT_BYTES {
                let mut bytes = std::mem::take(&mut comment.data);
                bytes.clear();
                self.comments.push(bytes);
            }
        }
    }
}

/// What the walk past a main header reads of it beside the codestream's own
/// fields, as it stands once the main header is read.
#[derive(Default)]
struct Head {
    /// Its coding parameters, as its segments give them, finished.
    params: CodingParams,
    /// Its CAP marker segment.
    cap: Option<segments::Cap>,
    /// Its TLM marker segments, which the walk holds the tile-parts to,
    /// as the parser's `tlm` notes them.
    tlm: Vec<(u8, usize, usize)>,
    /// Whether its COD or COC marker segments give HT code-blocks.
    ht: bool,
    /// How many of the codestream's comments it holds.
    comments: usize,
    /// Whether it begins the data, a raw codestream, holds no PPM marker
    /// segment, and the parse warned of nothing before its end.
    plain: bool,
}

impl Again {
    /// Whether a parse of `data` in place of `cs`, the parse this was kept
    /// for, may take its main header again, walking only what follows it
    /// ([`Parser::past`]): where `data` begins with the bytes kept.
    ///
    /// Those are the main header's, of a raw codestream, and the four after
    /// it, kept only where the parse warned of nothing before the main
    /// header's end and the header holds no PPM marker segment
    /// ([`keep`](Self::keep)). The parse then read the main header from
    /// its own bytes: each marker segment ended where its length says, on
    /// a marker that may follow it or where a search for the next such
    /// marker from its body found it, and the header ended where an SOT or
    /// EOC marker begins. So its walk read no byte past the length field of
    /// the SOT marker segment, which tells whether the last segment ends on
    /// it, and checked against the end of the data no position past that
    /// field, which data at least as long passes alike. Data that begins
    /// with the same bytes, parsed in the same mode under the same limits,
    /// has the same main header, read to the same marker segments and
    /// parameters, warning of nothing.
    fn takes(&self, cs: &Codestream, data: &[u8]) -> bool {
        self.identity == cs.cache_identity
            && !self.bytes.is_empty()
            && data.starts_with(&self.bytes)
    }

    /// Keeps the main header of `cs`, just parsed from `data`, where it can
    /// be taken again ([`takes`](Self::takes)), with what the walk past it
    /// read of it, which the parse left in `head`.
    fn keep(&mut self, cs: &Codestream, data: &[u8]) {
        self.identity = cs.cache_identity;
        self.bytes.clear();
        let through = cs.main_end + 4;
        if self.head.plain
            && through <= data.len()
            && through <= AGAIN_HEADER_BYTES
            && self.bytes.try_reserve(through).is_ok()
        {
            self.bytes.extend_from_slice(&data[..through]);
        }
    }
}

impl Codestream {
    /// Identifies exactly the immutable data parsed, not a longer prefix.
    pub(crate) fn cache_identity(&self, len: usize) -> Option<u64> {
        (len == self.data_len).then_some(self.cache_identity)
    }

    /// Parses a raw codestream or a JP2 file.
    ///
    /// `options` are a [`Mode`], [`Limits`], or [`ParseOptions`] for both;
    /// what they leave unsaid is lenient, with the default limits. An image
    /// larger than the limits allow is refused before anything it sizes is
    /// allocated. What else the parse holds grows with the length of `data`.
    ///
    /// # Errors
    ///
    /// [`Error::NotJpeg2000`]; [`Error::Truncated`] where the data ends
    /// inside the main header or before the SOT or EOC marker that ends it,
    /// or, in a JP2 file, before the codestream box begins; [`Error::Invalid`] and [`Error::Unsupported`] for headers or
    /// JP2 boxes that cannot be decoded; [`Error::LimitExceeded`]; and in
    /// strict mode [`Error::Strict`].
    pub fn parse(data: &[u8], options: impl Into<ParseOptions>) -> Result<Self, Error> {
        Self::parsed(data, options.into())
    }

    /// [`parse`](Self::parse), compiled here once, whatever its callers give
    /// for the options.
    fn parsed(data: &[u8], options: ParseOptions) -> Result<Self, Error> {
        Parser::<()>::new(data, options.mode, options.limits)?.run(None)
    }

    /// Parses the main header `data` begins with alone, as a codestream of
    /// no tile-part, which decodes to mid-grey.
    ///
    /// Its decodes give every tile missing, each sample at the middle of
    /// its component's range, with [`Warning::Truncated`]. It is for the first bytes of a stream, which [`parse`](Self::parse)
    /// refuses as [`Error::Truncated`] until they hold the SOT marker that
    /// ends the main header, since a longer prefix may hold more of its
    /// marker segments: a viewer shows such a decode at the image's size,
    /// in its pixel format, where it would show a decode of the texture.
    /// The main header's marker segments that `data` holds whole are read,
    /// up to its first SOT or EOC marker; a segment the data ends inside is
    /// not, nor anything from the first SOT marker on. So its levels,
    /// [registration](Self::registration) and [comments](Self::comments)
    /// may not be those of a parse of the whole codestream, whose main
    /// header can hold more segments. Once more of the data has come,
    /// [`extend`](Self::extend) and [`parse_again`](Self::parse_again)
    /// parse it as `parse` does.
    ///
    /// A codestream whose EOC marker follows its main header parses as it
    /// does with `parse`, with [`Warning::NoTileParts`]. Strict mode, which
    /// fails on every warning, refuses the rest as
    /// `Error::Strict(Warning::Truncated)`, as it refuses a prefix that holds
    /// the SOT marker.
    ///
    /// # Examples
    ///
    /// ```
    /// // An 8x8 texture, encoded as Second Life uploads it, of which only
    /// // the main header has come.
    /// let pixels: Vec<u8> = (0..64).map(|i| i * 4).collect();
    /// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    ///     .encode(&pnj2k::ImageRef::new(&pixels, 8, 8, 8, 1))?;
    /// let sot = bytes.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
    /// let header = &bytes[..sot];
    ///
    /// let mode = pnj2k::Mode::Lenient;
    /// assert_eq!(
    ///     pnj2k::Codestream::parse(header, mode).unwrap_err(),
    ///     pnj2k::Error::Truncated
    /// );
    /// let cs = pnj2k::Codestream::parse_main_header(header, mode)?;
    /// let image = pnj2k::Decoder::new().decode(&cs, header, &pnj2k::DecodeRequest::new())?;
    /// assert_eq!((image.width(), image.height()), (8, 8));
    /// assert!(image.as_u8().unwrap().iter().all(|&v| v == 128));
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`parse`](Self::parse), but for a prefix that ends before the
    /// SOT marker that ends the main header, which is
    /// [`Error::Truncated`] only where the data ends before its SIZ, COD
    /// and QCD marker segments are whole.
    pub fn parse_main_header(data: &[u8], options: impl Into<ParseOptions>) -> Result<Self, Error> {
        Self::main_header_parsed(data, options.into())
    }

    /// [`parse_main_header`](Self::parse_main_header), compiled here once.
    fn main_header_parsed(data: &[u8], options: ParseOptions) -> Result<Self, Error> {
        let mut parser = Parser::<()>::new(data, options.mode, options.limits)?;
        parser.alone = true;
        parser.run(None)
    }

    /// A summary of the main header.
    ///
    /// Its coding style is that of the main header's COD marker segment,
    /// as the parse read it, past any damage it worked around; of a main
    /// header holding two, the later one, which the parse uses. A
    /// [`probe`](crate::probe) of the same data gives the same summary
    /// unless the main header breaks a rule of where its segments lie, as
    /// the probe's documentation says.
    #[must_use]
    pub fn info(&self) -> Info {
        let s = &self.siz;
        let cod = self.cod;
        let precision = s.components.iter().map(|c| c.precision).max().unwrap_or(0);
        Info {
            width: s.x1 - s.x0,
            height: s.y1 - s.y0,
            x_offset: s.x0,
            y_offset: s.y0,
            components: s.components.len() as u16,
            precision,
            signed: s.components.iter().any(|c| c.signed),
            subsampled: s.components.iter().any(|c| c.dx != 1 || c.dy != 1),
            tile_width: s.tw,
            tile_height: s.th,
            tiles: s.tiles(),
            levels: cod.style.levels,
            layers: cod.layers,
            progression: cod.progression,
            reversible: cod.style.reversible,
            colour_transform: cod.mct,
            code_block_width: 1 << cod.style.xcb,
            code_block_height: 1 << cod.style.ycb,
            code_block_style: cod.style.block_style,
            precincts: probe::Precincts::of(&cod),
            sop: cod.sop,
            eph: cod.eph,
            profile: s.rsiz,
            profile_number: self.prf,
            corresponding_profile: self.cpf,
            jp2: self.jp2.is_some(),
        }
    }

    /// The components, as the SIZ marker segment describes them.
    #[must_use]
    pub fn components(&self) -> &[Component] {
        &self.siz.components
    }

    /// What the parse worked around.
    #[must_use]
    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    /// The comment marker segments, main header first.
    #[must_use]
    pub fn comments(&self) -> &[Comment] {
        &self.comments
    }

    /// Each component's registration offset (CRG, T.800 A.9.1), horizontal
    /// then vertical.
    ///
    /// An offset is how far the component's samples lie right of and below
    /// the reference grid points they are numbered for, in 65,536ths of the
    /// component's sample separation. Empty where the main header holds no
    /// CRG marker segment, as most do not.
    ///
    /// The offsets change no sample. A decode that
    /// [interpolates](crate::DecodeRequest::interpolate) places each
    /// component's samples by them.
    #[must_use]
    pub fn registration(&self) -> &[(u16, u16)] {
        &self.registration
    }

    /// The JP2 header, where the data is a JP2 file.
    #[must_use]
    pub fn jp2_header(&self) -> Option<&Jp2Header> {
        self.jp2.as_ref()
    }

    /// The mode the codestream was parsed in, which its decodes keep.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The limits the codestream was parsed with, which its decodes keep.
    #[must_use]
    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The most resolution levels a decode of the whole image can discard
    /// ([`DecodeRequest::reduce`](crate::DecodeRequest::reduce)): the fewest
    /// decomposition levels any tile-component has.
    ///
    /// The levels are counted under the precedence of T.800 A.6.1. A tile
    /// whose tile-part headers set none of its own, or that the data does not
    /// reach, counts with the main header's.
    #[must_use]
    pub fn max_reduce(&self) -> u8 {
        let mut levels = u8::MAX;
        let mut main = false;
        for t in &self.tiles {
            match t.as_deref().and_then(|t| t.own.as_ref()) {
                Some(p) => levels = levels.min(p.comps.min_levels()),
                None => main = true,
            }
        }
        if main {
            levels = levels.min(self.main_params.comps.min_levels());
        }
        levels
    }

    /// The most resolution levels a decode of the whole image can discard
    /// and still give at least `width` by `height` pixels.
    ///
    /// It is for a decode that will be shown at that size, or scaled down to
    /// it. 0 where the image itself is smaller either way, and never past
    /// [`max_reduce`](Self::max_reduce), so a decode takes it as it is.
    ///
    /// The pixels are those of components subsampled alike. Where they
    /// differ, they are those of a decode to
    /// [sRGB](crate::DecodeRequest::srgb), the fewest that a decode which
    /// [upsamples](crate::DecodeRequest::upsample) them gives, and each
    /// component keeps a sample to upsample.
    ///
    /// # Examples
    ///
    /// ```
    /// let grey = vec![128u8; 640 * 480];
    /// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::new())
    ///     .encode(&pnj2k::ImageRef::new(&grey, 640, 480, 640, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    ///
    /// // A thumbnail of at least 100 by 100.
    /// let req = pnj2k::DecodeRequest::new().reduce(cs.reduce_for(100, 100));
    /// let image = pnj2k::Decoder::new().decode(&cs, &bytes, &req)?;
    /// assert_eq!((image.width(), image.height()), (160, 120));
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[must_use]
    pub fn reduce_for(&self, width: u32, height: u32) -> u8 {
        let siz = &self.siz;
        let grid = Rect {
            x0: siz.x0,
            y0: siz.y0,
            x1: siz.x1,
            y1: siz.y1,
        };
        let samples = |c: &Component| component_rect(grid, c.dx.into(), c.dy.into());
        let first = &siz.components[0];
        let alike = siz
            .components
            .iter()
            .all(|c| (c.dx, c.dy) == (first.dx, first.dy));
        // The fewest pixels a decode of the whole image gives: one to sRGB
        // is at the default size, smaller than the grid where the
        // subsamplings have a common divisor.
        let image = if alike {
            samples(first)
        } else {
            let m = crate::decoder::default_pitch(siz).into();
            component_rect(grid, m, m)
        };
        let holds = |reduce: u8| {
            let at = |rect| rect_at_level(rect, reduce.into());
            let pixels = at(image);
            pixels.width() >= width.max(1)
                && pixels.height() >= height.max(1)
                // There is nothing to upsample of a component left no sample.
                && (alike || siz.components.iter().all(|c| !at(samples(c)).is_empty()))
        };
        (1..=self.max_reduce())
            .rev()
            .find(|&reduce| holds(reduce))
            .unwrap_or(0)
    }

    /// The code-block style flags of a tile-component, by bit as
    /// [`Info::code_block_style`] gives the main header's: those of
    /// component `component` in tile `tile`, the tiles numbered in raster
    /// order from 0. `None` where the codestream has no such tile or
    /// component.
    ///
    /// The style is the one a decode uses, under the precedence of T.800
    /// A.6.1: of the tile's COC for the component, the tile's COD, the main
    /// header's COC for it and the main header's COD, the first there is. A
    /// tile whose tile-part headers set none of their own, or that the data
    /// does not reach, has the main header's. So a tile-component may code
    /// HT code-blocks (bit 6, 0x40) where the main header's COD does not,
    /// or Part 1 ones where it gives HT code-blocks.
    ///
    /// # Examples
    ///
    /// ```
    /// use pnj2k::encode::BlockStyle;
    ///
    /// let grey = vec![128u8; 8 * 8];
    /// let params = pnj2k::EncodeParams::builder()
    ///     .block_style(BlockStyle::HT)
    ///     .build()?;
    /// let bytes = pnj2k::Encoder::new(params).encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// assert_eq!(cs.code_block_style(0, 0), Some(0x40)); // HT code-blocks
    /// assert_eq!(cs.code_block_style(0, 1), None); // one component
    /// assert_eq!(cs.code_block_style(1, 0), None); // one tile
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[must_use]
    pub fn code_block_style(&self, tile: u32, component: u16) -> Option<u8> {
        if tile >= self.siz.tiles() {
            return None;
        }
        let comps = &self.tile_params(tile).comps;
        let c = usize::from(component);
        (c < comps.len()).then(|| comps[c].style.block_style)
    }

    /// Extends the parsed codestream with a longer prefix of the same data.
    ///
    /// Headers are parsed again. Packet reading resumes at each tile's first
    /// incomplete packet. Completed packets are reused unless parameters,
    /// tile-parts or packed-header placement changed, in which case the tile
    /// is read again from its start. Decodes and [`reach`](Self::reach) with
    /// exactly `data` reuse the cached packets, and give what they give for
    /// `data` parsed afresh: samples, reach and warnings alike, whatever the
    /// decode discards.
    ///
    /// Beside the packets, the codestream keeps the working memory of their
    /// reading for the next extension; a clone takes none of it. It keeps
    /// what [`parse_again`](Self::parse_again) kept too, so a file that comes
    /// in pieces does not cost the next one its main header.
    ///
    /// # Examples
    ///
    /// ```
    /// // An 8x8 mid-grey texture, encoded as Second Life uploads it.
    /// let grey = vec![128u8; 8 * 8];
    /// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    ///     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
    ///
    /// let mut cs = pnj2k::Codestream::parse(&bytes[..bytes.len() - 6], pnj2k::Mode::Lenient)?;
    /// assert!(!cs.reach(&bytes[..bytes.len() - 6])?.is_complete());
    /// cs.extend(&bytes)?;
    /// assert!(cs.reach(&bytes)?.is_complete());
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::DataMismatch`] where `data` does not begin with the data
    /// already parsed; as [`parse`](Self::parse); and in strict mode
    /// [`Error::Strict`] for damaged packets.
    pub fn extend(&mut self, data: &[u8]) -> Result<(), Error> {
        self.check_data(data)?;
        let mut next = Self::parsed(
            data,
            ParseOptions {
                mode: self.mode,
                limits: self.limits,
            },
        )?;
        // The longer data begins with the bytes a main header was kept for,
        // compared here and not by the digest alone: so `next` read the same
        // header from them, and what was kept for `self` holds for both.
        let kept = self.again.0.as_ref().is_some_and(|a| a.takes(self, data));
        // Until the read ends, `self` keeps its headers, with a new
        // identity and no packets: so a failure, or a panic that the C API
        // catches, leaves a codestream whose decodes read its packets again
        // (`tests::a_panic_inside_extend_keeps_the_headers_it_had`).
        self.cache_identity = new_identity();
        if kept && let Some(again) = &mut self.again.0 {
            again.identity = self.cache_identity;
        }
        let mut packets = self.packets.take().unwrap_or_default();
        crate::decoder::read_packets(&next, data, self, &mut packets)?;
        next.packets = Some(packets);
        next.again = std::mem::take(&mut self.again);
        if kept && let Some(again) = &mut next.again.0 {
            again.identity = next.cache_identity;
        }
        *self = next;
        Ok(())
    }

    /// Parses `data` in place of the data parsed, with the mode and limits
    /// the codestream was parsed with: it is then what
    /// [`parse`](Self::parse) gives with them, made
    /// with what can be taken again of this parse. A program that decodes
    /// one texture after another, as a viewer does, keeps one codestream
    /// for them all.
    ///
    /// Where `data` begins with the main header this method parsed last,
    /// and the four bytes after it, and that parse read the main header
    /// from its own bytes, warning of nothing, the main header is taken
    /// again and only what follows it is parsed: so it is for the longer
    /// prefixes of a texture as they arrive, and for textures that share
    /// their main header, whether or not the last was
    /// [extended](Self::extend) in between. The bytes themselves are
    /// compared, never a digest of them. As after any parse, decodes are
    /// handed `data` or a longer prefix of it, and nothing a decoder keeps
    /// for one parse is taken for another.
    ///
    /// Beside the parse, the codestream keeps those bytes, up to 4 KiB, and
    /// the storage of a tile or two for the next parse.
    ///
    /// # Examples
    ///
    /// ```
    /// // Two 8x8 textures, encoded as Second Life uploads them.
    /// let texture = |level: u8| {
    ///     pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    ///         .encode(&pnj2k::ImageRef::new(&[level; 64], 8, 8, 8, 1))
    /// };
    /// let textures = [texture(64)?, texture(192)?];
    ///
    /// // One codestream and one decoder for every texture.
    /// let mut cs = pnj2k::Codestream::parse(&textures[0], pnj2k::Mode::Lenient)?;
    /// let mut decoder = pnj2k::Decoder::new();
    /// for data in &textures {
    ///     cs.parse_again(data)?;
    ///     let image = decoder.decode(&cs, data, &pnj2k::DecodeRequest::new())?;
    ///     assert_eq!((image.width(), image.height()), (8, 8));
    /// }
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`parse`](Self::parse). The codestream is then left as it was.
    pub fn parse_again(&mut self, data: &[u8]) -> Result<(), Error> {
        let mut again = self.again.0.take().unwrap_or_default();
        let parsed = if again.takes(self, data) {
            #[cfg(test)]
            HEADERS_TAKEN.set(HEADERS_TAKEN.get() + 1);
            self.parse_past_main_header(data, &mut again)
        } else {
            self.parse_whole(data, &mut again)
        };
        self.again.0 = Some(again);
        parsed
    }

    /// Parses `data`, whose main header is the one `again` kept
    /// ([`Again::takes`]), past that header alone, as
    /// [`parse_again`](Self::parse_again) does; changes nothing where that
    /// fails.
    fn parse_past_main_header(&mut self, data: &[u8], again: &mut Again) -> Result<(), Error> {
        let Some(qcd) = &again.head.params.qcd else {
            unreachable!("a main header kept holds QCD")
        };
        let spare = std::mem::take(&mut again.spare);
        let mut parser = Parser::<()>::past(data, self, &again.head, spare);
        let main = Main {
            siz: &self.siz,
            params: &again.head.params,
            cod: &self.cod,
            qcd,
            end: self.main_end,
        };
        parser.set_spared(main.siz, main.end);
        let rest = parser.rest(&main, Some(&self.main_params));
        again.spare = std::mem::take(&mut parser.spare);
        let rest = rest?;
        again.spare.keep_tiles(&mut self.tiles);
        self.tiles = rest.tiles;
        self.tile_parts = rest.tile_parts;
        self.truncated = parser.truncated;
        self.kinds = parser.w.kinds();
        self.warnings = parser.w.into_few();
        self.comments.truncate(again.head.comments);
        for comment in parser.comments.into_vec() {
            self.comments.push(comment);
        }
        self.data_len = data.len();
        self.data_digest = digest(data);
        self.packets = None;
        self.cache_identity = new_identity();
        again.identity = self.cache_identity;
        Ok(())
    }

    /// Parses `data` whole in place of the data parsed, as
    /// [`parse_again`](Self::parse_again) does, keeping its main header in
    /// `again` where it can be taken again; changes nothing where that
    /// fails.
    fn parse_whole(&mut self, data: &[u8], again: &mut Again) -> Result<(), Error> {
        let mut parser = Parser::<()>::new(data, self.mode, self.limits)?;
        parser.spare = std::mem::take(&mut again.spare);
        let next = parser.run(Some(&mut again.head))?;
        again.spare.keep(self);
        again.keep(&next, data);
        *self = next;
        Ok(())
    }

    /// How much of the codestream `data` holds, found without decoding.
    ///
    /// For each number of discarded levels, it gives the quality layers whose
    /// packets are wholly present. A decode of the same data reports the
    /// same.
    ///
    /// # Errors
    ///
    /// [`Error::DataMismatch`] where `data` does not begin with the data the
    /// codestream was parsed from; [`Error::LimitExceeded`]; and in strict
    /// mode [`Error::Strict`] for damaged packets.
    pub fn reach(&self, data: &[u8]) -> Result<Reach, Error> {
        crate::decoder::reach(self, data)
    }

    /// Returns the prefix length containing each complete quality layer at
    /// full resolution.
    ///
    /// Counts through the last packet in that layer or any earlier layer.
    /// Scans packets once without decoding samples.
    ///
    /// For a whole, undamaged codestream, these are the shortest such prefixes,
    /// with an exception for PPM or PPT headers. A prefix ending before an
    /// SOP can retain a packet whose packed header a longer prefix cuts.
    ///
    /// # Examples
    ///
    /// ```
    /// let grey = vec![128u8; 64 * 64];
    /// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    ///     .encode(&pnj2k::ImageRef::new(&grey, 64, 64, 64, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let ends = cs.layer_ends(&bytes)?;
    /// for (layer, &end) in ends.iter().enumerate() {
    ///     let prefix = &bytes[..end as usize];
    ///     let held = pnj2k::Codestream::parse(prefix, pnj2k::Mode::Lenient)?.reach(prefix)?;
    ///     assert!(held.layers(0) >= Some(layer as u16 + 1));
    /// }
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// As [`reach`](Self::reach).
    pub fn layer_ends(&self, data: &[u8]) -> Result<Vec<u64>, Error> {
        crate::decoder::layer_ends(self, data)
    }

    /// The markers the codestream holds outside its packet data, as the
    /// parse met them, each in the order it was first met with how many
    /// times. That is SOC, SIZ and the main header's marker segments; each
    /// tile-part's SOT, header segments and SOD; the codes 0xFF30 to
    /// 0xFF3F, which carry no segment; markers a header may not hold; and
    /// EOC. A codestream of four tile-parts holds SOT and SOD four times.
    ///
    /// Where damage leads the parse past bytes, as a length that lands on
    /// no marker does, the list is of the markers the parse met, as its
    /// [`warnings`](Self::warnings) describe what it passed over. A prefix
    /// gives those its bytes hold.
    ///
    /// A parse keeps no such list: this parses `data` again, as far as the
    /// codestream was parsed and as it was, a main header read alone
    /// ([`parse_main_header`](Self::parse_main_header)) alone again, noting
    /// each marker. It costs a parse. It
    /// comes with the `markers` feature: that parse is a second
    /// instantiation of the parser, and without the feature every other
    /// parse and decode compiles as though it did not exist.
    ///
    /// # Examples
    ///
    /// ```
    /// let grey = vec![128u8; 8 * 8];
    /// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    ///     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let markers = cs.markers(&bytes)?;
    /// assert_eq!(markers[0].code, 0xFF4F); // SOC
    /// let sot = markers.iter().find(|m| m.code == 0xFF90).unwrap();
    /// assert_eq!(sot.count, 1); // one tile-part
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::DataMismatch`] where `data` does not begin with the data
    /// the codestream was parsed from.
    #[cfg(feature = "markers")]
    #[cfg_attr(docsrs, doc(cfg(feature = "markers")))]
    pub fn markers(&self, data: &[u8]) -> Result<Vec<MarkerCount>, Error> {
        self.check_data(data)?;
        let data = &data[..self.data_len];
        let mut log = Markers::default();
        let mut parser = Parser::new(data, self.mode, self.limits)?;
        parser.alone = self.alone;
        parser.logged(None, &mut log)?;
        Ok(log.0)
    }

    /// The pixel format, width and height a decode of `req` gives.
    ///
    /// They are worked out from the headers without decoding: what
    /// [`Decoder::decode`](crate::Decoder::decode) gives, and the size of
    /// buffer [`Decoder::decode_into`](crate::Decoder::decode_into) needs.
    ///
    /// # Examples
    ///
    /// ```
    /// // An 8x8 mid-grey texture, encoded as Second Life uploads it.
    /// let grey = vec![128u8; 8 * 8];
    /// let bytes = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
    ///     .encode(&pnj2k::ImageRef::new(&grey, 8, 8, 8, 1))?;
    ///
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Lenient)?;
    /// let req = pnj2k::DecodeRequest::new().reduce(1);
    /// let shape = cs.decoded_shape(&req)?;
    /// assert_eq!(shape.format, pnj2k::decode::PixelFormat::Gray8);
    /// assert_eq!((shape.width, shape.height), (4, 4));
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// The [`Error::InvalidRequest`] and [`Error::Invalid`] a decode of
    /// `req` into pixels fails with, whatever the data holds: components
    /// that are not in the image, a format whose channels differ from them,
    /// channels of different sizes, more than four with no format,
    /// [floating-point planes](crate::DecodeRequest::float_planes), or more
    /// levels discarded than a tile-component the decode comes to has. A
    /// `reduce` no larger than [`max_reduce`](Self::max_reduce) never fails
    /// this way.
    /// For a request that asks for [sRGB](crate::DecodeRequest::srgb), also
    /// the errors it lists, [`Error::Unsupported`] among them; and
    /// [`Error::OutOfMemory`] where the system refuses memory for a JP2
    /// file's channel order or the tables of its ICC profile.
    pub fn decoded_shape(
        &self,
        req: &crate::DecodeRequest<'_>,
    ) -> Result<crate::decode::DecodedShape, Error> {
        crate::decoder::decoded_shape(self, req)
    }

    /// The size of mip level `level` of a decode of `req`: the image it
    /// gives ([`decoded_shape`](Self::decoded_shape)) halved `level` times
    /// each way, rounded down and at least 1, as a GPU's mip chain is
    /// ([`Decoder::decode_rows`](crate::Decoder::decode_rows)).
    ///
    /// # Errors
    ///
    /// As [`decoded_shape`](Self::decoded_shape), and
    /// [`Error::InvalidRequest`] where `level` is 32 or more.
    #[cfg(feature = "rows")]
    #[cfg_attr(docsrs, doc(cfg(feature = "rows")))]
    pub fn mip_size(&self, req: &crate::DecodeRequest<'_>, level: u8) -> Result<(u32, u32), Error> {
        crate::decoder::mip_size_of(self, req, level)
    }

    /// The packets [`extend`](Self::extend) read, where they were read from
    /// exactly `data`.
    pub(crate) fn packets_for(&self, data: &[u8]) -> Option<&Packets> {
        self.packets.as_deref().filter(|p| p.len == data.len())
    }

    /// Tile `t`'s coding parameters.
    pub(crate) fn tile_params(&self, t: u32) -> &TileParams {
        self.tiles
            .get(t as usize)
            .and_then(|t| t.as_deref())
            .and_then(|t| t.own.as_ref())
            .unwrap_or(&self.main_params)
    }

    /// How many of the data's first bytes give, with the mode and the
    /// limits, everything a decode's working-memory estimate reads of the
    /// codestream, so that a decoder may keep the estimate for data that
    /// begins with the same bytes: those through the main header, a JP2
    /// file's boxes before it included. They give the image, the
    /// registration offsets and the main header's coding parameters, and
    /// the estimate reads no more where
    ///
    /// - the image has one tile, and the data holds a tile-part of it;
    /// - no tile-part header changes the tile's coding parameters, so that
    ///   they are the main header's; and
    /// - the parse warned of nothing but data that ends before the
    ///   codestream does or goes on past its end, tile-parts out of order,
    ///   what the profile and HT declarations promise, and an Nppm a PPM
    ///   segment's end splits. So it read the main header from its own
    ///   bytes alone: every marker segment ends where its length says and
    ///   holds what its marker allows, and the header ends where an SOT
    ///   marker begins.
    ///
    /// `None` otherwise, where a decoder works the estimate out each time.
    pub(crate) fn estimate_end(&self) -> Option<usize> {
        let plain = |kind: WarningKind| {
            matches!(
                kind,
                WarningKind::Truncated
                    | WarningKind::LengthPastEnd
                    | WarningKind::TrailingData
                    | WarningKind::TilePartOrder
                    | WarningKind::ProfileRestriction
                    | WarningKind::HtRestriction
                    | WarningKind::HtNotDeclared
                    | WarningKind::PackedHeaderSplit
            )
        };
        let tile = self.tiles.first()?.as_deref()?;
        let one = self.siz.tiles() == 1 && !tile.parts.is_empty() && tile.own.is_none();
        (one && self.kinds.iter().all(plain)).then_some(self.main_end)
    }

    /// Checks that `data` begins with the data the codestream was parsed
    /// from: it is as long or longer, and the digest of its first bytes, as
    /// many as were parsed, is the parsed data's.
    pub(crate) fn check_data(&self, data: &[u8]) -> Result<(), Error> {
        match data.get(..self.data_len) {
            Some(parsed) if digest(parsed) == self.data_digest => Ok(()),
            _ => Err(Error::DataMismatch),
        }
    }
}

/// A cache identity no other parse or extension has had: one of 2^64,
/// which a process making a billion a second would not use up in five
/// hundred years.
fn new_identity() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A 64-bit digest of `bytes`, which data that differs in any byte or in
/// length matches by chance about once in 2^64; no defence against data
/// made to match. It reads eight bytes at a time into sixteen lanes, each
/// step a bijection of its lane (an xor, an odd multiply and an xor-shift),
/// so that a word that differs always leaves its lane different. With so
/// many lanes no step waits on another's multiply, and at the instruction
/// sets with a 64-bit vector multiply a step takes eight lanes at once: fast
/// enough to take over the whole of a codestream at every parse and decode.
/// The lanes are integers, so every instruction set gives the same digest.
fn digest(bytes: &[u8]) -> u64 {
    dispatch!(Level::new(), simd => digest_lanes(simd, bytes))
}

/// [`digest`], the compiler taking its lanes in the vectors of `simd`'s
/// instruction set.
#[inline(always)]
fn digest_lanes<S: Simd>(_: S, bytes: &[u8]) -> u64 {
    const LANES: usize = 16;
    let word = |w: &[u8; 8]| u64::from_le_bytes(*w);
    // The fraction of pi, as Blowfish takes it.
    let mut lanes: [u64; LANES] = [
        0x243F_6A88_85A3_08D3,
        0x1319_8A2E_0370_7344,
        0xA409_3822_299F_31D0,
        0x082E_FA98_EC4E_6C89,
        0x4528_21E6_38D0_1377,
        0xBE54_66CF_34E9_0C6C,
        0xC0AC_29B7_C97C_50DD,
        0x3F84_D5B5_B547_0917,
        0x9216_D5D9_8979_FB1B,
        0xD131_0BA6_98DF_B5AC,
        0x2FFD_72DB_D01A_DFB7,
        0xB8E1_AFED_6A26_7E96,
        0xBA7C_9045_F12C_7F99,
        0x24A1_9947_B391_6CF7,
        0x0801_F2E2_858E_FC16,
        0x6369_20D8_7157_4E69,
    ];
    let (blocks, tail) = bytes.as_chunks::<{ 8 * LANES }>();
    for block in blocks {
        let (words, _) = block.as_chunks::<8>();
        for (lane, w) in lanes.iter_mut().zip(words) {
            *lane = step(*lane, word(w));
        }
    }
    let mut h = bytes.len() as u64;
    for lane in lanes {
        h = step(h, lane);
    }
    let (words, rest) = tail.as_chunks::<8>();
    for w in words {
        h = step(h, word(w));
    }
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    h = step(h, word(&last));
    // MurmurHash3's finaliser, so that every input bit reaches every output
    // bit.
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^ h >> 33
}

/// A step of a lane of [`digest`], a bijection of `h` for each word `w`.
#[inline(always)]
fn step(h: u64, w: u64) -> u64 {
    let h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^ h >> 29
}

/// Markers a main header's walk stops at after a marker segment it may not
/// hold: those that may follow one, and a tile-part header's segments,
/// misplaced in turn.
fn met_in_main_header(code: u16) -> bool {
    valid_in_main_header(code) || is_tile_part_segment(code)
}

/// Markers a tile-part header's walk stops at after a marker segment it
/// may not hold: those that may follow one, and an SOT or EOC marker,
/// which ends a header that holds no SOD, as the main header's walk stops
/// at one: the walk does not pass it into the next tile-part.
fn met_in_tile_part_header(code: u16) -> bool {
    valid_in_tile_part_header(code) || code == SOT || code == EOC
}

/// How many codes that carry no segment `MainHeader::lands` looks past to
/// the marker after them; past more, it looks no further.
const LENGTHLESS_RUN: usize = 8;

/// The first position at or after `from`, before `end`, where a marker
/// `accept` takes begins.
///
/// A truncated tile-part is searched to the end of the data, every byte of
/// a streamed prefix's packet data, at each parse. So the search compares
/// [`SEARCH_BLOCK`] bytes at a time with 0xFF, a vector comparison or two,
/// and asks `accept` only of the codes its 0xFF bytes begin, in order:
/// packet data holds an 0xFF in some hundreds of bytes.
fn search(data: &[u8], from: usize, end: usize, accept: impl Fn(u16) -> bool) -> Option<usize> {
    let data = &data[..end.min(data.len())];
    dispatch!(Level::new(), simd => search_in::<_, false>(simd, data, from, &accept))
}

/// The first position at or after `from`, before `end`, where an SOT or
/// EOC marker begins in packet data: where a tile-part may end.
///
/// Packet data holds neither marker: no packet header (T.800 B.10.1) or
/// code-block segment (D.4, D.6) holds an 0xFF before a byte past 0x8F.
/// Only an SOP marker segment's packet number (Nsop, A.8.1), two bytes
/// that may take any value, can hold one before such a byte, the packet
/// number's own or the next packet's first; such a place is passed over.
///
/// Where `FILTER`, each block's bytes are compared with the codes' second
/// bytes too, in the same vectors, and only the 0xFF bytes such a byte
/// follows leave the vector loop: packet data holds none, and the search
/// runs through it without the branch at each 0xFF that [`search`]
/// mispredicts. Through megabytes, more than a core's own caches hold,
/// that makes it about three times as fast, for the search of a whole
/// tile-part that checks its length spans no other. Through less the
/// comparisons cost more than the branch, so a truncated tile-part's
/// search to the end of the data, which a streamed prefix's parse makes,
/// is [`search`]'s.
fn find_sot_or_eoc<const FILTER: bool>(data: &[u8], from: usize, end: usize) -> Option<usize> {
    let data = &data[..end.min(data.len())];
    let accept = |c: u16| c == SOT || c == EOC;
    let mut at =
        dispatch!(Level::new(), simd => search_in::<_, FILTER>(simd, data, from, &accept))?;
    while in_packet_number(data, at) {
        at = dispatch!(Level::new(), simd => search_in::<_, FILTER>(simd, data, at + 1, &accept))?;
    }
    Some(at)
}

/// Whether the byte at `at` is one of the two of an SOP marker segment's
/// packet number (Nsop, T.800 A.8.1), which an SOP marker and a length of
/// 4 come before. Packet data holds no other 0xFF before 0x91.
fn in_packet_number(data: &[u8], at: usize) -> bool {
    const SOP_START: [u8; 4] = [0xFF, 0x91, 0, 4];
    let starts = |from: Option<usize>| from.is_some_and(|f| data[f..f + 4] == SOP_START);
    starts(at.checked_sub(4)) || starts(at.checked_sub(5))
}

/// The bytes [`search`] compares with 0xFF at a time: one AVX-512 register.
const SEARCH_BLOCK: usize = 64;

/// [`search`] to the end of `data`, in the vectors of `simd`'s instruction
/// set; where `ENDS`, for SOT and EOC alone ([`find_sot_or_eoc`]), which
/// `accept` must take no more than.
#[inline(always)]
fn search_in<S: Simd, const ENDS: bool>(
    simd: S,
    data: &[u8],
    from: usize,
    accept: &impl Fn(u16) -> bool,
) -> Option<usize> {
    let code = |i: usize| u16::from_be_bytes([0xFF, data[i + 1]]);
    let ff = u8x64::splat(simd, 0xFF);
    let (sot, eoc) = (u8x64::splat(simd, 0x90), u8x64::splat(simd, 0xD9));
    let mut at = from;
    // Blocks with a byte after them, which a marker that begins with a
    // block's last byte ends with.
    while at < data.len().saturating_sub(SEARCH_BLOCK) {
        let block = u8x64::from_slice(simd, &data[at..at + SEARCH_BLOCK]);
        let mut ffs = block.simd_eq(ff).to_bitmask();
        if ENDS {
            // The 0xFF bytes the second byte of an SOT or EOC marker
            // follows in the block, and its last, whose next byte is the
            // next block's.
            let seconds = (block.simd_eq(sot) | block.simd_eq(eoc)).to_bitmask();
            ffs &= seconds >> 1 | 1 << (SEARCH_BLOCK - 1);
        }
        while ffs != 0 {
            let i = at + ffs.trailing_zeros() as usize;
            if accept(code(i)) {
                return Some(i);
            }
            ffs &= ffs - 1;
        }
        at += SEARCH_BLOCK;
    }
    while at < data.len().saturating_sub(1) {
        if data[at] == 0xFF && accept(code(at)) {
            return Some(at);
        }
        at += 1;
    }
    None
}

/// Skips the marker segment of an unexpected code at `pos`: by its length
/// where that lands on a marker `valid` takes or on `end`, otherwise by
/// searching forward for one. Where the data may be a `prefix` that ends
/// at `end`, a length that lands on an 0xFF byte that ends it, the first of
/// a marker's code, lands too: a longer prefix holds the rest of the code.
fn skip_unexpected(
    data: &[u8],
    pos: usize,
    end: usize,
    code: u16,
    valid: fn(u16) -> bool,
    prefix: bool,
) -> usize {
    if code >= 0xFF00
        && let Some(len) = u16_at(data, pos + 2).filter(|_| pos + 4 <= end)
    {
        let next = pos + 2 + usize::from(len);
        if len >= 2
            && (next == end
                || prefix && next + 1 == end && data[next] == 0xFF
                || u16_at(data, next).is_some_and(|c| next + 2 <= end && valid(c)))
        {
            return next;
        }
    }
    search(data, pos + 1, end, valid).unwrap_or(end)
}

/// A main header's markers, walked from SIZ to its end without allocating:
/// as a parse reads them and as a probe does, so that the two find the
/// same marker segments in a damaged header. It notes each marker past SIZ
/// it meets in `log`.
struct MainHeader<'a, L: MarkerLog = ()> {
    data: &'a [u8],
    end: usize,
    /// Whether the codestream lies in a codestream box that is whole, and
    /// so ends at `end`: a marker segment that runs past it has a wrong
    /// length. Otherwise the data may be a prefix that ends inside the
    /// segment, which a longer one holds the rest of, unless it ends as a
    /// codestream does ([`ends_whole`](Self::ends_whole)).
    whole: bool,
    /// Where the next marker starts.
    pos: usize,
    log: L,
}

/// What a main header's walk meets next.
enum Marker<'a> {
    /// A marker segment a main header may hold, and whether its length
    /// was wrong.
    Segment {
        code: u16,
        pos: usize,
        body: &'a [u8],
        bad_length: bool,
    },
    /// A marker a main header may not hold, skipped.
    Unexpected { code: u16, pos: usize },
    /// An SOT or EOC marker, where the main header ends; the walk stays on
    /// it.
    End,
    /// The data ends between marker segments, before the SOT or EOC
    /// marker that ends a main header (T.800 A.4.2, A.4.4). Only a
    /// codestream box that is whole ends the main header there; other data
    /// may be a prefix, which a longer one holds more segments of.
    Out,
}

impl<'a, L: MarkerLog> MainHeader<'a, L> {
    /// The walk of the main header that starts at `pos` and ends by
    /// `end`, the end of a codestream box that is whole where `whole`,
    /// noting the markers it meets in `log`.
    fn new(data: &'a [u8], end: usize, pos: usize, whole: bool, log: L) -> Self {
        Self {
            data,
            end,
            whole,
            pos,
            log,
        }
    }

    fn code(&self, pos: usize) -> Option<u16> {
        u16_at(self.data, pos).filter(|_| pos + 2 <= self.end)
    }

    /// The next marker, past lengthless ones.
    ///
    /// # Errors
    ///
    /// As [`MainHeader::segment`] for a marker segment, and
    /// [`Error::Truncated`] where the data ends inside another or its
    /// length.
    fn next(&mut self) -> Result<Marker<'a>, Error> {
        loop {
            let pos = self.pos;
            let Some(code) = self.code(pos) else {
                return if pos <= self.end {
                    Ok(Marker::Out)
                } else {
                    Err(Error::Truncated)
                };
            };
            if code == SOT || code == EOC {
                return Ok(Marker::End);
            }
            if is_lengthless(code) {
                self.log.met(code);
                self.pos += 2;
                continue;
            }
            if is_main_header_segment(code) {
                let (body, bad_length) = self.segment()?;
                self.log.met(code);
                return Ok(Marker::Segment {
                    code,
                    pos,
                    body,
                    bad_length,
                });
            }
            // A prefix that ends inside the segment, or its length, holds
            // too little to tell where it ends.
            if code >= 0xFF00 && self.runs_past(pos) && !self.ends_whole(pos) {
                return Err(Error::Truncated);
            }
            self.log.met(code);
            // Data that ends on an 0xFF byte ends with no EOC marker, so
            // only a whole codestream box ends the codestream there.
            let prefix = !self.whole;
            self.pos = skip_unexpected(self.data, pos, self.end, code, met_in_main_header, prefix);
            return Ok(Marker::Unexpected { code, pos });
        }
    }

    /// The body of the marker segment the walk is on, and whether its
    /// length was wrong; the walk moves past it. The main header must be
    /// whole.
    ///
    /// A length that ends neither on a marker nor at the end of the data
    /// is wrong: the segment is taken to run to the next marker valid in a
    /// main header, found by searching forward. Where there is none, the
    /// length is kept; if it ends on bytes that are not a marker, nothing
    /// after it is read, and the main header ends with the data, which only
    /// a codestream box that is whole allows ([`Marker::Out`]).
    ///
    /// A length that runs past the end of the data is wrong only where the
    /// codestream ends with the data ([`ends_whole`](Self::ends_whole)).
    /// Otherwise the data may be a prefix that ends inside the segment, and
    /// its bytes are not searched: packed packet headers, registration
    /// offsets, quantisation steps and comments hold byte pairs a marker
    /// begins with.
    ///
    /// # Errors
    ///
    /// [`Error::Truncated`] where the segment runs past the data that may
    /// be a prefix, or past the data and any marker after it, and
    /// [`Error::Invalid`] for a length under 2.
    fn segment(&mut self) -> Result<(&'a [u8], bool), Error> {
        let pos = self.pos;
        let len = u16_at(self.data, pos + 2)
            .filter(|_| pos + 4 <= self.end)
            .ok_or(Error::Truncated)?;
        if len < 2 {
            return Err(Error::Invalid {
                what: "marker segment length",
                offset: pos,
            });
        }
        let mut next = pos + 2 + usize::from(len);
        let mut bad_length = false;
        if next > self.end && !self.ends_whole(pos) {
            return Err(Error::Truncated);
        }
        if next > self.end || !self.lands(next) {
            match search(self.data, pos + 4, self.end, valid_in_main_header) {
                // The length was right, and the damage lies after it.
                Some(f) if f == next => {}
                Some(f) => {
                    bad_length = true;
                    next = f;
                }
                None if next > self.end => return Err(Error::Truncated),
                None => {
                    if self.code(next).is_some_and(|c| c < 0xFF00) {
                        self.pos = self.end;
                        return Ok((&self.data[pos + 4..next], true));
                    }
                }
            }
        } else if self
            .code(next)
            .is_some_and(|c| is_tile_part_segment(c) && !is_main_header_segment(c))
        {
            // The length ends on a tile-part header's segment, which is
            // misplaced here at best: a main header's segment within the
            // length that ends on a marker in turn is likelier where this
            // one ends.
            let mut from = pos + 4;
            while let Some(f) = search(self.data, from, next, valid_in_main_header) {
                if self.lands_where(f, false) {
                    bad_length = true;
                    next = f;
                    break;
                }
                from = f + 1;
            }
        }
        self.pos = next;
        Ok((&self.data[pos + 4..next], bad_length))
    }

    /// Whether a main header segment ending at `at` plausibly ends there:
    /// at the end of the data, or on a marker that may follow it, whose own
    /// length (for a marker segment Part 1 defines) ends on a marker in
    /// turn. Packet data can hold byte pairs that look like main header
    /// markers, but rarely two in a row a segment apart. A code that
    /// carries no segment (0xFF30 to 0xFF3F), which packet data often
    /// holds alone, lands only where the marker after it would. A run of
    /// more than [`LENGTHLESS_RUN`] of them lands: A.1.3 lets any number
    /// come between segments, and packet data holds none so long. The walk
    /// looks no further along it, so that a long run costs each place a
    /// length is tried at a bounded look.
    ///
    /// A marker segment there whose length runs past the data lands where
    /// the data may be a prefix, which a longer one holds the rest of, and
    /// is read in turn; not in a codestream box that is whole.
    fn lands(&self, at: usize) -> bool {
        self.lands_where(at, !self.whole)
    }

    /// [`lands`](Self::lands), a marker segment at `at` whose length runs
    /// past the data landing where `cut`.
    fn lands_where(&self, mut at: usize, cut: bool) -> bool {
        let (data, end) = (self.data, self.end);
        let Some(mut code) = self.code(at) else {
            return true;
        };
        for _ in 0..LENGTHLESS_RUN {
            if !is_lengthless(code) {
                break;
            }
            at += 2;
            let Some(next) = self.code(at) else {
                return true;
            };
            code = next;
        }
        if is_lengthless(code) {
            return true;
        }
        if code < 0xFF30 {
            return false;
        }
        if code == SOT {
            return u16_at(data, at + 2)
                .filter(|_| at + 4 <= end)
                .is_none_or(|l| l == 10);
        }
        if code == EOC {
            return true;
        }
        // A tile-part header's segment here is misplaced, not a sign that
        // the segment before it ends elsewhere: it lands as a main
        // header's does, where its own length ends on a marker.
        if is_part1(code) && !is_main_header_segment(code) && !is_tile_part_segment(code) {
            return false;
        }
        let Some(len) = u16_at(data, at + 2).filter(|_| at + 4 <= end) else {
            return true;
        };
        let after = at + 2 + usize::from(len);
        len >= 2
            && if after > end {
                cut
            } else {
                after + 2 > end || u16_at(data, after).is_some_and(|c| c >= 0xFF30)
            }
    }

    /// Whether the codestream ends with the data, so that a marker segment
    /// at `pos` that runs past the data has a wrong length: it lies in a
    /// codestream box that is whole, or the data ends with an EOC marker
    /// on which the length (Psot) of the last tile-part, after the segment,
    /// lands, or is 0. Packet data holds no SOT marker (but in an SOP
    /// marker segment's packet number), so the last tile-part's begins at
    /// the last SOT code before EOC. A prefix that ends inside a segment
    /// holds no tile-part, but by chance.
    fn ends_whole(&self, pos: usize) -> bool {
        if self.whole {
            return true;
        }
        let (data, end) = (self.data, self.end);
        let Some(eoc) = end.checked_sub(2).filter(|&e| u16_at(data, e) == Some(EOC)) else {
            return false;
        };
        let last = (pos + 4..eoc.saturating_sub(1))
            .rev()
            .find(|&i| data[i] == 0xFF && data[i + 1] == 0x90 && !in_packet_number(data, i));
        last.is_some_and(|sot| {
            sot + 12 <= eoc
                && u16_at(data, sot + 2) == Some(10)
                && u32_at(data, sot + 6).is_some_and(|psot| psot == 0 || psot as usize == eoc - sot)
        })
    }

    /// Whether the marker segment at `pos` runs past the data, or the data
    /// ends inside its length.
    fn runs_past(&self, pos: usize) -> bool {
        u16_at(self.data, pos + 2)
            .filter(|_| pos + 4 <= self.end)
            .is_none_or(|len| pos + 2 + usize::from(len) > self.end)
    }
}

/// The error a main header fails with: where it is cut short inside a
/// codestream box that is whole, starting at `start`, the file is invalid
/// rather than truncated, since no longer prefix of it brings the header
/// more.
pub(crate) fn unextendable(e: Error, whole: bool, start: usize) -> Error {
    match e {
        Error::Truncated if whole => Error::Invalid {
            what: "codestream box that ends inside the main header",
            offset: start,
        },
        e => e,
    }
}

/// A main header, as the walk past it reads it.
struct Main<'h> {
    siz: &'h Siz,
    /// Its coding parameters, finished, with the COD and QCD it holds.
    params: &'h CodingParams,
    cod: &'h Cod,
    qcd: &'h Arc<Quant>,
    /// Where it ends: at its first SOT or EOC marker, or at the end of a
    /// codestream box that is whole.
    end: usize,
}

/// What the walk past a main header gives.
struct Rest {
    tiles: Few<Option<Box<Tile>>>,
    tile_parts: Few<TilePart>,
    /// The coding parameters of a tile whose tile-part headers change none,
    /// where the walk worked them out.
    main_params: Option<TileParams>,
}

/// A parse of a codestream, noting the markers it meets outside packet
/// data in `log` ([`MarkerLog`]): `()` for every parse but
/// [`Codestream::markers`]'s.
struct Parser<'a, L: MarkerLog = ()> {
    data: &'a [u8],
    start: usize,
    end: usize,
    /// Whether the codestream lies in a JP2 codestream box that is whole:
    /// it then ends at `end` whatever a longer prefix of the file holds.
    whole: bool,
    /// Whether the parse reads the main header alone
    /// ([`Codestream::parse_main_header`]): it ends where the data does,
    /// before a marker segment the data ends inside, or at an SOT marker,
    /// and the parse reads no tile-part.
    alone: bool,
    limits: Limits,
    w: Warnings,
    /// Whether the data ends before the codestream does.
    truncated: bool,
    /// A JP2 file's header, and where the boxes checked against SIZ start.
    jp2: Option<(Jp2Header, jp2::Places)>,
    comments: Few<Comment>,
    /// The main header's CRG marker segment, once read.
    registration: Option<Vec<(u16, u16)>>,
    ppm: Vec<(u8, Range<usize>)>,
    /// Every SOT marker met, in order, where the main header holds PPM
    /// marker segments: the tile-part it made, as an index into the
    /// tile-parts, or `None` where none was made.
    sots: Vec<Option<u32>>,
    /// Whether the header being read has held a POC marker segment.
    poc_seen: bool,
    /// The COC, QCC and RGN marker segments the header being read has
    /// held: the code, the component it names, and where it starts.
    named: Vec<(u16, u16, usize)>,
    /// The indices the header being read has given its TLM, PLT, PPM, PPT
    /// and PLM marker segments (Ztlm, Zplt, Zppm, Zppt, Zplm), a bit for
    /// each.
    indices: [[u64; 4]; 5],
    /// The tile whose tile-part with TPsot 0 should come next where the
    /// tile-parts keep Profile 0's order, and whether one with a later
    /// TPsot has come.
    next_first: u32,
    later_seen: bool,
    /// Whether the tile-parts have kept that order.
    parts_in_order: bool,
    /// Whether some tile's tile-parts have come out of order, so that the
    /// order they are read in settles which of its headers give its coding
    /// parameters ([`settle`](Self::settle)).
    reordered: bool,
    /// Each tile-part that counts its tile's tile-parts (TNsot not 0) after
    /// the first of its tile to ([`Tile`]'s `count`): the tile, the count,
    /// and where its SOT marker starts.
    counts: Vec<(u32, u8, usize)>,
    /// Where an image of several tiles has the first tile-part whose
    /// length a lenient parse does not take unsearched where it lands on
    /// an SOT or EOC marker: it takes those before it so
    /// ([`spared_end`](Self::spared_end)).
    spared: usize,
    /// The main header's CAP marker segment, once read.
    cap: Option<segments::Cap>,
    /// The main header's TLM and PLM marker segments: each one's index
    /// (Ztlm, Zplm), where it starts, and where its body ends as the parse
    /// took it ([`body_at`](Self::body_at)).
    tlm: Vec<(u8, usize, usize)>,
    plm: Vec<(u8, usize, usize)>,
    /// Each tile-part met, where the main header holds TLM marker segments:
    /// its tile (Isot), its length (Psot) and where its SOT marker starts.
    parts_met: Vec<(u32, u32, usize)>,
    /// The latest place, in the order T.800 A.5.2, A.5.3 and T.814 A.6 put
    /// them after SIZ, of the main header segments read so far: 0 for
    /// none, then CAP, PRF and CPF, and 4 for any other Part 1 defines
    /// ([`check_placement`](Self::check_placement)).
    placed: u8,
    /// The CPF marker segment's corresponding profile (T.814 A.6).
    cpf: Option<u32>,
    /// The PRF marker segment's profile number (T.800 A.5.3), and the
    /// Rsiz that says whether there may be one.
    prf: Option<u32>,
    rsiz: u16,
    /// Whether a COD or COC marker segment has given HT code-blocks.
    ht: bool,
    /// Storage of earlier parses for the parse to take before it allocates
    /// any ([`Codestream::parse_again`]).
    spare: Spare,
    log: L,
}

impl<'a, L: MarkerLog> Parser<'a, L> {
    fn new(data: &'a [u8], mode: Mode, limits: Limits) -> Result<Self, Error> {
        let mut w = Warnings::new(mode);
        let (range, jp2, whole) = if data.starts_with(jp2::SIGNATURE) {
            let (range, header, places) = jp2::read(data, &mut w)?;
            (range, Some((header, places)), places.codestream_whole())
        } else {
            probe::start_of_codestream(data)?;
            (0..data.len(), None, false)
        };
        Ok(Self {
            start: range.start,
            end: range.end,
            whole,
            jp2,
            ..Self::fresh(data, w, limits, Spare::default())
        })
    }

    /// A parser of `data`, a raw codestream, that has read nothing of it,
    /// recording warnings in `w` and taking storage from `spare`: what
    /// [`new`](Self::new) and [`past`](Self::past) make theirs from, so
    /// that a field of a parser is set alike in both but for what they say
    /// of it.
    fn fresh(data: &'a [u8], w: Warnings, limits: Limits, spare: Spare) -> Self {
        Self {
            data,
            start: 0,
            end: data.len(),
            whole: false,
            alone: false,
            limits,
            w,
            truncated: false,
            jp2: None,
            comments: Few::default(),
            registration: None,
            ppm: Vec::new(),
            sots: Vec::new(),
            poc_seen: false,
            named: Vec::new(),
            indices: [[0; 4]; 5],
            next_first: 0,
            later_seen: false,
            parts_in_order: true,
            reordered: false,
            counts: Vec::new(),
            spared: 0,
            cap: None,
            tlm: Vec::new(),
            plm: Vec::new(),
            parts_met: Vec::new(),
            placed: 0,
            cpf: None,
            prf: None,
            rsiz: 0,
            ht: false,
            spare,
            log: L::default(),
        }
    }

    /// A parser of `data`, a raw codestream whose main header `cs` parsed
    /// and `head` kept, where it ends: as a parse of `data` would be once
    /// it has read that main header, which warned of nothing
    /// ([`Again::takes`]). It holds the comments met after it alone, and
    /// what the walk past the main header reads of it.
    ///
    /// It sets those fields one by one on a fresh parser, which times as
    /// listing every field did: made by a struct update, it took a parse
    /// again of a small texture about a tenth longer.
    fn past(data: &'a [u8], cs: &Codestream, head: &Head, spare: Spare) -> Self {
        let mut p = Self::fresh(data, Warnings::new(cs.mode), cs.limits, spare);
        p.cap = head.cap;
        p.tlm.clone_from(&head.tlm);
        p.cpf = cs.cpf;
        p.prf = cs.prf;
        p.rsiz = cs.siz.rsiz;
        p.ht = head.ht;
        p
    }

    fn code(&self, pos: usize) -> Option<u16> {
        u16_at(self.data, pos).filter(|_| pos + 2 <= self.end)
    }

    /// Parses the data, setting `keep`, where it is given, to what the walk
    /// past the main header read of it ([`Head`]) once the parse is done.
    fn run(self, keep: Option<&mut Head>) -> Result<Codestream, Error> {
        self.logged(keep, &mut L::default())
    }

    /// As [`run`](Self::run), leaving the markers the parse noted in
    /// `log`.
    fn logged(self, keep: Option<&mut Head>, log: &mut L) -> Result<Codestream, Error> {
        let (whole, start) = (self.whole, self.start);
        self.walk(keep, log)
            .map_err(|e| unextendable(e, whole, start))
    }

    fn walk(mut self, keep: Option<&mut Head>, log: &mut L) -> Result<Codestream, Error> {
        let data = self.data;
        let (siz, params, cod, qcd, main_end) = self.main_header()?;
        // Read alone, the main header is all of the codestream there is: no
        // tile-part after it is read. An EOC marker on which it ends still
        // ends the codestream, which then has none.
        if self.alone && self.code(main_end) != Some(EOC) {
            self.end = main_end;
        }
        // What the walk past the main header reads of it beside the
        // codestream's own fields, as it stands before that walk.
        let (cap, ht, comments) = (self.cap, self.ht, self.comments.len());
        let plain = self.jp2.is_none() && self.w.len() == 0 && self.ppm.is_empty();
        let main = Main {
            siz: &siz,
            params: &params,
            cod: &cod,
            qcd: &qcd,
            end: main_end,
        };
        self.set_spared(&siz, main_end);
        let rest = self.rest(&main, None)?;
        let Some(main_params) = rest.main_params else {
            unreachable!("a walk that keeps no parameters works the main header's out")
        };
        if let Some(head) = keep {
            *head = Head {
                params,
                cap,
                tlm: std::mem::take(&mut self.tlm),
                ht,
                comments,
                plain,
            };
        }
        *log = std::mem::take(&mut self.log);
        Ok(Codestream {
            cache_identity: new_identity(),
            main_params,
            siz,
            cod,
            tiles: rest.tiles,
            tile_parts: rest.tile_parts,
            ppm: self.ppm.into_iter().map(|(_, r)| r).collect(),
            mode: self.w.mode(),
            limits: self.limits,
            magnitude_bound: cap
                .and_then(|cap| cap.ccap15)
                .map(segments::magnitude_bound),
            single_ht: cap
                .and_then(|cap| cap.ccap15)
                .is_some_and(|ccap15| ccap15 & 1 << 13 == 0),
            comments: self.comments,
            registration: self.registration.unwrap_or_default(),
            cpf: self.cpf,
            prf: self.prf,
            jp2: self.jp2.map(|(header, _)| header),
            main_end,
            #[cfg(feature = "markers")]
            alone: self.alone,
            data_len: data.len(),
            data_digest: digest(data),
            packets: None,
            truncated: self.truncated,
            kinds: self.w.kinds(),
            warnings: self.w.into_few(),
            again: Kept::default(),
        })
    }

    /// Reads the main header, from SOC to its end: its SIZ marker segment,
    /// its coding parameters, finished, with the COD and QCD it must hold,
    /// and where it ends.
    fn main_header(&mut self) -> Result<(Siz, CodingParams, Cod, Arc<Quant>, usize), Error> {
        let data = self.data;
        let end = self.end;
        match self.code(self.start) {
            Some(SOC) => self.log.met(SOC),
            None => return Err(Error::Truncated),
            Some(_) => return Err(Error::NotJpeg2000),
        }
        let pos = self.start + 2;
        match self.code(pos) {
            Some(SIZ) => {}
            None => return Err(Error::Truncated),
            Some(_) => {
                return Err(Error::Invalid {
                    what: "SIZ must follow SOC",
                    offset: pos,
                });
            }
        }
        let log = std::mem::take(&mut self.log);
        let mut header = MainHeader::new(data, end, pos, self.whole, log);
        let (body, bad_length) = header.segment()?;
        header.log.met(SIZ);
        if bad_length {
            self.w.push(Warning::BadSegmentLength {
                code: SIZ,
                offset: pos,
            })?;
        }
        let components = std::mem::take(&mut self.spare.components);
        let (siz, extra) = segments::parse_siz(body, pos, &self.limits, components)?;
        if extra {
            self.w.push(Warning::BadSegmentLength {
                code: SIZ,
                offset: pos,
            })?;
        }
        if segments::rsiz_reserved(siz.rsiz) {
            self.w.push(Warning::InvalidSegment {
                code: SIZ,
                offset: pos,
            })?;
        }
        if let Some((header, places)) = &self.jp2 {
            jp2::check_against(header, *places, &siz, &mut self.w)?;
        }
        let n = siz.components.len();
        self.rsiz = siz.rsiz;
        let mut main = CodingParams::default();

        // The main header, up to the first SOT.
        loop {
            let next = match header.next() {
                // Read alone, the main header ends before a marker segment
                // the data ends inside, as where the data ends between
                // segments: the walk stays where that segment begins.
                Err(Error::Truncated) if self.alone => Marker::Out,
                next => next?,
            };
            match next {
                Marker::Segment {
                    code,
                    pos,
                    body,
                    bad_length,
                } => {
                    if bad_length {
                        self.w
                            .push(Warning::BadSegmentLength { code, offset: pos })?;
                    }
                    self.main_header_segment(code, body, pos, n, &mut main)?;
                }
                Marker::Unexpected { code, pos } if is_part1(code) => {
                    self.w
                        .push(Warning::MisplacedMarker { code, offset: pos })?;
                }
                Marker::Unexpected { code, pos } => {
                    self.w.push(Warning::UnknownMarker {
                        code,
                        offset: pos,
                        defined_by: defined_by(code),
                    })?;
                }
                Marker::End => break,
                // The data ends between marker segments, at the end of a
                // codestream box that is whole: no longer file brings the
                // main header more. Other data that ends there may be a
                // prefix, whose longer ones hold more of its segments, and
                // ends it only where the main header is read alone.
                Marker::Out
                    if (self.whole || self.alone) && main.cod.is_some() && main.qcd.is_some() =>
                {
                    break;
                }
                Marker::Out => return Err(Error::Truncated),
            }
        }
        self.log = std::mem::take(&mut header.log);
        self.repeated_components()?;
        if !self.plm.is_empty() {
            self.check_plm()?;
        }
        let main_end = header.pos;
        let Some(cod) = main.cod else {
            return Err(Error::Invalid {
                what: "main header without COD",
                offset: self.start,
            });
        };
        let Some(qcd) = main.qcd.clone() else {
            return Err(Error::Invalid {
                what: "main header without QCD",
                offset: self.start,
            });
        };
        main.finish();
        Ok((siz, main, cod, qcd, main_end))
    }

    /// Walks the tile-parts after the main header `main`, works out each
    /// tile's coding parameters, and warns of what the profile and HT
    /// declarations promise that the codestream breaks. The parameters of a
    /// tile whose tile-part headers change none are `main_params` where
    /// they are kept, and are worked out otherwise.
    fn rest(&mut self, main: &Main<'_>, main_params: Option<&TileParams>) -> Result<Rest, Error> {
        let data = self.data;
        let end = self.end;
        let siz = main.siz;
        let mut pos = main.end;
        let mut tiles: Few<Option<Box<Tile>>> = Few::default();
        tiles.resize_with(siz.tiles() as usize, || None);
        let mut tile_parts = Few::default();
        let mut eoc = false;
        let mut any_sot = false;
        // The main header ends on an SOT or EOC marker or with the data, and
        // so does every tile-part (tile_part, tile_part_end), so no other
        // code is met here.
        while let Some(code) = self.code(pos) {
            if code == EOC {
                self.log.met(EOC);
                eoc = true;
                if pos + 2 < end {
                    self.w.push(Warning::TrailingData { offset: pos + 2 })?;
                }
                break;
            }
            debug_assert_eq!(
                code, SOT,
                "the walk between tile-parts stopped at byte {pos} on a marker that is neither SOT nor EOC"
            );
            any_sot = true;
            pos = self.tile_part(pos, siz, &mut tiles, &mut tile_parts)?;
        }
        if !eoc {
            self.cut_short()?;
        } else if !any_sot {
            self.w.push(Warning::NoTileParts)?;
        } else {
            // Each tile holds a tile-part at least (T.800 B.11), which only
            // a whole codestream shows: a longer prefix may hold it.
            for (t, _) in (0u32..).zip(tiles.iter()).filter(|(_, t)| t.is_none()) {
                self.w.push(Warning::MissingTile { tile: t })?;
            }
        }
        // A count of a tile's tile-parts is how many the codestream holds
        // (T.800 A.4.2), which only a whole one shows.
        if eoc {
            let met = |t: u32| tiles[t as usize].as_ref().map_or(0, |t| t.parts_met);
            let firsts = tiles.iter().flatten().filter_map(|t| {
                let (count, sot) = t.count?;
                (t.parts_met != u32::from(count)).then_some(sot)
            });
            let rest = self
                .counts
                .iter()
                .filter_map(|&(t, count, sot)| (met(t) != u32::from(count)).then_some(sot));
            // Warned of in the order of their SOT markers.
            let mut wrong: Vec<usize> = firsts.chain(rest).collect();
            wrong.sort_unstable();
            for sot in wrong {
                self.w.push(Warning::TilePartOrder { offset: sot })?;
            }
            // And so is a list of tile-part lengths (TLM).
            if !self.tlm.is_empty() {
                self.check_tlm(pos)?;
            }
        }

        if !self.ppm.is_empty() {
            if tiles.iter().flatten().any(|t| !t.ppt.is_empty()) {
                return Err(Error::Invalid {
                    what: "PPM and PPT together",
                    offset: self.start,
                });
            }
            self.ppm.sort_by_key(|p| p.0);
            let mut cursor = Chunks::new(data, &self.ppm);
            // One Nppm for every tile-part, in the order found (T.800
            // A.7.4), whether or not its packet data is read, and in a
            // codestream whole none more.
            let mut short = false;
            for &made in &self.sots {
                let Some((n, split)) = cursor.u32() else {
                    short = true;
                    break;
                };
                // A segment that ends inside an Nppm does not end with a
                // completed packet header; the next carries on only the
                // packet headers (A.7.4).
                if let Some(start) = split {
                    self.w.push(Warning::PackedHeaderSplit {
                        code: PPM,
                        offset: start - 5,
                    })?;
                }
                let chunk = cursor.take(n as usize);
                short |= chunk.iter().map(ExactSizeIterator::len).sum::<usize>() < n as usize;
                if let Some(i) = made {
                    tile_parts[i as usize].ppm = chunk;
                }
            }
            if short || (eoc && !cursor.at_end()) {
                let last = self.ppm.last().map_or(0, |p| p.1.start - 5);
                self.w.push(Warning::BadSegmentLength {
                    code: PPM,
                    offset: last,
                })?;
            }
        }
        // Which headers of a tile whose tile-parts came out of order give
        // its coding parameters depends on the order they are read in.
        if self.reordered {
            for t in tiles.iter_mut().flatten() {
                if let Some(s) = t.shuffled.take() {
                    self.settle(t, *s)?;
                }
            }
        }
        // A tile's parameters take memory for the components its headers
        // name, and for those the main header names where the tile's COD
        // or QCD leaves them part of what the main header gives. Data that
        // would have a parse hold more of them than it has bytes is refused
        // before any is made: a conforming codestream has a packet, of at
        // least a byte, for every component of every tile it holds. Where
        // the main header's parameters are kept, the resolver is made only
        // for tiles that have their own.
        let resolver = (main_params.is_none() || tiles.iter().flatten().any(|t| t.params.any()))
            .then(|| Resolver::new(siz.components.len(), main.params, main.cod, main.qcd));
        let mut cost = 0u64;
        for t in tiles.iter_mut().flatten() {
            t.params.finish();
            if let Some(r) = resolver.as_ref().filter(|_| t.params.any()) {
                cost += r.cost(&t.params) as u64;
            }
        }
        let budget = data.len().max(1 << 16) as u64;
        limits::check("tile-component coding parameters", cost, budget)?;
        for t in tiles.iter_mut().flatten() {
            // The tile-parts of a tile appear in the order of their index
            // (T.800 Table A.5). Where they come out of order, which strict
            // mode has refused, and their indices are 0 to one less than
            // their number, each once, the packets are read in the order
            // of the indices, and the progressions their headers' POC
            // marker segments describe are taken in that order; otherwise
            // in the order the codestream holds them.
            let by_index = t.indexed_once();
            // Zppt orders the PPT segments of one header (T.800 A.7.5), and
            // headers follow one another, in the order their tile-parts are
            // read. A segment lies in the header of the first tile-part,
            // in the codestream, whose packet data starts after it.
            let Tile {
                ppt, parts, params, ..
            } = &mut **t;
            let header = |at: usize| {
                let h = parts.partition_point(|&i| tile_parts[i as usize].data_start <= at);
                match (by_index, parts.get(h)) {
                    (false, _) => h,
                    (true, Some(&i)) => usize::from(tile_parts[i as usize].index),
                    (true, None) => usize::MAX,
                }
            };
            ppt.sort_by_key(|(z, r)| (header(r.start), *z));
            if by_index {
                parts.sort_unstable_by_key(|&i| tile_parts[i as usize].index);
                // The packets run on through the tile-parts in that order,
                // so that one the data cuts short ends them: a longer
                // prefix brings more of it, and the tile-parts after it
                // are read once it is whole.
                let cut = parts
                    .iter()
                    .position(|&i| tile_parts[i as usize].claimed_end > end);
                if let Some(cut) = cut {
                    parts.truncate(cut + 1);
                }
                params.poc.sort_by_key(|v| v.part);
            }
            if let Some(r) = resolver.as_ref().filter(|_| t.params.any()) {
                t.own = Some(r.tile_params(&t.params));
            }
        }
        let made = match (main_params, &resolver) {
            (None, Some(r)) => Some(r.main_params()),
            _ => None,
        };
        let Some(kept) = main_params.or(made.as_ref()) else {
            unreachable!("the main header's parameters are kept or a resolver works them out")
        };
        // HT code-blocks are declared twice over (T.814 A.2, A.3): by bit 14
        // of Rsiz, and by a CAP marker segment that gives Part 15's
        // capabilities.
        let declared =
            siz.rsiz & segments::RSIZ_HT != 0 && self.cap.is_some_and(|cap| cap.ccap15.is_some());
        if self.ht && !declared {
            self.w.push(Warning::HtNotDeclared)?;
        } else if siz.rsiz & segments::RSIZ_HT != 0 && self.cap.is_none() {
            // Bit 14 says the main header holds a CAP marker segment (T.800
            // A.5.2, Table A.10).
            self.w.push(Warning::InvalidSegment {
                code: SIZ,
                offset: self.start + 2,
            })?;
        }
        let parsed = profile::Parsed {
            siz,
            main: main.params,
            main_params: kept,
            tiles: &tiles,
            ppm: !self.ppm.is_empty(),
            parts_in_order: self.parts_in_order,
        };
        profile::check(&parsed, &mut self.w)?;
        if self.ht || siz.rsiz & segments::RSIZ_HT != 0 {
            let ccap15 = self.cap.and_then(|cap| cap.ccap15);
            profile::check_ht(&parsed, ccap15, &mut self.w)?;
        }
        Ok(Rest {
            tiles,
            tile_parts,
            main_params: made,
        })
    }

    fn main_header_segment(
        &mut self,
        code: u16,
        body: &[u8],
        pos: usize,
        n: usize,
        main: &mut CodingParams,
    ) -> Result<(), Error> {
        self.check_placement(code, pos)?;
        self.check_shortest(code, body, pos)?;
        match code {
            COD | COC | QCD | QCC | RGN | POC => self.coding_segment(code, body, pos, n, main)?,
            PPM => {
                let (&z, _) = body.split_first().ok_or(Error::Invalid {
                    what: "PPM length",
                    offset: pos,
                })?;
                self.index(code, z, pos)?;
                self.ppm.push((z, pos + 5..pos + 4 + body.len()));
            }
            TLM | PLM => {
                if let Some(&z) = body.first() {
                    self.index(code, z, pos)?;
                    // Held to the tile-parts once they are read
                    // (check_tlm), and to its own lengths once the main
                    // header is (check_plm).
                    let held = if code == TLM {
                        &mut self.tlm
                    } else {
                        &mut self.plm
                    };
                    held.push((z, pos, pos + 4 + body.len()));
                }
            }
            CRG => self.registration(body, pos, n)?,
            COM => self.comment(body, pos)?,
            PRF => {
                // Rsiz's own profile leaves no room for another's number
                // (A.5.3), and a number that is none says nothing.
                match segments::parse_prf(body) {
                    _ if self.rsiz & segments::RSIZ_PRF != segments::RSIZ_PRF => {
                        self.w
                            .push(Warning::MisplacedMarker { code, offset: pos })?;
                    }
                    Some(_) if self.prf.is_some() => {
                        self.w
                            .push(Warning::DuplicateSegment { code, offset: pos })?;
                    }
                    Some(num) => self.prf = Some(num),
                    None => {
                        self.w
                            .push(Warning::BadSegmentLength { code, offset: pos })?;
                    }
                }
            }
            CPF => {
                // A corresponding profile that is no number says nothing.
                match segments::parse_cpf(body) {
                    Some(_) if self.cpf.is_some() => {
                        self.w
                            .push(Warning::DuplicateSegment { code, offset: pos })?;
                    }
                    Some(num) => self.cpf = Some(num),
                    None => {
                        self.w
                            .push(Warning::BadSegmentLength { code, offset: pos })?;
                    }
                }
            }
            CAP => {
                let (cap, extra) = segments::parse_cap(body, pos)?;
                // A CAP gives one part's capabilities at least (Pcap not 0,
                // Lcap at least 8, T.800 Table A.11bis).
                if cap.ccap15.is_none_or(segments::ccap15_reserved) {
                    self.w.push(Warning::InvalidSegment { code, offset: pos })?;
                }
                if self.cap.is_some() {
                    self.w
                        .push(Warning::DuplicateSegment { code, offset: pos })?;
                } else {
                    self.cap = Some(cap);
                }
                if extra {
                    self.w
                        .push(Warning::BadSegmentLength { code, offset: pos })?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Warns of a CAP, PRF or CPF marker segment at `pos` that comes after
    /// a main header segment it should come before: CAP after SIZ and
    /// before any other segment Part 1 defines (T.800 A.5.2), PRF after it
    /// and before any other (A.5.3), and CPF after both and before any
    /// other (T.814 A.6). It is read all the same.
    fn check_placement(&mut self, code: u16, pos: usize) -> Result<(), Error> {
        let place = match code {
            CAP => 1,
            PRF => 2,
            CPF => 3,
            _ => 4,
        };
        if place < self.placed {
            self.w
                .push(Warning::MisplacedMarker { code, offset: pos })?;
        }
        self.placed = self.placed.max(place);
        Ok(())
    }

    /// Reads the CRG marker segment at `pos`: Xcrg then Ycrg for each of
    /// the `n` components (T.800 Table A.42). One that does not hold as
    /// many, or a second one, is left unread with a warning: the offsets
    /// change no sample, and a decode without them places every component
    /// where the grid does.
    fn registration(&mut self, body: &[u8], pos: usize, n: usize) -> Result<(), Error> {
        if self.registration.is_some() {
            return self.w.push(Warning::DuplicateSegment {
                code: CRG,
                offset: pos,
            });
        }
        if body.len() != 4 * n {
            return self.w.push(Warning::BadSegmentLength {
                code: CRG,
                offset: pos,
            });
        }
        let mut offsets = Vec::new();
        offsets.try_reserve_exact(n)?;
        offsets.extend(body.as_chunks::<4>().0.iter().map(|b| {
            (
                u16::from_be_bytes([b[0], b[1]]),
                u16::from_be_bytes([b[2], b[3]]),
            )
        }));
        self.registration = Some(offsets);
        Ok(())
    }

    /// Warns of a COM, TLM, PLM, PLT or PPT marker segment at `pos` shorter
    /// than any Annex A allows: the fields it must have and one entry after
    /// them. What it does hold is still read. The other segments' parsers
    /// refuse a short one themselves.
    fn check_shortest(&mut self, code: u16, body: &[u8], pos: usize) -> Result<(), Error> {
        // The least length field less its own two bytes.
        let shortest = match code {
            // Lcom is at least 5: Rcom and a byte of comment (Table A.43).
            COM => 3,
            // Ltlm is at least 6: Ztlm, Stlm and a 16-bit Ptlm (Table A.33).
            TLM => 4,
            // Lplm, Lplt and Lppt are at least 4: the index and a byte, an
            // Nplm or the first of the lengths or headers (Tables A.35,
            // A.37 and A.39).
            PLM | PLT | PPT => 2,
            _ => 0,
        };
        if body.len() < shortest {
            self.w
                .push(Warning::BadSegmentLength { code, offset: pos })?;
        }
        Ok(())
    }

    /// Notes index `z` of the TLM, PLM, PLT, PPM or PPT marker segment at
    /// `pos`, warning where the header has given it to one already: no more
    /// than 256 can be numbered apart (T.800 A.7).
    fn index(&mut self, code: u16, z: u8, pos: usize) -> Result<(), Error> {
        let kind = match code {
            TLM => 0,
            PLT => 1,
            PPM => 2,
            PPT => 3,
            _ => 4,
        };
        let (word, bit) = (usize::from(z / 64), 1u64 << (z % 64));
        let seen = &mut self.indices[kind][word];
        if *seen & bit != 0 {
            return self.w.push(Warning::DuplicateSegment { code, offset: pos });
        }
        *seen |= bit;
        Ok(())
    }

    /// Reads a COD, COC, QCD, QCC, RGN or POC marker segment into `p`.
    fn coding_segment(
        &mut self,
        code: u16,
        body: &[u8],
        pos: usize,
        n: usize,
        p: &mut CodingParams,
    ) -> Result<(), Error> {
        // One POC marker segment per header (T.800 A.6.6).
        if code == POC {
            if self.poc_seen {
                return self.w.push(Warning::MisplacedMarker { code, offset: pos });
            }
            self.poc_seen = true;
        }
        // A header holds one COD and one QCD at most (T.800 A.6.1, A.6.4).
        // Check for a repeat before parsing replaces the previous segment.
        // A repeated COC, QCC or RGN for one component is found once the
        // header is read (repeated_components).
        let twice = match code {
            COD => p.cod.is_some(),
            QCD => p.qcd.is_some(),
            _ => false,
        };
        // Whether the segment holds bytes past its last field, and whether
        // it holds a value the standard does not allow that is read past:
        // a bit T.800 A.1.3 marks "x", which a codestream holds at zero and
        // a decoder ignores, or one T.814 A.1 marks "r" in an HT code-block
        // style, read as clear, or a POC progression's bounds past Table
        // A.32, which give the packets they cover.
        let (extra, invalid) = match code {
            COD => {
                let (cod, extra, x_bits) = segments::parse_cod(body, pos)?;
                self.ht |= cod.style.block_style & block_style::HT != 0;
                p.cod = Some(cod);
                (extra, x_bits)
            }
            COC => {
                let (c, s, extra, x_bits) = segments::parse_coc(body, pos, n)?;
                self.ht |= s.block_style & block_style::HT != 0;
                p.coc.push((c, s));
                self.named.push((code, c, pos));
                (extra, x_bits)
            }
            QCD => {
                let (q, extra, x_bits) = segments::parse_qcd(body, pos)?;
                p.qcd = Some(Arc::new(q));
                (extra, x_bits)
            }
            QCC => {
                let (c, q, extra, x_bits) = segments::parse_qcc(body, pos, n)?;
                p.qcc.push((c, Arc::new(q)));
                self.named.push((code, c, pos));
                (extra, x_bits)
            }
            RGN => {
                let (c, s, extra) = segments::parse_rgn(body, pos, n)?;
                p.rgn.push((c, s));
                self.named.push((code, c, pos));
                (extra, false)
            }
            _ => {
                let (pocs, extra, out_of_range) = segments::parse_poc(body, pos, n)?;
                p.poc.extend(pocs);
                (extra, out_of_range)
            }
        };
        if invalid {
            self.w.push(Warning::InvalidSegment { code, offset: pos })?;
        }
        if twice {
            self.w
                .push(Warning::DuplicateSegment { code, offset: pos })?;
        }
        if extra {
            self.w
                .push(Warning::BadSegmentLength { code, offset: pos })?;
        }
        Ok(())
    }

    /// Warns of each COC, QCC or RGN marker segment of the header just read
    /// that names a component one before it in the header names, in the
    /// order the header holds them: T.800 A.6.2, A.6.5 and A.6.3 allow one
    /// of each per component in a header. The later is used
    /// ([`CodingParams::finish`]), as a second COD or QCD is.
    ///
    /// The segments are sorted, not compared pair by pair, so that a header
    /// of many takes time in proportion to them.
    fn repeated_components(&mut self) -> Result<(), Error> {
        if self.named.len() > 1 {
            self.named.sort_unstable();
            let mut twice: Vec<(usize, u16)> = self
                .named
                .windows(2)
                .filter(|w| (w[0].0, w[0].1) == (w[1].0, w[1].1))
                .map(|w| (w[1].2, w[1].0))
                .collect();
            twice.sort_unstable();
            for (offset, code) in twice {
                self.w.push(Warning::DuplicateSegment { code, offset })?;
            }
        }
        self.named.clear();
        Ok(())
    }

    /// Reads the COM marker segment at `pos`, warning where its
    /// registration (Rcom) is neither 0 nor 1, which T.800 Table A.44
    /// reserves; its bytes are kept all the same.
    fn comment(&mut self, body: &[u8], pos: usize) -> Result<(), Error> {
        if body.len() >= 2 {
            if u16::from_be_bytes([body[0], body[1]]) > 1 {
                self.w.push(Warning::InvalidSegment {
                    code: COM,
                    offset: pos,
                })?;
            }
            let data = match self.spare.comments.pop() {
                Some(mut data) => {
                    data.extend_from_slice(&body[2..]);
                    data
                }
                None => body[2..].to_vec(),
            };
            self.comments.push(Comment {
                registration: u16::from_be_bytes([body[0], body[1]]),
                data,
            });
        }
        Ok(())
    }

    /// Reads the tile-part whose SOT marker is at `sot`, and gives where the
    /// next marker after it starts.
    fn tile_part(
        &mut self,
        sot: usize,
        siz: &Siz,
        tiles: &mut [Option<Box<Tile>>],
        tile_parts: &mut Few<TilePart>,
    ) -> Result<usize, Error> {
        let data = self.data;
        let end = self.end;
        self.log.met(SOT);
        if !self.ppm.is_empty() {
            self.sots.push(None);
        }
        self.poc_seen = false;
        self.named.clear();
        self.indices = [[0; 4]; 5];
        if sot + 12 > end {
            self.cut_short()?;
            return Ok(end);
        }
        if u16_at(data, sot + 2) != Some(10) {
            self.w.push(Warning::BadSegmentLength {
                code: SOT,
                offset: sot,
            })?;
            return Ok(find_sot_or_eoc::<false>(data, sot + 2, end).unwrap_or(end));
        }
        let isot = u32::from(u16_at(data, sot + 4).unwrap_or(0));
        let length = u32_at(data, sot + 6).unwrap_or(0);
        let psot = length as usize;
        if !self.tlm.is_empty() {
            self.parts_met.push((isot, length, sot));
        }
        // Profile 0 puts every tile's tile-part with TPsot 0 first, in the
        // tiles' order.
        if data[sot + 10] == 0 {
            self.parts_in_order &= !self.later_seen && isot == self.next_first;
            self.next_first = isot.saturating_add(1);
        } else {
            self.later_seen = true;
        }
        let claimed = (psot != 0).then(|| sot.saturating_add(psot));
        let known = isot < siz.tiles();
        if !known {
            self.w.push(Warning::BadTileIndex { offset: sot })?;
        }
        let first = known && tiles[isot as usize].is_none();
        let n = siz.components.len();
        // Where the header must end: where the tile-part's length lands, or
        // the end of the data. A length that lands inside the header, where
        // the header's own lengths run on past it, is not the header's end
        // (`header_runs_on`), and the walk goes on to the end of the data.
        let mut limit = claimed
            .filter(|&e| e >= sot + 14)
            .map_or(end, |e| e.min(end));

        // The tile-part header, up to SOD.
        let mut pos = sot + 12;
        let mut taken = if known {
            tiles[isot as usize].take()
        } else {
            None
        };
        let tile = taken.get_or_insert_with(|| self.spare.tiles.pop().unwrap_or_default());
        if known {
            // A tile's tile-parts are indexed in the order they come, from
            // 0 to 254 (T.800 Table A.5).
            let index = data[sot + 10];
            let out_of_order = u32::from(index) != tile.parts_met || index == 255;
            if out_of_order {
                self.w.push(Warning::TilePartOrder { offset: sot })?;
            }
            if out_of_order || !tile.order.is_empty() {
                tile.note_index(index, sot);
                self.reordered = true;
            }
            tile.parts_met = tile.parts_met.saturating_add(1);
            let count = data[sot + 11];
            if count != 0 {
                if tile.count.is_none() {
                    tile.count = Some((count, sot));
                } else {
                    self.counts.push((isot, count, sot));
                }
            }
        }
        let mut sod = None;
        // The marker segment that ends where `pos` is, where one does.
        let mut last = None;
        // Whether the data ends inside the header, as a prefix may, which a
        // longer one holds more of: not at the end of a codestream box that
        // is whole, which no longer file brings more.
        let mut cut = false;
        loop {
            if pos + 2 > limit {
                if limit < end && self.header_runs_on(pos, limit) {
                    limit = end;
                    continue;
                }
                if limit == end {
                    self.cut_short()?;
                    cut = !self.whole;
                } else {
                    self.w.push(Warning::LengthMismatch { offset: sot })?;
                }
                break;
            }
            let code = u16_at(data, pos).unwrap_or(0);
            if code == SOD {
                self.log.met(SOD);
                sod = Some(pos + 2);
                break;
            }
            if is_lengthless(code) {
                self.log.met(code);
                last = None;
                pos += 2;
                continue;
            }
            if code == SOT || code == EOC {
                self.w
                    .push(Warning::MisplacedMarker { code, offset: pos })?;
                break;
            }
            if is_tile_part_segment(code) {
                let len = u16_at(data, pos + 2)
                    .filter(|_| pos + 4 <= limit)
                    .map(usize::from);
                let next = len.map(|l| pos + 2 + l);
                match (len, next) {
                    (Some(l), _) if l < 2 => {
                        self.log.met(code);
                        self.w.push(Warning::SegmentOverrun { code, offset: pos })?;
                        break;
                    }
                    (Some(_), Some(next)) if next <= limit => {
                        self.log.met(code);
                        if known {
                            let body = &data[pos + 4..next];
                            match self.tile_part_segment(code, body, pos, n, tile, first, sot) {
                                Ok(()) => {}
                                // A value the standard does not allow ends
                                // this header alone, sparing the tiles
                                // already read. Its segments' lengths
                                // still say where it ends.
                                Err(Error::Invalid { .. }) => {
                                    self.w.push(Warning::InvalidSegment { code, offset: pos })?;
                                    let (at, ended) = self.past_damage(next, limit);
                                    if ended {
                                        self.cut_short()?;
                                        cut = !self.whole;
                                    }
                                    pos = at;
                                    break;
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        last = Some((code, pos));
                        pos = next;
                        continue;
                    }
                    // The tile-part's length lands inside the segment, and
                    // the segment's length is taken over it.
                    _ if limit < end && self.header_runs_on(pos, limit) => {
                        limit = end;
                        continue;
                    }
                    _ => {
                        self.log.met(code);
                        if next.is_none_or(|e| e > end) && limit == end {
                            self.cut_short()?;
                            cut = !self.whole;
                        } else {
                            self.w.push(Warning::SegmentOverrun { code, offset: pos })?;
                            // The tile-part's length is taken over the
                            // segment's, which runs past it: the search for
                            // the tile-part's end begins where it lands, not
                            // in the segment.
                            pos = limit;
                        }
                        break;
                    }
                }
            }
            // The tile-part's length lands inside a segment of another code,
            // or its length, whose length is taken over it.
            if code >= 0xFF00
                && limit < end
                && u16_at(data, pos + 2)
                    .filter(|_| pos + 4 <= limit)
                    .is_none_or(|len| pos + 2 + usize::from(len) > limit)
                && self.header_runs_on(pos, limit)
            {
                limit = end;
                continue;
            }
            // A prefix that ends inside a segment of another code, or its
            // length, holds too little to tell where it ends: its body is
            // not searched for one that follows it.
            if code >= 0xFF00
                && limit == end
                && !self.whole
                && u16_at(data, pos + 2)
                    .filter(|_| pos + 4 <= end)
                    .is_none_or(|len| pos + 2 + usize::from(len) > end)
            {
                self.cut_short()?;
                cut = true;
                break;
            }
            if let (Some((last, offset)), true) = (last.take(), code < 0xFF00) {
                // The last segment's length ends on bytes that are not a
                // marker.
                self.w
                    .push(Warning::BadSegmentLength { code: last, offset })?;
            } else if is_part1(code) {
                self.log.met(code);
                self.w
                    .push(Warning::MisplacedMarker { code, offset: pos })?;
            } else {
                self.log.met(code);
                self.w.push(Warning::UnknownMarker {
                    code,
                    offset: pos,
                    defined_by: defined_by(code),
                })?;
            }
            let prefix = limit == end && !self.whole;
            pos = skip_unexpected(data, pos, limit, code, met_in_tile_part_header, prefix);
        }
        self.repeated_components()?;

        // A header the data ends inside holds no packet data, and the
        // bodies of its segments, which may hold any bytes, an embedded
        // codestream's markers among them, are no tile-part's (T.800
        // A.4.2): the tile-part is cut short where the data ends, unsearched.
        // One that a damaged segment ended is searched from past its
        // segments (`past_damage`).
        let from = if cut { end } else { sod.unwrap_or(pos) };
        // Where the codestream's one tile's tile-parts follow on, by their
        // index and count, from this one to where its length lands, no
        // tile-part lies hidden in it but by damage to those as well:
        // another would be the tile's, and come between. Lenient mode
        // spares that tile-part the search for one, as it does those of an
        // image of several tiles that follow on, tile by tile
        // (`tile_part_end`); strict mode, which fails on such damage,
        // searches every tile-part.
        let follows = self.w.mode() == Mode::Lenient
            && known
            && siz.tiles() == 1
            && claimed.is_some_and(|e| self.follows_on(e, isot, tile));
        // A header that runs on past where the tile-part's length lands in
        // the data (`header_runs_on`) and is cut short is a prefix's, of
        // which a longer one tells whether that length is wrong.
        let ran_on = |e: usize| (sot + 14..end).contains(&e);
        let (data_end, claimed_end, next) = if cut && claimed.is_some_and(ran_on) {
            (end, end, end)
        } else {
            self.tile_part_end(sot, from, claimed, follows)?
        };
        if known {
            if let Some(start) = sod {
                tile.parts.push(tile_parts.len() as u32);
                if let Some(made) = self.sots.last_mut() {
                    *made = Some(tile_parts.len() as u32);
                }
                tile_parts.push(TilePart {
                    data_start: start.min(data_end),
                    claimed_end,
                    ppm: Vec::new(),
                    index: data[sot + 10],
                });
            }
            tiles[isot as usize] = taken;
        }
        Ok(next)
    }

    /// Whether `at` is where the tile-part of `tile`, numbered `isot`, that
    /// follows the last one met begins, by its index (TPsot), or where an
    /// EOC marker begins once the tile has met as many tile-parts as it
    /// counts (TNsot).
    fn follows_on(&self, at: usize, isot: u32, tile: &Tile) -> bool {
        match self.code(at) {
            Some(SOT) => {
                at + 12 <= self.end
                    && u16_at(self.data, at + 2) == Some(10)
                    && u16_at(self.data, at + 4).map(u32::from) == Some(isot)
                    && u32::from(self.data[at + 10]) == tile.parts_met
            }
            Some(EOC) => tile
                .count
                .is_some_and(|(count, _)| u32::from(count) == tile.parts_met),
            _ => false,
        }
    }

    /// Sets where the tile-parts of an image of `siz`'s tiles, from the SOT
    /// marker at `from`, that a lenient parse takes the lengths of
    /// unsearched end, where it has more than one ([`spared_end`]): a parse
    /// does so before it walks them ([`rest`](Self::rest)).
    ///
    /// [`spared_end`]: Self::spared_end
    fn set_spared(&mut self, siz: &Siz, from: usize) {
        if self.w.mode() == Mode::Lenient && siz.tiles() > 1 {
            self.spared = self.spared_end(from, siz.tiles());
        }
    }

    /// Where the first tile-part lies, from the SOT marker at `from`, that a
    /// lenient parse of an image of `tiles` tiles, more than one, does not
    /// spare the search for an SOT or EOC marker its length spans
    /// ([`tile_part_end`](Self::tile_part_end)): it takes the lengths of
    /// those before it as they are.
    ///
    /// The tile-parts are walked along their lengths (Psot) from `from`,
    /// as far as each names a tile the image has, has the index (TPsot) its
    /// tile's tile-parts before it on the walk give it, from 0, and has a
    /// length of at least 14 that lands on an SOT or EOC marker in the
    /// data, as one the parse takes does ([`walk_link`](Self::walk_link)).
    /// Their indices hold every tile's tile-parts in the codestream to the
    /// order of their index (T.800 Table A.5), so a tile-part hidden in the
    /// bytes one of them spans would have an index past all of those of its
    /// tile before it on the walk. Where its tile has a tile-part later on
    /// the walk, that one's index would then be wrong; where its tile has
    /// as many tile-parts on the walk as every count (TNsot) of them says,
    /// its own would be past the count. So a tile-part on the walk is
    /// spared where every tile has a tile-part later on it, or has as many
    /// as it counts: as in an image of one tile ([`follows_on`]), one
    /// hidden in it would take damage to others as well.
    ///
    /// [`follows_on`]: Self::follows_on
    // Out of line, so that the parse of an image of one tile, which never
    // calls it, is laid out as it was without it.
    #[inline(never)]
    fn spared_end(&self, from: usize, tiles: u32) -> usize {
        /// What the walk has met of a tile.
        #[derive(Clone, Copy, Default)]
        struct Met {
            /// Its tile-parts.
            parts: u8,
            /// The count (TNsot) they give, 0 where none gives one.
            count: u8,
            /// Whether two of them give different counts.
            mixed: bool,
            /// The number of its last tile-part on the walk, from 0.
            last: u32,
        }
        // A tile with no tile-part on the walk spares none: so where the
        // walk has fewer tile-parts than there are tiles, as a prefix that
        // ends in the first tile-parts has, nothing more is asked of it.
        let mut links = 0;
        let mut pos = from;
        while let Some((.., next)) = self.walk_link(pos, tiles) {
            links += 1;
            pos = next;
            if self.code(next) == Some(EOC) {
                break;
            }
        }
        if links < tiles {
            return from;
        }
        let mut met = vec![Met::default(); tiles as usize];
        let mut walked = 0u32;
        let mut pos = from;
        while let Some((tile, index, count, next)) = self.walk_link(pos, tiles) {
            let m = &mut met[tile];
            if index == 255 || index != m.parts {
                break;
            }
            m.parts += 1;
            if m.count == 0 {
                m.count = count;
            } else if count != 0 && count != m.count {
                m.mixed = true;
            }
            m.last = walked;
            walked += 1;
            pos = next;
            if self.code(next) == Some(EOC) {
                break;
            }
        }
        // The tile-parts numbered below it are spared: every tile that has
        // not as many as it counts has one at or after it, and a tile with
        // none spares none.
        let spared = met
            .iter()
            .filter(|m| m.mixed || m.count == 0 || m.count != m.parts)
            .map(|m| if m.parts == 0 { 0 } else { m.last })
            .min()
            .unwrap_or(u32::MAX);
        if spared >= walked {
            return pos;
        }
        let mut pos = from;
        for _ in 0..spared {
            let Some((.., next)) = self.walk_link(pos, tiles) else {
                unreachable!("the walk passed this tile-part before")
            };
            pos = next;
        }
        pos
    }

    /// The tile-part whose SOT marker is at `pos`, where it names one of
    /// the image's `tiles` tiles, has a length (Psot) of at least 14 and
    /// that length lands on an SOT or EOC marker in the data: its tile,
    /// index (TPsot) and count (TNsot), and where it ends. A tile-part
    /// header then ends no later than the tile-part, and the parse takes
    /// the length ([`tile_part`](Self::tile_part)) where it is spared the
    /// search.
    fn walk_link(&self, pos: usize, tiles: u32) -> Option<(usize, u8, u8, usize)> {
        let data = self.data;
        if self.code(pos) != Some(SOT) || pos + 12 > self.end || u16_at(data, pos + 2) != Some(10) {
            return None;
        }
        let tile = u32::from(u16_at(data, pos + 4)?);
        let psot = u32_at(data, pos + 6)? as usize;
        let next = pos.checked_add(psot)?;
        let lands = matches!(self.code(next), Some(SOT | EOC));
        (tile < tiles && psot >= 14 && lands)
            .then(|| (tile as usize, data[pos + 10], data[pos + 11], next))
    }

    /// Records that the data ends before the codestream does, and warns of
    /// it.
    fn cut_short(&mut self) -> Result<(), Error> {
        self.truncated = true;
        self.w.push(Warning::Truncated)
    }

    /// The body of the main header marker segment at `at` as the parse
    /// took it, which ends at `end`: where its length is wrong, as one
    /// that runs past the data of a codestream that ends with it is, at
    /// the marker the search past it found, not where its length says.
    fn body_at(&self, at: usize, end: usize) -> &'a [u8] {
        &self.data[at + 4..end]
    }

    /// Warns of the main header's TLM marker segments where, read in the
    /// order of their index (Ztlm), they do not give the tile-parts the
    /// codestream holds, whole, its EOC marker at `eoc`: each one's tile
    /// (Ttlm) and length (Ptlm, its Psot, or where Psot is 0 the bytes
    /// to the next tile-part or EOC), in the order the codestream holds
    /// them, and no more (T.800 A.7.1). ST 0 numbers them 0, 1, 2 and on,
    /// one to a tile, and ST 3 is reserved (Table A.34). The first segment
    /// that differs is named. The decoder reads no TLM, so nothing else
    /// changes.
    #[cold]
    #[inline(never)]
    fn check_tlm(&mut self, eoc: usize) -> Result<(), Error> {
        // Sorted stably, so that segments of one index, which are warned
        // of, are read in the order the header holds them.
        self.tlm.sort_by_key(|&(z, ..)| z);
        let (tlm, parts) = (&self.tlm, &self.parts_met);
        let end = |j: usize| parts.get(j + 1).map_or(eoc, |p| p.2);
        let mut j = 0;
        let mut wrong = None;
        'segments: for &(_, at, body_end) in tlm {
            let body = self.body_at(at, body_end);
            let Some(&stlm) = body.get(1) else {
                wrong = Some(at);
                break;
            };
            let (st, sp) = (
                usize::from(stlm >> 4 & 3),
                if stlm & 0x40 != 0 { 4 } else { 2 },
            );
            let (entries, rest) = (&body[2..], (body.len() - 2) % (st + sp));
            if st == 3 || rest != 0 {
                wrong = Some(at);
                break;
            }
            for e in entries.chunks_exact(st + sp) {
                let tile = match st {
                    0 => j as u32,
                    1 => u32::from(e[0]),
                    _ => u32::from(u16::from_be_bytes([e[0], e[1]])),
                };
                let length = match sp {
                    2 => u32::from(u16::from_be_bytes([e[st], e[st + 1]])),
                    _ => u32::from_be_bytes([e[st], e[st + 1], e[st + 2], e[st + 3]]),
                };
                let held = parts.get(j).is_some_and(|&(isot, psot, sot)| {
                    let whole = (end(j) - sot) as u64;
                    isot == tile && (length == psot || psot == 0 && u64::from(length) == whole)
                });
                if !held {
                    wrong = Some(at);
                    break 'segments;
                }
                j += 1;
            }
        }
        if wrong.is_none() && j != parts.len() {
            wrong = tlm.last().map(|&(_, at, _)| at);
        }
        match wrong {
            Some(offset) => self.w.push(Warning::InvalidSegment { code: TLM, offset }),
            None => Ok(()),
        }
    }

    /// Warns of the main header's PLM marker segments where, read in the
    /// order of their index (Zplm), one ends inside a packet's length, or a
    /// tile-part's series of lengths (Nplm bytes) does: T.800 A.7.2 has
    /// every segment end with a whole length, the last of its bytes with
    /// bit 7 clear (Table A.36). The lengths themselves are not held to
    /// the packets, which the decoder finds itself.
    #[cold]
    #[inline(never)]
    fn check_plm(&mut self) -> Result<(), Error> {
        self.plm.sort_by_key(|&(z, ..)| z);
        // The bytes of lengths left of the tile-part's series being read.
        let mut left = 0;
        let mut wrong = None;
        for &(_, at, body_end) in &self.plm {
            let body = self.body_at(at, body_end);
            let mut i = 1;
            // The last byte read, where it is a length's.
            let mut last = None;
            while i < body.len() {
                if left == 0 {
                    left = usize::from(body[i]);
                    i += 1;
                    last = None;
                    continue;
                }
                let take = left.min(body.len() - i);
                let byte = body[i + take - 1];
                (left, i, last) = (left - take, i + take, Some(byte));
                if left == 0 && byte & 0x80 != 0 {
                    wrong.get_or_insert(at);
                }
            }
            if last.is_some_and(|byte| byte & 0x80 != 0) {
                wrong.get_or_insert(at);
            }
        }
        match wrong {
            Some(offset) => self.w.push(Warning::InvalidSegment { code: PLM, offset }),
            None => Ok(()),
        }
    }

    /// Reads or warns of the COD, COC, QCD, QCC or RGN marker segment at
    /// `pos` in the header of `tile`'s tile-part whose SOT marker is at
    /// `sot`, the first of its tile-parts the codestream holds where
    /// `first`, which is not a tile-part of index (TPsot) 0 that comes
    /// first (T.800 A.6.1 to A.6.5 put them there). Such a segment is
    /// misplaced, and skipped, but in a tile whose first tile-part has an
    /// index above 0, which came out of order: there those of that first
    /// tile-part are read, and those of the first tile-part of index 0
    /// after it are read aside, and the order the tile's tile-parts are
    /// read in settles which it takes ([`settle`](Self::settle)).
    #[expect(
        clippy::too_many_arguments,
        reason = "a segment, where it lies, and the tile-part it lies in"
    )]
    #[cold]
    #[inline(never)]
    fn coding_aside(
        &mut self,
        code: u16,
        body: &[u8],
        pos: usize,
        n: usize,
        tile: &mut Tile,
        first: bool,
        sot: usize,
    ) -> Result<(), Error> {
        let Tile {
            params, shuffled, ..
        } = tile;
        match shuffled.as_deref_mut() {
            Some(s) if first => {
                self.coding_segment(code, body, pos, n, params)?;
                s.first_at.push((code, pos));
            }
            Some(s) if s.zero_sot == Some(sot) => {
                self.coding_segment(code, body, pos, n, &mut s.zero)?;
                s.zero_at.push((code, pos));
            }
            _ => {
                self.w
                    .push(Warning::MisplacedMarker { code, offset: pos })?;
            }
        }
        Ok(())
    }

    /// Settles which of its headers give the coding parameters of `t`, a
    /// tile whose tile-parts came out of order, from what the walk read of
    /// them, `s`, once they are all read. Where they are read in the order
    /// of their indices (T.800 Table A.5), which puts the one of index 0
    /// first, the tile takes that one's COD, COC, QCD, QCC and RGN marker
    /// segments, as it takes its first tile-part's where they come in
    /// order, and those of the tile-part the codestream holds first are
    /// misplaced (`Warning::MisplacedMarker`); otherwise it keeps those,
    /// and the others are misplaced. A first POC marker segment in the
    /// header of a tile-part of an index above 0 (A.6.6) is found in the
    /// order the tile-parts are read in.
    #[cold]
    #[inline(never)]
    fn settle(&mut self, t: &mut Tile, s: Shuffled) -> Result<(), Error> {
        let by_index = t.indexed_once();
        let misplaced = if by_index && s.aside {
            let (p, z) = (&mut t.params, s.zero);
            (p.cod, p.coc, p.qcd, p.qcc, p.rgn) = (z.cod, z.coc, z.qcd, z.qcc, z.rgn);
            s.first_at
        } else {
            s.zero_at
        };
        for (code, offset) in misplaced {
            self.w.push(Warning::MisplacedMarker { code, offset })?;
        }
        if s.late_poc {
            let first = if by_index {
                t.pocs_at.iter().min_by_key(|&&(index, _)| index)
            } else {
                t.pocs_at.first()
            };
            if let Some(&(_, offset)) = first.filter(|&&(index, _)| index > 0) {
                self.w
                    .push(Warning::MisplacedMarker { code: POC, offset })?;
            }
        }
        Ok(())
    }

    /// Where the search for the end of a tile-part begins whose header is
    /// read no further from a damaged marker segment, which ends at
    /// `next`, before `limit`, and whether the data ends inside the header.
    ///
    /// The segments' bodies may hold any bytes, an embedded codestream's
    /// markers among them, and are no tile-part's (T.800 A.4.2): so the
    /// segments from `next` on are passed by their lengths, unread, as far
    /// as each lands on a marker, and the search begins where packet data
    /// begins, after SOD, or at an SOT or EOC marker that ends the header.
    /// Where a length lands on bytes that are no marker, the walk goes on
    /// from the next marker a header may hold, or SOT or EOC, found by
    /// searching forward from where it lands, as the header walk searches
    /// past such a length. Where one runs past the end of the data or is
    /// below 2, nothing says where its segment's body ends, and the search
    /// begins where the segment does; where the header reaches `limit`, it
    /// begins there. A `limit` the tile-part's length sets, before the end
    /// of the data, is not the header's end where the header's lengths run
    /// on past it, as in the header walk ([`header_runs_on`]); where they
    /// do not, a length that runs past it gives way to it, and the search
    /// begins there. The data ends inside the header where it does inside a
    /// segment, its length, or before the next marker, as in the header
    /// walk.
    ///
    /// [`header_runs_on`]: Self::header_runs_on
    // Out of line, so that the header walk of a tile-part that holds no
    // damage is laid out as it was without it.
    #[cold]
    #[inline(never)]
    fn past_damage(&mut self, mut next: usize, mut limit: usize) -> (usize, bool) {
        let (data, end) = (self.data, self.end);
        loop {
            if next + 2 > limit {
                if limit < end && self.header_runs_on(next, limit) {
                    limit = end;
                    continue;
                }
                return (next, limit == end);
            }
            let code = u16_at(data, next).unwrap_or(0);
            if code < 0xFF00 {
                // The last length lands on bytes that are no marker: as the
                // header walk does, the next marker it may meet is searched
                // for from there, not from where that segment begins.
                next = search(data, next + 1, limit, met_in_tile_part_header).unwrap_or(limit);
                continue;
            }
            if code == SOT || code == EOC {
                return (next, false);
            }
            self.log.met(code);
            if code == SOD {
                return (next + 2, false);
            }
            let seg = next;
            if is_lengthless(code) {
                next += 2;
                continue;
            }
            let length = |limit: usize| {
                u16_at(data, seg + 2)
                    .filter(|_| seg + 4 <= limit)
                    .map(usize::from)
            };
            if limit < end
                && length(limit).is_none_or(|l| seg + 2 + l > limit)
                && self.header_runs_on(seg, limit)
            {
                limit = end;
            }
            match length(limit) {
                Some(l) if l < 2 => return (seg, false),
                Some(l) if seg + 2 + l <= limit => next = seg + 2 + l,
                _ if limit < end => return (limit, false),
                _ => return (seg, true),
            }
        }
    }

    /// Whether a tile-part header goes on past `limit`, where its
    /// tile-part's length lands inside it, before the end of the data: the
    /// length lands where no tile-part plausibly begins and the codestream
    /// does not end, and the header's marker segments from the marker at
    /// `at` on, which holds that place or begins there, passed by their
    /// lengths as [`past_damage`] passes them, run on to SOD within the
    /// data, or past its end where the codestream may go on past it.
    ///
    /// A tile-part's length that lands inside one of its header's segments
    /// disagrees with that segment's length, and nothing in T.800 says
    /// which to believe (A.4.2, A.4.3). Where the header's lengths run on
    /// to SOD, it is the tile-part's length that is wrong, as a length
    /// that lands inside packet data is: the header is read on to its SOD
    /// and the tile-part keeps its packet data, and the bytes the
    /// segments' lengths cover, which may hold an embedded codestream's
    /// markers, are no tile-part's. Where they do not, as where a length
    /// lands on bytes that are no marker or on an SOT or EOC marker, the
    /// segment's length may be the wrong one, and the tile-part's is
    /// taken. So it is where it lands on an EOC marker, or on an SOT
    /// marker segment whose own length is 0, runs past the data or lands
    /// on an SOT or EOC marker in turn, as a tile-part's that follows does,
    /// and an embedded codestream's that a damaged length happens upon
    /// rarely does; where the data ends inside that SOT marker segment,
    /// either may be, and the header decides. Data that ends inside the
    /// header is a prefix that a longer one holds more of, unless it ends
    /// with the codestream: in a codestream box that is whole, or with an
    /// EOC marker.
    ///
    /// [`past_damage`]: Self::past_damage
    // Out of line, as `past_damage` is: only damage reaches it.
    #[cold]
    #[inline(never)]
    fn header_runs_on(&self, mut at: usize, limit: usize) -> bool {
        let (data, end) = (self.data, self.end);
        let begins = match self.code(limit) {
            Some(EOC) => true,
            Some(SOT) if limit + 12 <= end && u16_at(data, limit + 2) == Some(10) => {
                let psot = u32_at(data, limit + 6).map_or(0, |p| p as usize);
                let next = limit.saturating_add(psot);
                psot == 0
                    || psot >= 14
                        && (next.saturating_add(2) > end
                            || matches!(self.code(next), Some(SOT | EOC)))
            }
            _ => false,
        };
        if begins {
            return false;
        }
        let open = || !self.whole && end.checked_sub(2).and_then(|e| self.code(e)) != Some(EOC);
        loop {
            let Some(code) = self.code(at) else {
                return open();
            };
            if code == SOD {
                return true;
            }
            if code < 0xFF00 || code == SOT || code == EOC {
                return false;
            }
            if is_lengthless(code) {
                at += 2;
                continue;
            }
            match u16_at(data, at + 2).filter(|_| at + 4 <= end) {
                Some(len) if len < 2 => return false,
                Some(len) => at += 2 + usize::from(len),
                None => return open(),
            }
        }
    }

    /// Where a tile-part's packet data ends within the data, where its
    /// length says it ends, and where the next marker starts. Where it
    /// `follows` on to the marker its length lands on, or begins before
    /// where the tile-parts of an image of several tiles are spared
    /// ([`spared_end`](Self::spared_end)), its packet data is not searched
    /// for one.
    fn tile_part_end(
        &mut self,
        sot: usize,
        from: usize,
        claimed: Option<usize>,
        follows: bool,
    ) -> Result<(usize, usize, usize), Error> {
        let data = self.data;
        let end = self.end;
        let lands = |e: usize| e + 2 > end || matches!(self.code(e), Some(SOT | EOC));
        if let Some(e) = claimed.filter(|&e| e >= from && e <= end && lands(e)) {
            // Packet data holds neither marker, so one inside the length
            // ends the tile-part there: the length spans the tile-parts
            // after it.
            let inside = if follows || sot < self.spared {
                None
            } else {
                find_sot_or_eoc::<true>(data, from, e)
            };
            return match inside {
                None => Ok((e, e, e)),
                Some(f) => {
                    self.w.push(Warning::LengthMismatch { offset: sot })?;
                    Ok((f, f, f))
                }
            };
        }
        let found = find_sot_or_eoc::<false>(data, from, end);
        match (claimed, found) {
            (Some(e), None) if e > end => {
                self.w.push(Warning::LengthPastEnd { offset: sot })?;
                // In a codestream box that is whole, no longer prefix brings
                // the tile-part more, and what follows the box is not its
                // data.
                let claimed = if self.whole { end } else { e };
                Ok((end, claimed, end))
            }
            (None, Some(f)) if self.code(f) == Some(EOC) => Ok((f, f, f)),
            // A length of 0 runs to EOC, which a longer prefix may bring
            // unless the codestream's box is whole.
            (None, None) if !self.whole => Ok((end, usize::MAX, end)),
            (None, None) => Ok((end, end, end)),
            (_, found) => {
                self.w.push(Warning::LengthMismatch { offset: sot })?;
                let f = found.unwrap_or(end);
                Ok((f, f, f))
            }
        }
    }

    /// Reads the marker segment at `pos` of the header of `tile`'s
    /// tile-part whose SOT marker is at `sot`, the first of its tile-parts
    /// the codestream holds where `first`.
    #[expect(
        clippy::too_many_arguments,
        reason = "a segment, where it lies, and the tile-part it lies in"
    )]
    fn tile_part_segment(
        &mut self,
        code: u16,
        body: &[u8],
        pos: usize,
        n: usize,
        tile: &mut Tile,
        first: bool,
        sot: usize,
    ) -> Result<(), Error> {
        self.check_shortest(code, body, pos)?;
        let index = self.data[sot + 10];
        match code {
            COD | COC | QCD | QCC | RGN if !first || index > 0 => {
                self.coding_aside(code, body, pos, n, tile, first, sot)?;
            }
            POC => {
                // A tile's progressions are first described in its first
                // tile-part's header (T.800 A.6.6, B.12.3); a later one's
                // are taken all the same, after any the tile has. Of a tile
                // whose tile-parts have come out of order, which header is
                // first is settled once they are all read.
                let had = tile.params.poc.len();
                if had == 0 && index > 0 {
                    if tile.order.is_empty() {
                        self.w
                            .push(Warning::MisplacedMarker { code, offset: pos })?;
                    } else {
                        tile.shuffled.get_or_insert_default().late_poc = true;
                    }
                }
                self.coding_segment(code, body, pos, n, &mut tile.params)?;
                if tile.params.poc.len() > had {
                    for v in &mut tile.params.poc[had..] {
                        v.part = index;
                    }
                    tile.pocs_at.push((index, pos));
                }
            }
            COD | COC | QCD | QCC | RGN => {
                self.coding_segment(code, body, pos, n, &mut tile.params)?;
            }
            PPT => {
                let (&z, _) = body.split_first().ok_or(Error::Invalid {
                    what: "PPT length",
                    offset: pos,
                })?;
                self.index(code, z, pos)?;
                tile.ppt.push((z, pos + 5..pos + 4 + body.len()));
            }
            PLT => {
                if let Some(&z) = body.first() {
                    self.index(code, z, pos)?;
                }
                // Each segment of the series ends with a whole packet
                // length (T.800 A.7.3): its last byte has bit 7 clear
                // (Table A.36).
                if body.len() > 1 && body[body.len() - 1] & 0x80 != 0 {
                    self.w.push(Warning::InvalidSegment { code, offset: pos })?;
                }
            }
            COM => self.comment(body, pos)?,
            _ => {}
        }
        Ok(())
    }
}

/// Reads across a list of ranges of the data as one run of bytes.
struct Chunks<'a> {
    data: &'a [u8],
    ranges: Vec<Range<usize>>,
    index: usize,
    pos: usize,
}

impl<'a> Chunks<'a> {
    fn new(data: &'a [u8], ranges: &[(u8, Range<usize>)]) -> Self {
        let ranges: Vec<_> = ranges.iter().map(|r| r.1.clone()).collect();
        let pos = ranges.first().map_or(0, |r| r.start);
        Self {
            data,
            ranges,
            index: 0,
            pos,
        }
    }

    fn byte(&mut self) -> Option<u8> {
        loop {
            let r = self.ranges.get(self.index)?;
            if self.pos < r.end {
                let b = self.data[self.pos];
                self.pos += 1;
                return Some(b);
            }
            self.index += 1;
            self.pos = self.ranges.get(self.index).map_or(0, |r| r.start);
        }
    }

    /// The next four bytes as a big-endian number, and, where a range ends
    /// among them, where the range their first lies in starts.
    fn u32(&mut self) -> Option<(u32, Option<usize>)> {
        let mut v = 0u32;
        let mut first = None;
        for _ in 0..4 {
            v = v << 8 | u32::from(self.byte()?);
            // The range the byte came from.
            first.get_or_insert(self.index);
        }
        let split = first.filter(|&i| i != self.index);
        Some((v, split.map(|i| self.ranges[i].start)))
    }

    /// Whether no byte remains.
    fn at_end(&self) -> bool {
        let rest = self.ranges.get(self.index..).unwrap_or_default();
        let from = |i: usize, r: &Range<usize>| if i == 0 { self.pos } else { r.start };
        rest.iter().enumerate().all(|(i, r)| from(i, r) >= r.end)
    }

    /// The next `n` bytes, or as many as remain, as ranges of the data.
    fn take(&mut self, mut n: usize) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        while n > 0 {
            let Some(r) = self.ranges.get(self.index) else {
                break;
            };
            let avail = r.end - self.pos;
            if avail == 0 {
                self.index += 1;
                self.pos = self.ranges.get(self.index).map_or(0, |r| r.start);
                continue;
            }
            let k = avail.min(n);
            out.push(self.pos..self.pos + k);
            self.pos += k;
            n -= k;
        }
        out
    }
}

#[cfg(test)]
mod tests;
