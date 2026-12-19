//! What the crate's calls can fail with, and what a parse or decode can
//! work around.

use std::collections::{HashSet, TryReserveError};
use std::fmt;

use crate::few::Few;

/// Why a call failed.
///
/// Each error's message says what went wrong, in words you can log or show.
/// These are often worth handling on their own:
///
/// - [`Truncated`](Self::Truncated): the file has not arrived far enough. Try
///   again with more of it.
/// - [`LimitExceeded`](Self::LimitExceeded): the image is larger than your
///   [`Limits`](crate::Limits) allow.
/// - [`Unsupported`](Self::Unsupported): the file is valid, but needs something
///   this crate does not do.
/// - [`Cancelled`](Self::Cancelled): you asked it to stop.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The data is neither a JPEG 2000 codestream nor a JP2 file.
    #[error("not a JPEG 2000 codestream or JP2 file")]
    NotJpeg2000,
    /// The data ends before the main header does, so there is nothing to
    /// decode.
    ///
    /// A JP2 file that ends before its codestream box, or between boxes with
    /// none of them a codestream box, is truncated too: a prefix of a longer
    /// file can end there.
    #[error("the data ends before the main header does")]
    Truncated,
    /// A header holds a value the standard does not allow.
    ///
    /// Or a JP2 file's boxes do not fit together.
    #[error("invalid {what}{}", AtByte(*offset))]
    Invalid {
        /// What is wrong.
        what: &'static str,
        /// Byte offset of the offending marker segment or box. Errors about
        /// missing or incompatible main-header segments, such as missing COD
        /// or QCD or combined PPM and PPT, use the codestream's start. Other
        /// errors without one offending segment use zero, including a
        /// missing codestream box, a component mapping naming a missing
        /// component or palette column, or a missing quantisation step.
        ///
        /// The message names the byte where this is not zero.
        offset: usize,
    },
    /// The data needs something this crate does not decode.
    ///
    /// It is outside Part 1, HTJ2K and their JP2 and JPH file formats, or
    /// outside what this crate decodes of them: a Part 2 capability SIZ
    /// flags, or a Part 2 value in a Part 1 marker segment, or a Motion JPEG
    /// 2000 or JPX file that a JP2 reader cannot read.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The image exceeds [`Limits`](crate::Limits).
    ///
    /// Parsing also limits stored coding parameters when tile-part headers
    /// would create more tile-component entries than there are input bytes,
    /// with at least 65536 entries allowed. Conforming input needs no more,
    /// because every present tile-component has a packet of at least one
    /// byte. A JP2 file's ICC profile is likewise limited to curve tables of
    /// 65,536 entries.
    #[error("{what} is {value}, over the limit of {limit}")]
    LimitExceeded {
        /// Which limit.
        what: &'static str,
        /// The value the codestream asks for.
        value: u64,
        /// The limit.
        limit: u64,
    },
    /// The request cannot be met.
    ///
    /// It is a decode's for this codestream, or an encode's or a resize's for
    /// the image handed in, as [`Encoder::encode`](crate::Encoder::encode)
    /// lists, or a transcode's of a prefix that holds no quality layer
    /// whole; or a decode, an encode or a transcode on an
    /// [`Executor`](crate::decode::Executor) that did not run every job it
    /// was given.
    #[error("invalid request: {0}")]
    InvalidRequest(&'static str),
    /// An encode's parameters are out of range, or do not fit the image.
    ///
    /// They are outside their own range, break a limit of Part 1 or of the
    /// profile they declare, or do not fit the image. The message names the
    /// parameter and the limit.
    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
    /// The system refused memory.
    ///
    /// The memory was for a decode's samples or working planes, which may be
    /// more than the address space can hold, for a tile's layout, or for an
    /// encode's or a resize's working memory.
    #[error("the system refused memory")]
    OutOfMemory,
    /// The data passed in does not begin with the data the codestream was
    /// parsed from.
    ///
    /// The data of a decode, a reach or an extend is shorter, or its first
    /// bytes, as many as were parsed, differ from them. They are compared by
    /// a 64-bit digest of them all, so data that differs is taken for the
    /// same only by a chance of about one in 2^64.
    #[error("the data is not the data the codestream was parsed from")]
    DataMismatch,
    /// Strict mode met something lenient mode would have worked around.
    #[error("strict mode: {0}")]
    Strict(Warning),
    /// The request's cancellation flag was raised.
    #[error("cancelled")]
    Cancelled,
}

/// Where [`Error::Invalid`] lies, in its message: " at byte" and the
/// offset, or nothing where the offset is zero, which stands for no byte.
struct AtByte(usize);

impl fmt::Display for AtByte {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            0 => Ok(()),
            offset => write!(f, " at byte {offset}"),
        }
    }
}

impl From<TryReserveError> for Error {
    /// A reservation the system refused is [`Error::OutOfMemory`].
    fn from(_: TryReserveError) -> Self {
        Error::OutOfMemory
    }
}

/// Something wrong with a file that lenient mode worked around. Strict mode
/// refuses it instead.
///
/// Most programs only need to log these, as each displays as a message.
/// [`Truncated`](Self::Truncated) is the common one: the file was cut short, or
/// is still arriving.
///
/// Offsets count bytes from the start of the data you passed in, including a
/// JP2 file's boxes. A `tile` is the number of the tile affected, in raster
/// order from 0.
///
/// A parse or a decode records each warning once: the same kind at the same
/// offset, or in the same tile, is not repeated. It keeps the first 256
/// distinct warnings, and drops the rest.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Warning {
    /// The data ends before the codestream does.
    ///
    /// Some tile-part, or the EOC marker, is missing or cut short. A prefix
    /// of a file decodes to what its whole packets give.
    Truncated,
    /// Bytes follow the EOC marker. They are ignored.
    TrailingData {
        /// Where the EOC marker ends.
        offset: usize,
    },
    /// A tile-part's length (Psot) runs past the end of the data.
    ///
    /// It is read to the end, as a truncated tile-part.
    LengthPastEnd {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A tile-part's length (Psot) is wrong.
    ///
    /// The tile-part is read up to the next SOT or EOC marker, found by searching
    /// forward. The length is wrong where:
    ///
    /// - it does not end on an SOT or EOC marker;
    /// - it is zero on a tile-part other than the last;
    /// - it ends on such a marker, but passes another in the tile-part's packet
    ///   data, which can hold neither: it spans the tile-parts after it;
    /// - it ends inside the tile-part's own header, whose segments run on past it
    ///   to SOD.
    LengthMismatch {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A marker segment the decoder does not know.
    ///
    /// It was skipped by its length where that ended on a marker valid there,
    /// and otherwise by searching forward for one. A marker segment of Part 2
    /// (T.801 Table A.19), Part 8 or Part 11 is one, in a codestream whose
    /// SIZ flags no Part 2 capability: T.800 A.1 has a decoder discard a
    /// segment it does not specify by its length.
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
    /// A tile-part header's marker segment runs past its tile-part or the
    /// data.
    ///
    /// Or its length is below 2. The header, and with it the tile-part, ends
    /// there: the tile-part has no packet data. Where the header's segments
    /// run on by their lengths past the tile-part's length to SOD, that
    /// length is wrong instead ([`LengthMismatch`](Self::LengthMismatch)).
    SegmentOverrun {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A marker segment's length is wrong.
    ///
    /// What is done about it depends on the segment:
    ///
    /// | Where, and what is wrong | What happens |
    /// |---|---|
    /// | **Main header:** the length ends neither on a marker nor at the end of the data | The segment is taken to run to the next marker valid there. If there is none, the length is kept, and nothing after it is read. |
    /// | **Tile-part header:** the length ends on bytes that are not a marker | The next marker valid there is searched for. |
    /// | **SOT:** the length is not 10 | The tile-part is skipped, to the next SOT or EOC marker. |
    /// | **SIZ, COD, COC, QCD, QCC, RGN, POC:** there are bytes after the last field (for SIZ, a length over 38 + 3 * Csiz) | The extra bytes are ignored. |
    /// | **PPM:** together, the segments hold fewer bytes than the tile-parts call for (Nppm), or, in a whole codestream, more (T.800 A.7.4) | Each tile-part takes what there is of its headers. Bytes left over are ignored. The offset is that of the last segment, by Zppm. |
    /// | **COM** under 5, **TLM** under 6, or **PLM, PLT, PPT** under 4: shorter than the segment can be (Tables A.43, A.33, A.35, A.37, A.39) | What the segment holds is read. |
    /// | **CRG:** the length is not 2 + 4 * Csiz (Table A.42) | Its registration offsets are not read. |
    /// | **PRF, CPF:** there is no number: an odd count of bytes, no 16-bit word, or a last word of zero (T.800 A.5.3, T.814 A.6) | The segment is ignored. |
    /// | **SOP:** the length (Lsop) is not 4 (T.800 Table A.40) | Reported in strict mode only. Lenient mode reads the segment as its six bytes. |
    BadSegmentLength {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A marker segment holds a value the standard does not allow.
    ///
    /// In a tile-part header, the header ends at such a segment, and the tile-part
    /// then has no packet data. These cases are milder:
    ///
    /// **The segment is used, and the bad value ignored:**
    ///
    /// - A POC progression's bounds break T.800 Table A.32: a start resolution past
    ///   32, an end resolution past 33 or not past its start, an end component not
    ///   past its start, or no layer. It gives whatever packets its bounds cover.
    /// - A COD, COC, QCD or QCC sets a bit that T.800 A.1.3 marks "x", which must
    ///   be zero: one of the four high bits of a code-block exponent's byte (Table
    ///   A.18), or of the three low bits of a reversible step's (Table A.29).
    /// - A bit that T.814 A.1 marks "r" is set, which must be zero too. It reads as
    ///   clear:
    ///   - in the style of HT code-blocks in a COD or COC, any but the vertically
    ///     causal bit (Table A.3), or, with both kinds of code-block, the bypass
    ///     and termination bits (Table A.4);
    ///   - in CAP's Ccap15, bits 6 to 10, or bits 15 and 14 as 01 (Table A.2).
    ///
    /// **Nothing changes, since a decode does not need the value:**
    ///
    /// - SIZ's Rsiz sets bit 14, which promises a CAP marker segment, and there is
    ///   none (T.800 A.5.2, Table A.10); or it is a value that Table A.10 reserves.
    /// - A COM's registration (Rcom) is neither 0 nor 1 (Table A.44).
    /// - A CAP gives no part's capabilities (Pcap 0).
    /// - A PLT or PLM, or a tile-part's lengths in PLM, ends inside a packet length
    ///   (A.7.2, A.7.3). The packet lengths themselves are not checked against the
    ///   packets.
    /// - In a whole codestream, the TLM segments do not give each tile-part's tile
    ///   and length (Psot), in order (A.7.1). The offset is that of the first that
    ///   differs.
    ///
    /// **In strict mode only:**
    ///
    /// - An SOP's packet number (Nsop) is not its packet's, counted from 0 in its
    ///   tile, modulo 65,536 (T.800 A.8.1). Lenient mode reads past it.
    InvalidSegment {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A PPM or PPT marker segment ends partway through a packet header.
    ///
    /// The header is read across the segments all the same. T.800 A.7.4 and A.7.5
    /// have each segment end with a whole one. The segment may end:
    ///
    /// - inside a packet header;
    /// - between a packet header and its EPH marker, which B.10 keeps together;
    /// - for PPM, inside a tile-part's Nppm. A.7.4 lets only the packet headers
    ///   carry on into the next segment.
    ///
    /// A split packet header is found as a decode reads the packets. A split Nppm
    /// is found by the parse.
    PackedHeaderSplit {
        /// The marker code: PPM (0xFF60) or PPT (0xFF61).
        code: u16,
        /// Where the segment starts.
        offset: usize,
    },
    /// A marker or marker segment is somewhere the standard does not allow.
    ///
    /// Usually a segment is skipped. An SOT or EOC marker in a tile-part header
    /// ends the header, and the tile-part then has no packet data. These cases have
    /// rules of their own:
    ///
    /// | What is misplaced | What happens |
    /// |---|---|
    /// | CAP, PRF or CPF after a segment it should come before. The order is SIZ, CAP (T.800 A.5.2), PRF (A.5.3), CPF (T.814 A.6), then the rest. | It is read all the same. |
    /// | PRF, where Rsiz already names a profile (T.800 A.5.3) | Its number is not read. |
    /// | A second POC in one header (T.800 A.6.6). Other repeats are [`DuplicateSegment`](Self::DuplicateSegment). | It is skipped. |
    /// | A tile's first POC in a tile-part header other than its first tile-part's (A.6.6, B.12.3) | It is read all the same. |
    ///
    /// In strict mode only, found as a decode reads the packets:
    ///
    /// - a POC in a later tile-part's header than one that holds a packet of the
    ///   progression it describes, which B.12.3 has described first;
    /// - a PPT in a later tile-part's header than the packet whose header it holds
    ///   (A.7.5). Lenient mode reads the segment with no warning.
    MisplacedMarker {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A header repeats a marker segment that it may hold only once.
    ///
    /// | What is repeated | Which one counts |
    /// |---|---|
    /// | COD or QCD | The later one. |
    /// | COC, QCC or RGN for one component (T.800 A.6.2, A.6.5, A.6.3) | The later one, for that component. |
    /// | TLM, PLM, PLT, PPM or PPT with the same index (Ztlm, Zplm, Zplt, Zppm, Zppt; A.7) | Both, read in file order. An index tells apart at most 256 segments of a kind in a header. |
    /// | CRG in the main header (A.9.1) | The first one. |
    /// | PRF or CPF in the main header | The first one. |
    DuplicateSegment {
        /// The marker code.
        code: u16,
        /// Where the second one starts.
        offset: usize,
    },
    /// The codestream holds no tile-part, though T.800 A.4.2 requires one.
    ///
    /// Its EOC marker comes straight after its main header. Every tile is
    /// missing.
    NoTileParts,
    /// A codestream holds tile-parts, but none of this tile, though T.800
    /// B.11 has each tile hold at least one.
    ///
    /// It is found once the codestream is whole, at its EOC marker: a
    /// prefix, of which a longer one may hold the tile's tile-parts, is not
    /// warned of. The tile is missing, each of its samples at the middle of
    /// its component's range.
    MissingTile {
        /// The tile.
        tile: u32,
    },
    /// A tile's tile-parts are out of order, or one is missing or repeated.
    ///
    /// That is, a tile-part's index (TPsot) is not the number of its tile's
    /// tile-parts before it. An index of 255 is reported too: T.800 Table A.5
    /// allows up to 254.
    ///
    /// If the indices that the data holds are complete, from 0 up and each once,
    /// the packets are read in the order of the indices, as T.800 has the
    /// tile-parts appear. Otherwise they are read in the order of the file.
    ///
    /// Also reported, in a whole codestream: a count of tile-parts (TNsot) that is
    /// neither 0 nor the number the codestream holds (A.4.2). The count is not
    /// used.
    TilePartOrder {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A tile-part names a tile the image does not have, and is skipped.
    BadTileIndex {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A packet is damaged, so the rest of its tile may be missing.
    ///
    /// Its header has invalid values, it runs into a marker, or it runs past the
    /// end of a complete tile-part that another of the same tile follows.
    ///
    /// Reading stops for this tile. If SOP markers are on, and the packet headers
    /// are not in PPT, it can resume at the first SOP of a later tile-part. Even
    /// then, a precinct that lost an earlier packet cannot resume, because the
    /// state of its headers is unknown.
    ///
    /// # What is not reported here
    ///
    /// - A tile's last packet may be cut short by the end of its last tile-part.
    ///   T.800 B.11 allows that.
    /// - PPT headers that run out count as damage only when the codestream is
    ///   complete. Packed headers that end inside a PPM header always do.
    BadPacketHeader {
        /// The tile.
        tile: u32,
    },
    /// A tile-part's packet data holds bytes that no packet of its tile
    /// takes.
    ///
    /// A tile's tile-parts hold its packets (T.800 B.11): these bytes follow
    /// the last packet a tile-part holds, or fill a later tile-part whose
    /// packets' headers PPM or PPT does not hold. They are ignored. It is
    /// found as a decode reads the tile's packets, once the codestream is
    /// whole, and names the first such byte. A tile whose walk takes fewer
    /// progression volumes than its POC marker segments give
    /// ([`Warning::TooManyVolumes`]) is not looked at.
    TrailingPacketData {
        /// Where the first of them is.
        offset: usize,
    },
    /// An EPH marker the coding style promises is missing after a packet
    /// header.
    ///
    /// The packet is read on without it. Where the data, or the PPT headers
    /// of a codestream the data cuts short, end where the marker would be,
    /// that is truncation, not this.
    MissingEph {
        /// The tile.
        tile: u32,
    },
    /// A code-block's data holds a marker (0xFF followed by a byte above
    /// 0x8F).
    ///
    /// Data of Part 1's passes ends there. An HT code-block's segment is
    /// decoded whole, the marker read as data; each of its segments is
    /// looked at, whether or not its passes are decoded.
    MarkerInCodeBlock {
        /// The tile.
        tile: u32,
    },
    /// A code-block's packet headers give it more coding passes than its
    /// bit-planes allow.
    ///
    /// So it is where its zero bit-planes are as many as its Mb and
    /// region-of-interest shift together (T.800 B.10.5, Annex H) or more,
    /// which leaves it none. The passes past the last are not decoded.
    TooManyPasses {
        /// The tile.
        tile: u32,
    },
    /// Damage under a region of interest: a coefficient outside the region has a
    /// bit that only the region may use.
    ///
    /// That is a bit at or above 2^Mb, where the region-of-interest shift is
    /// larger than the subband's Mb. Mb is how many bit-planes a coefficient may
    /// have (T.800 E-2), so no conforming encoder writes one.
    ///
    /// The bit is discarded, as T.800 H.1 says (step 4). The coefficient keeps its
    /// Mb lowest bit-planes. If none of those were decoded, as here, it is zero.
    BackgroundPastMb {
        /// The tile.
        tile: u32,
    },
    /// A segmentation symbol decoded wrong, so a code-block's data is
    /// damaged.
    ///
    /// Its passes after that point are not decoded.
    BadSegmentationSymbol {
        /// The tile.
        tile: u32,
    },
    /// A code-block's codeword segment does not end as T.800 says it must.
    ///
    /// **In either mode:** a raw segment, from selective arithmetic coding bypass,
    /// ends with 0xFF, which D.6 forbids. This is reported for a segment that
    /// holds its last pass, as Table D.9 ends it: the refinement pass, or, with
    /// termination on every pass, its only one. Its passes are decoded as if the
    /// byte were absent, since a decoder supplies 0xFF bytes past a segment's end
    /// anyway (D.4.1).
    ///
    /// **In strict mode only:**
    ///
    /// - With predictable termination, an arithmetic segment does not end as
    ///   D.4.2's procedure ends it, or a raw one is not padded with D.6's
    ///   alternating bits. This is checked for a segment that holds its last pass,
    ///   as Tables D.8 and D.9 end it, or the code-block's last.
    /// - A packet gives a code-block bytes that end with 0xFF, which B.10.7
    ///   forbids. They are decoded as if it were absent.
    BadTermination {
        /// The tile.
        tile: u32,
    },
    /// An HT code-block's data is damaged, or breaks one of T.814's rules.
    ///
    /// **Damage that cannot be decoded.** T.814 gives such data no meaning, so the
    /// code-block's coefficients are all zero:
    ///
    /// - its cleanup segment is too short or too long, or gives an impossible
    ///   length for its MEL and VLC byte-streams;
    /// - its VLC or MagSgn bit-stream runs out;
    /// - the passes that hold its first bytes do not end with a cleanup pass;
    /// - a magnitude reaches past the 62 bit-planes a decoder holds, or has a bit
    ///   above its subband's Mb and region-of-interest shift, where 7.6 gives it no
    ///   place. (A magnitude that reaches into the block's zero bit-planes is not
    ///   damage: 7.6 allows it.)
    ///
    /// **Broken rules that leave the data readable.** It is decoded all the same:
    ///
    /// - a refinement segment of 2047 bytes or more, or that ends with 0xFF, or a
    ///   cleanup segment with 0xFF at byte Pcup-1 (7.1.1). HT sets that a later
    ///   one supersedes are checked for this too;
    /// - a byte after 0xFF, with its stuffed bit set, that the MagSgn or SigProp
    ///   bit-stream reads from (7.1.2, 7.1.5);
    /// - a refinement segment that holds bytes, in an HT set whose cleanup segment
    ///   holds none (B.3).
    ///
    /// **In strict mode only:**
    ///
    /// - a cleanup magnitude past the bound that the CAP marker segment declares
    ///   (the MAGBP set; A.3.7, 8.7.3);
    /// - a quad whose exponent bound is above both its predictor and every exponent
    ///   of its samples. 7.3.2 has it the largest of them, and 7.3.7 its residual
    ///   the least that holds them.
    BadHtCodeBlock {
        /// The tile.
        tile: u32,
    },
    /// A colour transform was not applied to a tile: its components do not
    /// match.
    ///
    /// The three components it joins differ in their separation on the
    /// reference grid (XRsiz or YRsiz), which T.800 G.2 and G.3 do not
    /// allow, or in wavelet, or the image has fewer than three.
    ColourTransformSkipped {
        /// The tile.
        tile: u32,
    },
    /// The three components a colour transform joins differ in bit depth.
    ///
    /// T.800 G.2 and G.3 do not allow that. The transform was applied to the
    /// tile all the same, as the encoder applied it.
    ColourTransformDepth {
        /// The tile.
        tile: u32,
    },
    /// A tile's POC marker segments give more progression volumes than
    /// [`Limits::max_progression_volumes`](crate::Limits::max_progression_volumes).
    ///
    /// The tile's packets are read through the volumes up to the limit; those
    /// only later volumes give are not.
    TooManyVolumes {
        /// The tile.
        tile: u32,
    },
    /// A tile's packets follow RPCL or PCRL over a component whose samples
    /// are not a power of two apart on either axis (XRsiz or YRsiz).
    ///
    /// T.800 B.12.1.3 and B.12.1.4 have both powers of two for each
    /// component of either order. The order is the coding style's where
    /// no POC gives the tile volumes, and otherwise a volume's over the
    /// components it covers. The packets are read in the order B.12's loops
    /// give all the same.
    ProgressionSampling {
        /// The tile.
        tile: u32,
    },
    /// A codestream has HT code-blocks but does not declare itself an HTJ2K
    /// one.
    ///
    /// A COD or COC marker segment gives HT code-blocks (T.814 A.4), but
    /// SIZ's Rsiz does not flag an HTJ2K codestream (bit 14), or no CAP
    /// marker segment gives Part 15's capabilities, though T.814 A.2 and A.3
    /// require both. The code-blocks are decoded as HT code-blocks all the
    /// same.
    HtNotDeclared,
    /// The codestream breaks a restriction of the profile it declares (T.800
    /// A.10, Table A.45).
    ///
    /// It declares Profile 0 or Profile 1 in SIZ's Rsiz. It is decoded all
    /// the same.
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
    /// An HTJ2K codestream breaks one of T.814 Annex A's restrictions. It is
    /// decoded all the same.
    ///
    /// A codestream counts as HTJ2K where SIZ's Rsiz declares it (bit 14), or
    /// where a COD or COC marker segment gives HT code-blocks.
    HtRestriction {
        /// The restriction broken: "RGN marker segment", whose shift
        /// (SPrgn) is at most 37 (A.5); or the set of T.814 clause 8 its
        /// CAP marker segment's Ccap15 says the codestream belongs to, and
        /// the coding style a tile-component takes, an RGN marker segment,
        /// a tile-part header or an HT code-block shows it does not (A.3):
        /// "HTONLY set" (bits 14 and 15 clear, and a tile-component whose
        /// SPcod or SPcoc has bit 6 clear, of no HT code-block),
        /// "HTDECLARED set" (bit 15 alone, and one of bit 7 set),
        /// "SINGLEHT set" (bit 13 clear, and an HT code-block whose packet
        /// headers give it passes past its first HT set, found as a decode
        /// reads them), "RGNFREE set" (bit 12 clear, and an RGN marker
        /// segment), "HOMOGENEOUS set" (bit 11 clear, and a COD, COC, RGN,
        /// QCD, QCC or POC marker segment in a tile-part header, or a PPT
        /// marker segment) or "HTREV set" (bit 5 clear, and one of HT
        /// code-blocks and the irreversible transform).
        restriction: &'static str,
    },
    /// A JP2 file lacks a box it must have (T.800 I.2.2 and I.5). It is read
    /// without it.
    ///
    /// | Missing box | When it is needed |
    /// |---|---|
    /// | File type, header, image header, colour specification | Always. |
    /// | Component mapping | With a palette box (I.5.3.4). Without it, the palette is ignored. |
    /// | Bits per component | Where there is an image header box, and the components differ in depth or sign (I.5.3.1). |
    /// | Channel definition | Where the image has more channels than its colour space has colours, for a space the decoder knows (I.5.3.6). |
    MissingBox {
        /// The box's type, such as `*b"ftyp"`.
        kind: [u8; 4],
    },
    /// A JP2 box is somewhere T.800 I.2.2 and I.5 do not allow it.
    ///
    /// **Read all the same:**
    ///
    /// - a file type box that does not follow the signature;
    /// - a header box after the codestream box, where there is none before it;
    /// - an image header box that is not the first in its header box;
    /// - a colour specification box that another box separates from those before it
    ///   (I.5.3 has them together).
    ///
    /// **Ignored:**
    ///
    /// - a second signature box, before the codestream box (I.5.1 allows one);
    /// - a second header box;
    /// - a second image header, bits per component, palette, component mapping,
    ///   channel definition or resolution box in one header box;
    /// - a second capture or display resolution box in one resolution box.
    MisplacedBox {
        /// The box's type.
        kind: [u8; 4],
        /// Where the box starts.
        offset: usize,
    },
    /// A JP2 box disagrees with the codestream, or holds something the standard
    /// does not allow.
    ///
    /// The image still decodes, with one exception: a component mapping that names
    /// a component or a palette column the file does not have. A decode to pixels
    /// then fails with [`Error::Invalid`].
    ///
    /// # Boxes that describe the samples
    ///
    /// The decoder uses what SIZ says of the size, the depth and the components.
    ///
    /// - **Image header** (I.5.3.1, Table I.5): its dimensions, component count or
    ///   bits per component (BPC) differ from SIZ's; it is not 22 bytes long; its
    ///   compression type is not 7; or its UnkC or IPR is past 1.
    /// - **Bits per component** (I.5.3.2): it gives other bits than SIZ, or not one
    ///   for each component; or the components are all alike, where there should be
    ///   no such box.
    ///
    /// # Palettes and component mappings
    ///
    /// - **Palette** (I.5.3.4): it holds bytes after its values, or a value with
    ///   bits set above its column's. The values are read from their columns' bits.
    /// - **Component mapping** (I.5.3.5):
    ///   - It uses a reserved type, above 1. It is treated as direct use (Table
    ///     I.14).
    ///   - It gives a palette column other than 0 for direct use.
    ///   - It ends partway through an entry, which is not read.
    ///   - It holds no entry. It is ignored, and its palette with it.
    ///   - It is in a header box that has no palette box. It is ignored.
    ///   - It names a missing component or palette column, as above.
    ///
    /// # Channel definitions
    ///
    /// They are read as given (I.5.3.6). Definitions of channels that do not exist
    /// are ignored. The box is reported where it:
    ///
    /// - names a missing channel, or leaves out a channel or a colour;
    /// - gives two channels the same type and association, neither of them
    ///   unspecified;
    /// - gives a colour two opacity channels, of either kind, its own or the whole
    ///   image's;
    /// - makes a channel of signed values opacity, premultiplied or not, which
    ///   Table I.16 has come only of unsigned components;
    /// - gives a type that Table I.16 reserves. T.814 Table D.4 defines type 3 for a
    ///   JPH file;
    /// - ties a channel to a colour that the colour space lacks, where the decoder
    ///   knows the space (Tables I.17 and I.18);
    /// - only restates the colours in their order, where the box "shall not exist";
    /// - holds no description, or bytes past them (Table I.19);
    /// - describes a colour channel in a JPH file without a colour specification
    ///   (T.814 D.2).
    ///
    /// # Colour specifications
    ///
    /// The decoder uses the first box whose method it knows. The colour
    /// specification box is the one named.
    ///
    /// - The first one gives sRGB, greyscale or sYCC, and a colour channel has
    ///   signed values, which none of them takes (Table I.10).
    /// - There are no channel definitions, and the first one gives a colour space,
    ///   known to the decoder, of more colours than the image has channels
    ///   (I.5.3.6).
    /// - The first box:
    ///   - has a method that neither T.800 nor, in a JPH file, T.814 defines (I.3.3;
    ///     T.814 Table D.1);
    ///   - gives an enumerated space other than sRGB, greyscale and sYCC (I.5.3.3);
    ///   - holds bytes after its enumerated space or its H.273 code points;
    ///   - in strict mode only, gives a restricted ICC profile (method 2) of a class
    ///     that Table I.9 does not allow, without the tags its class needs, or that
    ///     cannot be read.
    ///
    /// # File type
    ///
    /// The file is read as its brands say (I.5.2, T.814 D.3).
    ///
    /// - A JP2 brand does not list 'jp2\x20' as compatible, or lists 'jph\x20',
    ///   which goes only with a JPH brand.
    /// - A JPH brand does not list 'jph\x20'.
    /// - It lists 'J2P0', and the codestream's Rsiz is not Profile 0's (1). Or it
    ///   lists 'J2P1', and Rsiz is neither Profile 0's nor Profile 1's (2). Each
    ///   promises that the codestream keeps to that profile (Table A.45).
    /// - A JPH file's codestream is not HTJ2K: its Rsiz lacks bit 14 (T.814 D.5 and
    ///   A.2). The codestream box is the one named.
    ///
    /// # Structure
    ///
    /// - A box in the header box, or in its resolution box, gives a length of 0,
    ///   where the box around it gives another (I.4). It is read to the end of that
    ///   box.
    /// - A resolution box holds neither a capture nor a display resolution box
    ///   (I.5.3.7), or bytes that are not whole boxes (I.4), which are not read.
    /// - A capture or display resolution box holds other than its six fields, or a
    ///   numerator or denominator of 0 (Tables I.20 and I.21). It is read where it
    ///   holds them.
    /// - A header box after the codestream box cannot be read. It is ignored.
    ///
    /// **In strict mode only**, which reads past the codestream box:
    ///
    /// - The bytes after a whole codestream box are not whole boxes. Each byte of a
    ///   file should be in one, and the last should end the file (I.2.2). The first
    ///   bad one is named by its type, as far as the data holds it.
    /// - The image header's IPR says that the file holds an intellectual property
    ///   box at the top level, and it does not, or the other way round (I.5.3.1).
    ///   The image header box is the one named.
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
                "the marker segment 0x{code:04X} at byte {offset} has a wrong length"
            ),
            Warning::InvalidSegment { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} holds a value the standard does not allow"
            ),
            Warning::PackedHeaderSplit { code, offset } => write!(
                f,
                "the marker segment 0x{code:04X} at byte {offset} does not end with a completed packet header (T.800 A.7.4, A.7.5)"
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
            Warning::MissingTile { tile } => write!(
                f,
                "the codestream holds no tile-part of tile {tile} (T.800 B.11)"
            ),
            Warning::TilePartOrder { offset } => {
                write!(
                    f,
                    "the tile-part at byte {offset} is out of order or miscounts its tile's tile-parts"
                )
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
            Warning::TrailingPacketData { offset } => write!(
                f,
                "tile-part data that no packet takes at byte {offset} (T.800 B.11)"
            ),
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
            Warning::BackgroundPastMb { tile } => write!(
                f,
                "a background coefficient with a bit past Mb under a region-of-interest shift in tile {tile} (T.800 H.1)"
            ),
            Warning::BadSegmentationSymbol { tile } => {
                write!(f, "a wrong segmentation symbol in tile {tile}")
            }
            Warning::BadTermination { tile } => write!(
                f,
                "code-block data in tile {tile} that ends as T.800 forbids: with 0xFF (D.6, B.10.7), or otherwise than predictable termination ends it (D.4.2, D.6)"
            ),
            Warning::HtNotDeclared => {
                f.write_str("HT code-blocks that neither SIZ nor a CAP marker segment declares")
            }
            Warning::BadHtCodeBlock { tile } => {
                write!(f, "a damaged HT code-block in tile {tile}")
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
            Warning::ProgressionSampling { tile } => write!(
                f,
                "RPCL or PCRL over a component not sampled a power of two apart in tile {tile} (T.800 B.12.1.3, B.12.1.4)"
            ),
            Warning::ProfileRestriction {
                profile,
                restriction,
            } => write!(
                f,
                "the codestream breaks Profile {profile}'s restriction on {restriction} (T.800 Table A.45)"
            ),
            Warning::HtRestriction { restriction } => write!(
                f,
                "the HTJ2K codestream breaks the restriction on its {restriction} (T.814 Annex A)"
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
                "the JP2 box '{}' at byte {offset} is invalid or disagrees with the codestream",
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
    /// Decode every conforming codestream, and work around damage and
    /// truncation.
    ///
    /// A workaround is made where the data allows, and each is reported as a
    /// [`Warning`].
    #[default]
    Lenient,
    /// Fail with [`Error::Strict`] where lenient mode would report a
    /// warning.
    Strict,
}

/// The most distinct warnings a parse or decode records.
pub(crate) const MAX_WARNINGS: usize = 256;

/// The warnings [`Warnings`] tells apart by looking through those it has,
/// before it keeps a set of them: a parse or decode usually records one or
/// two, and a set costs an allocation and a hash for each.
const LISTED: usize = 16;

/// Collects warnings, failing at the first in strict mode. It records each
/// distinct warning once, in the order met, and no more than
/// [`MAX_WARNINGS`] of them.
#[derive(Debug)]
pub(crate) struct Warnings {
    mode: Mode,
    list: Few<Warning>,
    /// The warnings in `list`, once it holds [`LISTED`] or more; empty
    /// while it holds fewer.
    seen: HashSet<Warning>,
}

impl Warnings {
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            mode,
            list: Few::default(),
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
        let n = self.list.len();
        if n >= MAX_WARNINGS {
            return;
        }
        if n < LISTED {
            if !self.list.contains(&warning) {
                self.list.push(warning);
                if self.list.len() == LISTED {
                    self.seen.extend(self.list.iter().cloned());
                }
            }
        } else if self.seen.insert(warning.clone()) {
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

    /// The warnings recorded after the first `len`.
    pub(crate) fn since(&self, len: usize) -> &[Warning] {
        &self.list[len.min(self.list.len())..]
    }

    /// Drops the warnings recorded after the first `len`.
    pub(crate) fn truncate(&mut self, len: usize) {
        if len >= self.list.len() {
            return;
        }
        if len < LISTED {
            self.seen.clear();
        } else {
            for w in &self.list[len..] {
                self.seen.remove(w);
            }
        }
        self.list.truncate(len);
    }

    pub(crate) fn into_vec(self) -> Vec<Warning> {
        self.list.into_vec()
    }

    /// The warnings, the first held in place.
    pub(crate) fn into_few(self) -> Few<Warning> {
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

    proptest::proptest! {
        /// Whether it looks through its list or keeps a set, and across
        /// the change between them both ways, it records what a list kept
        /// without repeats does.
        #[test]
        fn warnings_are_those_of_a_list_without_repeats(
            ops in proptest::collection::vec((proptest::bool::weighted(0.85), 0usize..3 * LISTED), 0..300),
        ) {
            let mut w = Warnings::new(Mode::Lenient);
            let mut model: Vec<Warning> = Vec::new();
            for (push, n) in ops {
                if push {
                    let x = Warning::BadTileIndex { offset: n };
                    w.push(x.clone()).unwrap();
                    if model.len() < MAX_WARNINGS && !model.contains(&x) {
                        model.push(x);
                    }
                } else {
                    w.truncate(n);
                    model.truncate(n);
                }
                proptest::prop_assert_eq!(w.since(0), &*model);
            }
        }
    }

    #[test]
    fn an_invalid_error_names_a_byte_only_where_it_has_one() {
        let at = |offset| {
            Error::Invalid {
                what: "JP2 file without a codestream box",
                offset,
            }
            .to_string()
        };
        assert_eq!(at(0), "invalid JP2 file without a codestream box");
        assert_eq!(
            at(85),
            "invalid JP2 file without a codestream box at byte 85"
        );
    }

    #[test]
    fn strict_mode_fails_at_the_first_warning() {
        let mut w = Warnings::new(Mode::Strict);
        let a = Warning::Truncated;
        assert_eq!(w.push(a.clone()), Err(Error::Strict(a)));
        assert_eq!(w.len(), 0);
    }
}
