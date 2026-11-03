//! What the crate's calls can fail with, and what a parse or decode can
//! work around.

use std::collections::HashSet;
use std::fmt;

/// Why a call failed: a parse, decode, encode or resize.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The data is neither a JPEG 2000 codestream nor a JP2 file.
    #[error("not a JPEG 2000 codestream or JP2 file")]
    NotJpeg2000,
    /// The data ends before the main header does, so there is nothing to
    /// decode. A JP2 file that ends before its codestream box, or between
    /// boxes with none of them a codestream box, is truncated too: a prefix
    /// of a longer file can end there.
    #[error("the data ends inside the main header")]
    Truncated,
    /// A header holds a value the standard does not allow, or a JP2 file's
    /// boxes do not fit together.
    #[error("invalid {what} at byte {offset}")]
    Invalid {
        /// What is wrong.
        what: &'static str,
        /// Where in the data the offending marker segment or box starts.
        /// Where no single one is to blame, it is the codestream's start for
        /// what its main header lacks or holds together (no COD or QCD, PPM
        /// with PPT), and 0 otherwise: a JP2 file with no codestream box,
        /// its component mapping and palette columns, a missing
        /// quantisation step.
        offset: usize,
    },
    /// The data needs something outside Part 1 and its JP2 file format, or
    /// outside what this crate decodes: a Part 2 capability or marker
    /// segment that changes decoding, HTJ2K code-blocks, a Motion JPEG 2000
    /// or JPX file that a JP2 reader cannot read.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The image is larger than the [`Limits`](crate::Limits) allow; or its
    /// tile-part headers would have a parse hold coding parameters for more
    /// tile-components than the data has bytes (at least 65536 allowed),
    /// which no conforming codestream needs, since every tile-component it
    /// holds has a packet of at least a byte.
    #[error("{what} is {value}, over the limit of {limit}")]
    LimitExceeded {
        /// Which limit.
        what: &'static str,
        /// The value the codestream asks for.
        value: u64,
        /// The limit.
        limit: u64,
    },
    /// The request cannot be met: a decode's for this codestream, or an
    /// encode's or a resize's for the image handed in, as
    /// [`Encoder::encode`](crate::Encoder::encode) lists.
    #[error("invalid request: {0}")]
    InvalidRequest(&'static str),
    /// An encode's parameters are outside their own range, break a limit of
    /// Part 1 or of the profile they declare, or do not fit the image: the
    /// message names the parameter and the limit.
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
    /// The system refused memory: for a decode's samples or working
    /// planes, which may be more than the address space can hold.
    #[error("the system refused memory")]
    OutOfMemory,
    /// The data passed to a decode, a reach or an extend does not begin with
    /// the data the codestream was parsed from: it is shorter, or its first
    /// bytes, as many as were parsed, differ from them. They are compared
    /// by a 64-bit digest of them all, so data that differs is taken for
    /// the same only by a chance of about one in 2^64.
    #[error("the data is not the data the codestream was parsed from")]
    DataMismatch,
    /// Strict mode met something lenient mode would have worked around.
    #[error("strict mode: {0}")]
    Strict(Warning),
    /// The request's cancellation flag was raised.
    #[error("cancelled")]
    Cancelled,
}

/// Something lenient mode worked around, and strict mode refuses.
///
/// Offsets count bytes from the start of the data passed in, a JP2 file's
/// boxes included.
///
/// A parse or a decode records each warning once: a warning equal to one
/// already recorded, of the same kind with the same offset or tile, adds
/// nothing. It records at most 256 distinct warnings, the first it meets,
/// and drops the rest.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Warning {
    /// The data ends before the codestream does: some tile-part, or the
    /// EOC marker, is missing or cut short. A prefix of a file decodes to
    /// what its whole packets give.
    Truncated,
    /// Bytes follow the EOC marker. They are ignored.
    TrailingData {
        /// Where the EOC marker ends.
        offset: usize,
    },
    /// A tile-part's length (Psot) runs past the end of the data. It is read
    /// to the end, as a truncated tile-part.
    LengthPastEnd {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A tile-part's length (Psot) does not end on an SOT or EOC marker, or
    /// is zero on a tile-part other than the last. The tile-part runs to the
    /// next SOT or EOC marker found by searching forward.
    LengthMismatch {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A marker segment the decoder does not know. It was skipped by its
    /// length where that ended on a marker valid there, and otherwise by
    /// searching forward for one.
    UnknownMarker {
        /// The marker code, 0xFF00 to 0xFFFF; or, where damage left no
        /// marker where one should begin (after a marker that carries no
        /// segment, or after an SOT marker segment), the two bytes there.
        code: u16,
        /// Where the marker starts.
        offset: usize,
        /// The part of ISO/IEC 15444 that defines the code, where one does.
        defined_by: Option<&'static str>,
    },
    /// A tile-part header's marker segment runs past the end of its
    /// tile-part or of the data, or has a length below 2. The header, and
    /// with it the tile-part, ends there: the tile-part has no packet data.
    SegmentOverrun {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A marker segment's length is wrong:
    ///
    /// - In a main header, it ends neither on a marker nor at the end of the
    ///   data. The segment is taken to run to the next marker valid there,
    ///   found by searching forward; where there is none, the length is
    ///   kept, and nothing after it is read.
    /// - In a tile-part header, it ends on bytes that are not a marker. The
    ///   next marker valid there is searched for from them.
    /// - An SOT marker segment's length is not 10. Its tile-part is skipped
    ///   to the next SOT or EOC marker found by searching forward.
    /// - It counts bytes past the segment's last field: SIZ's length is more
    ///   than 38 + 3 * Csiz, or a COD, COC, QCD, QCC, RGN or POC segment
    ///   holds bytes after its last field. They are ignored.
    /// - PPM's marker segments together hold fewer bytes than the Nppm of
    ///   the tile-parts the codestream holds call for, or, in a codestream
    ///   whole, more (T.800 A.7.4). Each tile-part takes what they hold of
    ///   its headers, and bytes left over are ignored. The offset is that
    ///   of the last PPM segment, by Zppm.
    BadSegmentLength {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A tile-part header's marker segment holds a value the standard does
    /// not allow. The header, and with it the tile-part, ends there: the
    /// tile-part has no packet data. Or a POC marker segment, in a main or
    /// tile-part header, holds a progression whose bounds T.800 Table A.32
    /// does not allow: a start resolution past 32, an end resolution past
    /// 33 or not past its start, an end component not past its start, or
    /// no layer. It gives the packets its bounds cover, if any.
    InvalidSegment {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A marker or marker segment appears where the standard does not allow
    /// it. A segment is skipped; an SOT or EOC marker in a tile-part header
    /// ends the header, and the tile-part has no packet data.
    MisplacedMarker {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A header holds a second COD or QCD marker segment, which T.800
    /// allows once in each header. The later one is used. Or it holds a
    /// second TLM, PLT, PPM or PPT marker segment of one index (Ztlm,
    /// Zplt, Zppm or Zppt), which numbers each apart from the header's
    /// others of its kind, so that no more than 256 can be (T.800 A.7):
    /// those of one index are read in the order the header holds them.
    DuplicateSegment {
        /// The marker code.
        code: u16,
        /// Where the second one starts.
        offset: usize,
    },
    /// The codestream ends with its EOC marker straight after its main
    /// header, holding no tile-part, though T.800 A.4.2 requires one. Every
    /// tile is missing.
    NoTileParts,
    /// A tile-part's index (TPsot) is not the number of its tile's
    /// tile-parts before it in the codestream: they are out of order, or one
    /// is missing or repeated. Its packet data is read in the order the
    /// codestream holds it. Or, in a codestream whole, its count of its
    /// tile's tile-parts (TNsot) is neither 0 nor how many the codestream
    /// holds (T.800 A.4.2); the count is not used.
    TilePartOrder {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A tile-part names a tile the image does not have, and is skipped.
    BadTileIndex {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A packet is damaged: its header holds values that cannot be right or
    /// runs into a marker, ends where its tile-part is whole, or gives
    /// bodies that run past a whole tile-part. A header PPM holds is
    /// damaged where the PPM headers end inside it, and one PPT holds
    /// where the PPT headers end inside it once the codestream is whole.
    /// The tile's later packets are not read, from its tile-part or any
    /// later one, unless SOP marker segments may mark them and PPT does not
    /// hold their headers: reading then takes up again at the first SOP
    /// marker segment of a later tile-part, for the packets of precincts
    /// that lost none before.
    BadPacketHeader {
        /// The tile.
        tile: u32,
    },
    /// An EPH marker the coding style promises is missing after a packet
    /// header, and the packet is read on without it. Where the data, or
    /// the PPT headers of a codestream the data cuts short, end where the
    /// marker would be, that is truncation, not this.
    MissingEph {
        /// The tile.
        tile: u32,
    },
    /// A code-block's data holds a marker (0xFF followed by a byte above
    /// 0x8F). Its data ends there.
    MarkerInCodeBlock {
        /// The tile.
        tile: u32,
    },
    /// A code-block's packet headers give it more coding passes than its
    /// bit-planes allow, as where its zero bit-planes are as many as its
    /// Mb (T.800 B.10.5) or more, which leaves it none. The passes past the
    /// last are not decoded.
    TooManyPasses {
        /// The tile.
        tile: u32,
    },
    /// A segmentation symbol decoded wrong, so a code-block's data is
    /// damaged. Its passes after that point are not decoded.
    BadSegmentationSymbol {
        /// The tile.
        tile: u32,
    },
    /// The three components a colour transform joins differ in their
    /// samples' number or place, or in wavelet, or the image has fewer than
    /// three, so the transform was not applied to a tile.
    ColourTransformSkipped {
        /// The tile.
        tile: u32,
    },
    /// The three components a colour transform joins differ in bit depth,
    /// which T.800 G.2 and G.3 do not allow. The transform was applied to
    /// the tile all the same, as the encoder applied it.
    ColourTransformDepth {
        /// The tile.
        tile: u32,
    },
    /// A tile's POC marker segments give more progression volumes than
    /// [`Limits::max_progression_volumes`](crate::Limits::max_progression_volumes).
    /// The tile's packets are read through the volumes up to the limit;
    /// those only later volumes give are not.
    TooManyVolumes {
        /// The tile.
        tile: u32,
    },
    /// The codestream declares Profile 0 or Profile 1 in SIZ's Rsiz but
    /// breaks one of the profile's restrictions (T.800 A.10, Table A.45).
    /// It is decoded all the same.
    ProfileRestriction {
        /// The profile Rsiz declares, 0 or 1.
        profile: u8,
        /// The restriction broken, as Table A.45 names its row: "image
        /// size", "tiles", "image and tile origin", "RGN marker segment",
        /// "sub-sampling", "code-block size", "code-block style", "packed
        /// headers", "COD, COC, QCD, QCC" (the marker segments the main
        /// header alone may hold), "LL resolution", "parsability",
        /// "tile-parts" or "precinct size".
        restriction: &'static str,
    },
    /// A box a JP2 file must hold is missing (T.800 I.2.2 and I.5): the
    /// file type box, the header box, or the header box's image header or
    /// colour specification box. The file is read without it.
    MissingBox {
        /// The box's type, such as `*b"ftyp"`.
        kind: [u8; 4],
    },
    /// A JP2 box lies where T.800 I.2.2 and I.5 do not allow it. A file
    /// type box that does not follow the signature is read; so is a header
    /// box after the codestream box, where none comes before it, and an
    /// image header box that is not the first in its header box. A second
    /// header box, or a second image header, bits per component, palette,
    /// component mapping, channel definition or resolution box in one
    /// header box, is ignored.
    MisplacedBox {
        /// The box's type.
        kind: [u8; 4],
        /// Where the box starts.
        offset: usize,
    },
    /// A JP2 box disagrees with the codestream: an image header box whose
    /// height, width or component count is not that of SIZ's image (T.800
    /// I.5.3.1), a component mapping box with a mapping type Table I.14
    /// reserves (MTYP past 1), which is read as direct use, or that names
    /// a component the codestream does not have or a column the palette
    /// does not have, which a decode into pixels refuses with
    /// [`Error::Invalid`] where it applies the mapping, or a channel
    /// definition box I.5.3.6 does not allow: one that names a channel the
    /// image does not have, leaves one of its channels out, gives a colour
    /// of the colour space no channel, or gives two channels one type and
    /// association, but where either is unspecified. The codestream's size
    /// is used, the definitions are read as they are, and a definition of
    /// a channel the image lacks is ignored.
    InvalidBox {
        /// The box's type.
        kind: [u8; 4],
        /// Where the box starts.
        offset: usize,
    },
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Warning::Truncated => f.write_str("the data ends before the codestream does"),
            Warning::TrailingData { offset } => write!(f, "bytes after EOC at byte {offset}"),
            Warning::LengthPastEnd { offset } => write!(
                f,
                "the tile-part at byte {offset} claims more bytes than the data holds"
            ),
            Warning::LengthMismatch { offset } => write!(
                f,
                "the tile-part at byte {offset} has a length that does not end on a marker"
            ),
            Warning::UnknownMarker {
                code,
                offset,
                defined_by,
            } => {
                write!(f, "unknown marker 0x{code:04X} at byte {offset}")?;
                match defined_by {
                    Some(part) => write!(f, " ({part})"),
                    None => Ok(()),
                }
            }
            Warning::SegmentOverrun { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} runs past its end"
            ),
            Warning::BadSegmentLength { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} has a length that does not end on a marker"
            ),
            Warning::InvalidSegment { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} holds a value the standard does not allow"
            ),
            Warning::MisplacedMarker { code, offset } => write!(
                f,
                "the marker 0x{code:04X} at byte {offset} is not allowed there"
            ),
            Warning::DuplicateSegment { code, offset } => write!(
                f,
                "a second marker segment 0x{code:04X} in its header at byte {offset}"
            ),
            Warning::NoTileParts => f.write_str("the codestream holds no tile-part"),
            Warning::TilePartOrder { offset } => {
                write!(f, "the tile-part at byte {offset} is out of order")
            }
            Warning::BadTileIndex { offset } => {
                write!(
                    f,
                    "the tile-part at byte {offset} names a tile that does not exist"
                )
            }
            Warning::BadPacketHeader { tile } => {
                write!(f, "a damaged packet header in tile {tile}")
            }
            Warning::MissingEph { tile } => write!(f, "a missing EPH marker in tile {tile}"),
            Warning::MarkerInCodeBlock { tile } => {
                write!(f, "a marker inside code-block data in tile {tile}")
            }
            Warning::TooManyPasses { tile } => {
                write!(
                    f,
                    "a code-block with more passes than bit-planes in tile {tile}"
                )
            }
            Warning::BadSegmentationSymbol { tile } => {
                write!(f, "a wrong segmentation symbol in tile {tile}")
            }
            Warning::ColourTransformSkipped { tile } => write!(
                f,
                "the colour transform could not be applied to tile {tile}"
            ),
            Warning::ColourTransformDepth { tile } => write!(
                f,
                "the colour transform joins components of different bit depths in tile {tile}"
            ),
            Warning::TooManyVolumes { tile } => {
                write!(f, "more progression volumes than the limit in tile {tile}")
            }
            Warning::ProfileRestriction {
                profile,
                restriction,
            } => write!(
                f,
                "the codestream breaks Profile {profile}'s restriction on {restriction} (T.800 Table A.45)"
            ),
            Warning::MissingBox { kind } => {
                write!(f, "the JP2 file has no '{}' box", box_name(kind))
            }
            Warning::MisplacedBox { kind, offset } => write!(
                f,
                "the JP2 box '{}' at byte {offset} is not allowed there",
                box_name(kind)
            ),
            Warning::InvalidBox { kind, offset } => write!(
                f,
                "the JP2 box '{}' at byte {offset} disagrees with the codestream",
                box_name(kind)
            ),
        }
    }
}

/// A box type as text, bytes outside printable ASCII escaped.
fn box_name(kind: &[u8; 4]) -> String {
    kind.iter()
        .flat_map(|&b| std::ascii::escape_default(b))
        .map(char::from)
        .collect()
}

/// How a parse or decode treats input that departs from the standard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Mode {
    /// Decode every conforming codestream, and also work around damage and
    /// truncation where the data allows, reporting each as a [`Warning`].
    #[default]
    Lenient,
    /// Fail with [`Error::Strict`] where lenient mode would report a
    /// warning.
    Strict,
}

/// The most distinct warnings a parse or decode records.
pub(crate) const MAX_WARNINGS: usize = 256;

/// Collects warnings, failing at the first in strict mode. It records each
/// distinct warning once, in the order met, and no more than
/// [`MAX_WARNINGS`] of them.
#[derive(Debug)]
pub(crate) struct Warnings {
    mode: Mode,
    list: Vec<Warning>,
    /// The warnings in `list`.
    seen: HashSet<Warning>,
}

impl Warnings {
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            mode,
            list: Vec::new(),
            seen: HashSet::new(),
        }
    }

    /// Records `warning`, or fails with it in strict mode.
    pub(crate) fn push(&mut self, warning: Warning) -> Result<(), Error> {
        if self.mode == Mode::Strict {
            return Err(Error::Strict(warning));
        }
        self.record(warning);
        Ok(())
    }

    fn record(&mut self, warning: Warning) {
        if self.list.len() < MAX_WARNINGS && self.seen.insert(warning.clone()) {
            self.list.push(warning);
        }
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// Warnings recorded so far.
    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    /// Drops the warnings recorded after the first `len`.
    pub(crate) fn truncate(&mut self, len: usize) {
        if len < self.list.len() {
            for w in self.list.drain(len..) {
                self.seen.remove(&w);
            }
        }
    }

    pub(crate) fn into_vec(self) -> Vec<Warning> {
        self.list
    }

    /// Records each of `warnings` in turn, failing in neither mode.
    pub(crate) fn extend_from(&mut self, warnings: &[Warning]) {
        for w in warnings {
            self.record(w.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_warning_is_recorded_once_until_it_is_dropped() {
        let mut w = Warnings::new(Mode::Lenient);
        let a = Warning::BadTileIndex { offset: 1 };
        let b = Warning::BadTileIndex { offset: 2 };
        w.push(a.clone()).unwrap();
        w.push(a.clone()).unwrap();
        w.push(b.clone()).unwrap();
        assert_eq!(w.len(), 2);
        w.truncate(1);
        w.extend_from(&[b.clone(), a.clone(), b.clone()]);
        assert_eq!(w.into_vec(), [a, b]);
    }

    #[test]
    fn at_most_the_cap_is_recorded() {
        let mut w = Warnings::new(Mode::Lenient);
        let many: Vec<Warning> = (0..MAX_WARNINGS + 10)
            .map(|offset| Warning::BadTileIndex { offset })
            .collect();
        w.extend_from(&many[..10]);
        for x in &many {
            w.push(x.clone()).unwrap();
        }
        assert_eq!(w.len(), MAX_WARNINGS);
        // Dropping some makes room for others again.
        w.truncate(MAX_WARNINGS - 1);
        w.push(many[MAX_WARNINGS + 5].clone()).unwrap();
        let list = w.into_vec();
        assert_eq!(list[..MAX_WARNINGS - 1], many[..MAX_WARNINGS - 1]);
        assert_eq!(list[MAX_WARNINGS - 1], many[MAX_WARNINGS + 5]);
    }

    #[test]
    fn strict_mode_fails_at_the_first_warning() {
        let mut w = Warnings::new(Mode::Strict);
        let a = Warning::Truncated;
        assert_eq!(w.push(a.clone()), Err(Error::Strict(a)));
        assert_eq!(w.len(), 0);
    }
}
