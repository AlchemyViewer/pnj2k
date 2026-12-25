//! What the crate's calls can fail with, and what a parse or decode can
//! work around.

use std::collections::{HashSet, TryReserveError};
use std::fmt;

use crate::few::Few;

/// Why a call failed: a parse, decode, encode or resize.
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
    /// The image exceeds [`Limits`](crate::Limits), or an encode what its
    /// image allows it.
    ///
    /// An encode has no [`Limits`](crate::Limits): what its parameters ask
    /// of memory and of work is held to so much for each of the image's
    /// samples, as [`Encoder::encode`](crate::Encoder::encode) lists.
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
        /// The value the codestream, or the encode, asks for.
        value: u64,
        /// The limit.
        limit: u64,
    },
    /// The request cannot be met.
    ///
    /// It is a decode's, which does not fit the codestream or the buffer
    /// handed in, or a transcode's of a prefix that holds no quality layer
    /// whole.
    #[error("invalid request: {0}")]
    InvalidRequest(&'static str),
    /// What was handed in to encode or resize does not make an image.
    ///
    /// It has no samples or too many, a buffer or a stride too short for its
    /// rows, components that do not fit it, or a sample outside its
    /// precision. The message says which.
    #[error("invalid image: {0}")]
    InvalidImage(String),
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
    /// The [`Executor`](crate::decode::Executor) returned without having run
    /// every job it was given to its end.
    #[error("the executor did not run every job it was given")]
    ExecutorStopped,
    /// A check inside the crate failed: a bug in it, and not the caller's.
    ///
    /// Please report it, with the file and what was asked of it.
    #[error("a bug in pnj2k: {0}")]
    Internal(&'static str),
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
    /// A tile-part's length (Psot) does not end on an SOT or EOC marker.
    ///
    /// Or it is zero on a tile-part other than the last, or it ends on one
    /// of those markers past another in the tile-part's packet data, which
    /// can hold neither (it spans the tile-parts after it), or inside the
    /// tile-part's header, whose segments run on by their lengths to SOD
    /// past it. The tile-part runs to the next SOT or EOC marker found by
    /// searching forward.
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
    /// - It is below the least its segment can have: a COM of less than 5,
    ///   a TLM of less than 6, a PLM, a PLT or a PPT of less than 4 (Tables
    ///   A.43, A.33, A.35, A.37 and A.39). What the segment does hold is
    ///   read.
    /// - A CRG marker segment's length is not 2 + 4 * Csiz (Table A.42). Its
    ///   registration offsets are left unread.
    /// - A PRF or CPF marker segment holds no number: an odd count of
    ///   bytes, no 16-bit word, or a last word of zero (T.800 A.5.3, T.814
    ///   A.6). It says nothing.
    /// - In strict mode alone, an SOP marker segment's length (Lsop) is
    ///   not 4 (T.800 Table A.40). Lenient mode reads it as its six bytes.
    BadSegmentLength {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A marker segment holds a value the standard does not allow.
    ///
    /// A tile-part header ends at such a segment, and with it the
    /// tile-part: the tile-part has no packet data. Or a POC marker
    /// segment, in a main or tile-part header, holds a progression whose
    /// bounds T.800 Table A.32 does not
    /// allow: a start resolution past 32, an end resolution past 33 or not
    /// past its start, an end component not past its start, or no layer. It
    /// gives the packets its bounds cover, if any. Or SIZ's Rsiz sets bit
    /// 14, which says the main header holds a CAP marker segment (T.800
    /// A.5.2, Table A.10), and it holds none; nothing else changes. Or a
    /// COD, COC, QCD or QCC marker segment, in a main or tile-part header,
    /// sets a bit T.800 A.1.3 marks "x", assigned to no field, which a
    /// codestream holds at zero: one of the four high bits of a code-block
    /// exponent's byte (Table A.18) or of the three low bits of a
    /// reversible step's (Table A.29). The bit is ignored, as A.1.3 has a
    /// decoder do, and nothing else changes. So is a bit T.814 A.1 marks
    /// "r", which a codestream holds at zero: in a COD or COC marker
    /// segment's code-block style of HT code-blocks, any but the
    /// vertically causal bit (Table A.3), or under both kinds the bypass
    /// and termination bits (Table A.4), each read as clear; or in a CAP
    /// marker segment's Ccap15, bits 6 to 10, or bits 15 and 14 as 01
    /// (Table A.2).
    ///
    /// Or one of the segments a decoder does not read holds a value T.800
    /// does not allow, and nothing changes: SIZ's Rsiz a value Table A.10
    /// reserves; a COM marker segment's registration (Rcom) other than 0
    /// and 1 (Table A.44); a CAP marker segment that gives no part's
    /// capabilities (Pcap 0); a PLT or PLM marker segment, or a
    /// tile-part's series of lengths in PLM, that ends inside a packet
    /// length (A.7.2, A.7.3); or, in a codestream whole, TLM marker
    /// segments that do not give each tile-part the codestream holds its
    /// tile and length (Psot), in order (A.7.1), the first that differs
    /// named. The packet lengths PLT and PLM give are not held to the
    /// packets.
    ///
    /// In strict mode alone, also an SOP marker segment whose packet number
    /// (Nsop) is not its packet's, counted from 0 in its tile modulo 65,536
    /// (T.800 A.8.1). Lenient mode reads past it.
    InvalidSegment {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A PPM or PPT marker segment does not end with a completed packet
    /// header, as T.800 A.7.4 and A.7.5 have each one do.
    ///
    /// It ends inside a packet header, or between one and its EPH marker,
    /// which B.10 keeps together with its header; or, a PPM segment, inside
    /// a tile-part's Nppm, of which A.7.4 lets the next segment carry on
    /// only the packet headers. The header or Nppm is read across the
    /// segment's end all the same. A packet header's is found as the
    /// packets are read, so in those a decode reads; an Nppm's as the
    /// codestream is parsed.
    PackedHeaderSplit {
        /// The marker code: PPM (0xFF60) or PPT (0xFF61).
        code: u16,
        /// Where the segment starts.
        offset: usize,
    },
    /// A marker or marker segment appears where the standard does not allow
    /// it.
    ///
    /// A segment is skipped; an SOT or EOC marker in a tile-part header ends
    /// the header, and the tile-part has no packet data.
    ///
    /// Also, in strict mode alone, a PPT marker segment in the header of a
    /// tile-part after one whose data holds a packet whose header it holds,
    /// which T.800 A.7.5 puts in that tile-part's header or an earlier one.
    /// It is found as the packets are read, so in those a decode reads, and
    /// lenient mode reads the segment with no warning.
    ///
    /// Also a PRF marker segment in a codestream whose Rsiz names a
    /// profile itself, which T.800 A.5.3 allows none: its number is left
    /// unread. And a CAP, PRF or CPF marker segment after a main header
    /// segment it should come before: CAP straight after SIZ (T.800 A.5.2),
    /// then PRF (A.5.3), then CPF (T.814 A.6), before any other segment
    /// Part 1 defines. It is read all the same.
    ///
    /// And a second POC marker segment in one header, which T.800 A.6.6
    /// allows one: it is skipped. Other repeats are
    /// [`DuplicateSegment`](Self::DuplicateSegment). And a tile's first
    /// POC marker segment in a tile-part header other than its first
    /// tile-part's (TPsot above 0), where A.6.6 and B.12.3 put it: it is
    /// read all the same. In strict mode alone, also a POC marker segment
    /// in a later tile-part's header than one that holds a packet of the
    /// progression it describes, which B.12.3 has described before them,
    /// found as a decode reads the packets.
    MisplacedMarker {
        /// The marker code.
        code: u16,
        /// Where the marker starts.
        offset: usize,
    },
    /// A header repeats COD or QCD.
    ///
    /// T.800 allows only one of each per header; the later segment takes
    /// precedence.
    ///
    /// Also a COC, QCC or RGN marker segment that names a component one
    /// before it in the same header names, of which T.800 A.6.2, A.6.5 and
    /// A.6.3 allow one per component: as for COD and QCD, the later
    /// segment's values take precedence for that component.
    ///
    /// Also reports repeated TLM, PLM, PLT, PPM or PPT indices. Ztlm, Zplm,
    /// Zplt, Zppm and Zppt distinguish at most 256 segments of each kind per
    /// header. Segments sharing an index are read in file order. See T.800
    /// A.7.
    ///
    /// And a main header's second CRG, of which T.800 A.9.1 allows one: the
    /// first one's registration offsets stand. Likewise its second PRF or
    /// CPF: the first one's number stands.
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
    /// A tile-part's index (TPsot) is not the number of its tile's tile-parts
    /// before it.
    ///
    /// The tile-parts are out of order, or one is missing or repeated; or
    /// the index is 255, past the 254 T.800 Table A.5 allows. Where the
    /// indices of the tile's tile-parts the data holds are 0 to one less
    /// than their number, each once, the tile's packet data is read in the
    /// order of those indices, as T.800 has the tile-parts appear;
    /// otherwise in the order the codestream holds it. Or, in a
    /// codestream whole, its count of its tile's tile-parts (TNsot) is
    /// neither 0 nor how many the codestream holds (T.800 A.4.2); the count
    /// is not used.
    TilePartOrder {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A tile-part names a tile the image does not have, and is skipped.
    BadTileIndex {
        /// Where the tile-part's SOT marker starts.
        offset: usize,
    },
    /// A packet has invalid header values, encounters a marker, or extends
    /// past a complete tile-part that a later tile-part of its tile
    /// follows.
    ///
    /// The tile's last packet may be cut short by the end of its last
    /// tile-part, as its length gives it: T.800 B.11 allows that, and it is
    /// not this. A PPM header is damaged if packed headers end inside it. PPT
    /// exhaustion is damage only when the codestream is complete.
    ///
    /// Reading stops for this tile unless SOP markers are enabled and
    /// headers are outside PPT. In that case, reading can resume at the
    /// first SOP in a later tile-part. Precincts with missing earlier
    /// packets cannot resume because their header state is unknown.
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
    /// A code-block under a region-of-interest shift larger than its
    /// sub-band's Mb gives a coefficient of the background a bit at or
    /// above 2^Mb.
    ///
    /// Mb is the coefficients' width (T.800 E-2), so no conforming encoder
    /// writes such a bit. T.800 H.1 discards it (step 4): a background
    /// coefficient keeps its Mb lowest bit-planes, and is zero where it
    /// has no bit decoded among them, as it is here.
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
    /// A code-block's codeword segment does not end as T.800 has it end.
    ///
    /// A raw segment of selective arithmetic coding bypass ends with 0xFF,
    /// which D.6 forbids: one that holds its last pass as Table D.9 ends
    /// it, the refinement pass, or under termination on every pass its
    /// one. Its passes are decoded as they would be without that byte,
    /// for which the 0xFF bytes a decoder supplies past a segment's end
    /// (D.4.1) stand in.
    ///
    /// Or, which a strict decode alone looks for, a segment of a code-block
    /// under predictable termination ends otherwise than D.4.2's procedure
    /// ends an arithmetic one, or D.6's padding of alternating bits a raw
    /// one: one that holds its last pass as Tables D.8 and D.9 end it, or
    /// the code-block's last; or a packet gives a code-block bytes that
    /// end with 0xFF, which B.10.7 says they must not, decoded as without
    /// it.
    BadTermination {
        /// The tile.
        tile: u32,
    },
    /// An HT code-block's data is not as T.814 clause 7 has it.
    ///
    /// Its cleanup segment is too short or too long, or gives an impossible
    /// length for its MEL and VLC byte-streams; its VLC or MagSgn
    /// bit-stream runs out; or the passes that hold its first bytes do not
    /// end with a cleanup pass. T.814 gives such data no meaning, and the
    /// code-block's coefficients are all zero. So are they where a
    /// magnitude reaches past the 62 bit-planes a decoder holds of a
    /// code-block, or has a bit above its sub-band's Mb and
    /// region-of-interest shift, which 7.6 gives no place. One that
    /// reaches into its zero bit-planes is no damage: T.814 7.6 gives
    /// those planes an HT set's magnitude bits.
    ///
    /// Or it breaks a rule of T.814 that leaves it decodable, and is
    /// decoded all the same: a refinement segment of 2047 bytes or more,
    /// or that ends with 0xFF, or a cleanup segment with 0xFF at byte
    /// Pcup-1 (7.1.1); a byte after one of 0xFF, with its stuffed bit set,
    /// that the MagSgn or SigProp bit-stream reads bits from (7.1.2,
    /// 7.1.5); or a refinement segment that holds bytes in an HT set whose
    /// cleanup segment holds none (B.3). An HT set that the one decoded
    /// supersedes is held to 7.1.1's rules too. A strict decode looks
    /// further, where a lenient one does not: at a cleanup magnitude past
    /// the bound of the MAGBP set the codestream's CAP marker segment
    /// declares (A.3.7, 8.7.3); and at a quad whose
    /// exponent bound lies above its predictor and above every exponent of
    /// its samples, where 7.3.2 has it the largest and 7.3.7 its residual
    /// the least that holds them.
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
    /// The codestream breaks a restriction T.814 Annex A places on an HTJ2K
    /// codestream.
    ///
    /// It is one: SIZ's Rsiz declares it (bit 14), or a COD or COC marker
    /// segment gives HT code-blocks. It is decoded all the same.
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
    /// A box a JP2 file must hold is missing (T.800 I.2.2 and I.5).
    ///
    /// It is the file type box, the header box, or the header box's image
    /// header or colour specification box, or its component mapping box
    /// where it holds a palette box (I.5.3.4), whose palette is then
    /// ignored, or its bits per component box where it holds an image
    /// header box and the codestream's components differ in depth or sign
    /// (I.5.3.1), or its channel definition box where the image has
    /// channels past the colours of a colour space the decoder knows
    /// (I.5.3.6). The file is read without it.
    MissingBox {
        /// The box's type, such as `*b"ftyp"`.
        kind: [u8; 4],
    },
    /// A JP2 box lies where T.800 I.2.2 and I.5 do not allow it.
    ///
    /// A file type box that does not follow the signature is read; so is a
    /// header box after the codestream box, where none comes before it, an
    /// image header box that is not the first in its header box, and a
    /// colour specification box that another box parts from the colour
    /// specification boxes before it (I.5.3 has them contiguous). A second
    /// signature box, before the codestream box, is passed over (I.5.1
    /// allows one). A second
    /// header box, or a second image header, bits per component, palette,
    /// component mapping, channel definition or resolution box in one header
    /// box, or a second capture or display resolution box in one resolution
    /// box, is ignored.
    MisplacedBox {
        /// The box's type.
        kind: [u8; 4],
        /// Where the box starts.
        offset: usize,
    },
    /// A JP2 box disagrees with the codestream or has invalid channel metadata.
    ///
    /// - Image header dimensions, component count or bits per component
    ///   (BPC) differ from SIZ, or the box is not 22 bytes long, or its
    ///   compression type is not 7 or its UnkC or IPR is past 1. The
    ///   decoder uses SIZ. See T.800 I.5.3.1 and Table I.5.
    /// - The bits per component box gives other bits than SIZ, or not one
    ///   for each component, or lies in the header of components all
    ///   alike, where I.5.3.2 has it not found. The decoder uses SIZ.
    /// - The component mapping uses a reserved type above 1, which the
    ///   decoder treats as direct use (Table I.14), or a palette column
    ///   other than 0 for direct use, or ends with a part of an entry,
    ///   which is not read, or holds no entry, which makes no channel and
    ///   is ignored with its palette (I.5.3.5).
    /// - A component mapping box lies in a header box without a palette
    ///   box, which I.5.3.5 does not allow. The decoder ignores it.
    /// - The mapping names a missing component or palette column. Pixel
    ///   decoding returns [`Error::Invalid`] when applying that mapping.
    /// - Channel definitions name a missing channel, omit a channel or
    ///   colour, assign the same type and association to distinct
    ///   channels without an unspecified field, or give a colour two
    ///   opacity channels, of either kind, its own or the whole image's;
    ///   give a type Table I.16 reserves (of which T.814 Table D.4 gives a
    ///   JPH file 3), or associate a channel with a colour the colour
    ///   space lacks, where the decoder knows it (Tables I.17 and I.18);
    ///   only restate the colours in their order, where the box "shall not
    ///   exist"; hold no description, or bytes past them (Table I.19); or,
    ///   in a JPH file without a colour specification, describe a colour
    ///   channel (T.814 D.2). See I.5.3.6.
    /// - The first colour specification gives sRGB, greyscale or sYCC, and
    ///   a colour channel carries signed values, which none of them takes
    ///   (Table I.10). The colour specification box is named.
    /// - With no channel definitions, the first colour specification gives
    ///   a colour space the decoder knows of more colours than the image
    ///   has channels, which leaves a colour without one (I.5.3.6). The
    ///   colour specification box is named.
    /// - The first colour specification box is of a method neither T.800
    ///   nor, in a JPH file, T.814 defines (I.3.3; T.814 Table D.1), of an
    ///   enumerated space other than sRGB, greyscale and sYCC (I.5.3.3),
    ///   or holds bytes after its enumerated space or its H.273 code
    ///   points; or, read in strict mode alone, gives a restricted ICC
    ///   profile (method 2) of a class Table I.9 does not allow, without
    ///   the tags its class needs, or that cannot be read. The decoder
    ///   reads the first box of a method it knows.
    /// - The channel definitions make a channel of signed values opacity or
    ///   premultiplied opacity, which Table I.16 has come of unsigned
    ///   components alone.
    /// - A JP2 header box after the codestream box cannot be read. The
    ///   decoder ignores it.
    /// - The file type box of a JP2 brand lists no 'jp2\x20' among the
    ///   brands it is compatible with, or lists 'jph\x20', which goes only
    ///   with a JPH brand; or of a JPH brand lists no 'jph\x20' (T.800
    ///   I.5.2, T.814 D.3). The file is read as its brands say.
    /// - The file type box lists 'J2P0' and the codestream's Rsiz is not
    ///   Profile 0's (1), or 'J2P1' and it is neither Profile 0's nor
    ///   Profile 1's (2): either says the codestream keeps to the profile
    ///   (T.800 I.5.2, Table A.45).
    /// - The palette box holds bytes after its values, or a value with bits
    ///   set above its column's, which I.5.3.4 has padded with zeros. The
    ///   values are read from their columns' bits.
    /// - A JPH file's codestream is not an HTJ2K one: its Rsiz lacks bit
    ///   14 (T.814 D.5 and A.2). The codestream box is named, and the
    ///   codestream decoded.
    /// - A box in the header box, or in its resolution box, gives a length
    ///   of 0 where the box around it gives another (I.4); it is read to
    ///   that box's end. A resolution box holds neither a capture nor a
    ///   display resolution box (I.5.3.7), or bytes that are not whole
    ///   boxes (I.4), which are not read; a capture or display resolution
    ///   box holds other than its six fields, or a numerator or denominator
    ///   of 0 (Tables I.20 and I.21), and is read where it holds them.
    /// - In strict mode alone, which reads past the codestream box: bytes
    ///   after a whole codestream box are not whole boxes, each byte of a
    ///   file being in one and its last box ending it (I.2.2), the first
    ///   named by its type as far as the data holds it; or the image
    ///   header's IPR says the file holds an intellectual property box at
    ///   the top level where it holds none, or none where it holds one
    ///   (I.5.3.1), the image header box named.
    ///
    /// Definitions are read as supplied. Definitions for missing channels
    /// are ignored.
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

/// Makes [`WarningKind`] of the variants of [`Warning`], which the match
/// holds to be every one.
macro_rules! kinds {
    ($($kind:ident,)*) => {
        /// Which [`Warning`] a warning is, whatever place it names.
        ///
        /// [`Warning::kind`] gives it.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum WarningKind {
            $(
                #[doc = concat!("[`Warning::", stringify!($kind), "`].")]
                $kind,
            )*
        }

        impl WarningKind {
            /// Every kind.
            // Each at the place its number gives.
            pub const ALL: &'static [Self] = &[$(Self::$kind,)*];

            /// The kind's name, that of its [`Warning`]: `"Truncated"`.
            ///
            /// It stays as it is from release to release, for a log to be
            /// searched by and for bindings to other languages to hand on.
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$kind => stringify!($kind),)*
                }
            }
        }

        impl Warning {
            /// Which warning it is, without the place it names.
            ///
            /// # Examples
            ///
            /// ```
            /// use pnj2k::{Warning, WarningKind};
            ///
            /// let warning = Warning::MissingTile { tile: 3 };
            /// assert_eq!(warning.kind(), WarningKind::MissingTile);
            /// assert_eq!(warning.kind().name(), "MissingTile");
            /// assert_eq!((warning.tile(), warning.offset()), (Some(3), None));
            /// ```
            #[must_use]
            pub const fn kind(&self) -> WarningKind {
                match self {
                    $(Self::$kind { .. } => WarningKind::$kind,)*
                }
            }
        }
    };
}

kinds! {
    Truncated,
    TrailingData,
    LengthPastEnd,
    LengthMismatch,
    UnknownMarker,
    SegmentOverrun,
    BadSegmentLength,
    InvalidSegment,
    PackedHeaderSplit,
    MisplacedMarker,
    DuplicateSegment,
    NoTileParts,
    MissingTile,
    TilePartOrder,
    BadTileIndex,
    BadPacketHeader,
    TrailingPacketData,
    MissingEph,
    MarkerInCodeBlock,
    TooManyPasses,
    BackgroundPastMb,
    BadSegmentationSymbol,
    BadTermination,
    BadHtCodeBlock,
    ColourTransformSkipped,
    ColourTransformDepth,
    TooManyVolumes,
    ProgressionSampling,
    HtNotDeclared,
    ProfileRestriction,
    HtRestriction,
    MissingBox,
    MisplacedBox,
    InvalidBox,
}

/// The place a [`Warning`] names, as far as it names one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    offset: Option<usize>,
    tile: Option<u32>,
    marker: Option<u16>,
    box_type: Option<[u8; 4]>,
}

impl Warning {
    /// The place the warning names. No variant is left to a wildcard, so
    /// that one added says here what it names.
    fn place(&self) -> Place {
        let nowhere = Place::default();
        match *self {
            Self::Truncated
            | Self::NoTileParts
            | Self::HtNotDeclared
            | Self::ProfileRestriction { .. }
            | Self::HtRestriction { .. } => nowhere,
            Self::TrailingData { offset }
            | Self::LengthPastEnd { offset }
            | Self::LengthMismatch { offset }
            | Self::TilePartOrder { offset }
            | Self::BadTileIndex { offset }
            | Self::TrailingPacketData { offset } => Place {
                offset: Some(offset),
                ..nowhere
            },
            Self::UnknownMarker { code, offset, .. }
            | Self::SegmentOverrun { code, offset }
            | Self::BadSegmentLength { code, offset }
            | Self::InvalidSegment { code, offset }
            | Self::PackedHeaderSplit { code, offset }
            | Self::MisplacedMarker { code, offset }
            | Self::DuplicateSegment { code, offset } => Place {
                offset: Some(offset),
                marker: Some(code),
                ..nowhere
            },
            Self::MissingTile { tile }
            | Self::BadPacketHeader { tile }
            | Self::MissingEph { tile }
            | Self::MarkerInCodeBlock { tile }
            | Self::TooManyPasses { tile }
            | Self::BackgroundPastMb { tile }
            | Self::BadSegmentationSymbol { tile }
            | Self::BadTermination { tile }
            | Self::BadHtCodeBlock { tile }
            | Self::ColourTransformSkipped { tile }
            | Self::ColourTransformDepth { tile }
            | Self::TooManyVolumes { tile }
            | Self::ProgressionSampling { tile } => Place {
                tile: Some(tile),
                ..nowhere
            },
            Self::MissingBox { kind } => Place {
                box_type: Some(kind),
                ..nowhere
            },
            Self::MisplacedBox { kind, offset } | Self::InvalidBox { kind, offset } => Place {
                offset: Some(offset),
                box_type: Some(kind),
                ..nowhere
            },
        }
    }

    /// Where in the data it is, in bytes from the data's start.
    ///
    /// `None` for a warning that names no offset.
    #[must_use]
    pub fn offset(&self) -> Option<usize> {
        self.place().offset
    }

    /// The tile it is of.
    ///
    /// `None` for a warning that names no tile.
    #[must_use]
    pub fn tile(&self) -> Option<u32> {
        self.place().tile
    }

    /// The code of the marker it is of, as `0xFF52` for COD.
    ///
    /// `None` for a warning that names no marker.
    #[must_use]
    pub fn marker(&self) -> Option<u16> {
        self.place().marker
    }

    /// The type of the JP2 box it is of, as `*b"ihdr"`.
    ///
    /// `None` for a warning that names no box.
    #[must_use]
    pub fn box_type(&self) -> Option<[u8; 4]> {
        self.place().box_type
    }
}

/// The kinds of warning a parse or decode met, a bit for each: those of the
/// warnings dropped past [`MAX_WARNINGS`] among them, so that what is
/// decided from what was met is decided from these, never from the list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Kinds(u64);

const _: () = assert!(WarningKind::ALL.len() < 64, "a bit for each kind");

impl Kinds {
    fn insert(&mut self, kind: WarningKind) {
        self.0 |= 1 << kind as u32;
    }

    pub(crate) fn contains(self, kind: WarningKind) -> bool {
        self.0 & 1 << kind as u32 != 0
    }

    pub(crate) fn iter(self) -> impl Iterator<Item = WarningKind> {
        let mut left = self.0;
        std::iter::from_fn(move || {
            let kind = *WarningKind::ALL.get(left.trailing_zeros() as usize)?;
            left &= left - 1;
            Some(kind)
        })
    }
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
/// [`MAX_WARNINGS`] of them; and the kinds of them all.
#[derive(Debug)]
pub(crate) struct Warnings {
    mode: Mode,
    list: Few<Warning>,
    /// The warnings in `list`, once it holds [`LISTED`] or more; empty
    /// while it holds fewer.
    seen: HashSet<Warning>,
    /// The kinds met, of the warnings `list` had no room for too.
    kinds: Kinds,
}

/// Where [`Warnings`] stood at some time, to take them back to.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Mark {
    len: usize,
    kinds: Kinds,
}

impl Warnings {
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            mode,
            list: Few::default(),
            seen: HashSet::new(),
            kinds: Kinds::default(),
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
        self.kinds.insert(warning.kind());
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

    /// The kinds of warning met so far, of those dropped too.
    pub(crate) fn kinds(&self) -> Kinds {
        self.kinds
    }

    /// Where the warnings stand, for [`truncate`](Self::truncate) to take
    /// them back to.
    pub(crate) fn mark(&self) -> Mark {
        Mark {
            len: self.list.len(),
            kinds: self.kinds,
        }
    }

    /// The warnings recorded after the first `len`.
    pub(crate) fn since(&self, len: usize) -> &[Warning] {
        &self.list[len.min(self.list.len())..]
    }

    /// Drops the warnings met since `mark`, and their kinds.
    pub(crate) fn truncate(&mut self, mark: Mark) {
        let len = mark.len;
        self.kinds = mark.kinds;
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
        let mark = w.mark();
        w.push(b.clone()).unwrap();
        assert_eq!(w.len(), 2);
        w.truncate(mark);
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
        let mut mark = w.mark();
        for x in &many {
            if w.len() < MAX_WARNINGS {
                mark = w.mark();
            }
            w.push(x.clone()).unwrap();
        }
        assert_eq!(w.len(), MAX_WARNINGS);
        // Dropping some makes room for others again.
        w.truncate(mark);
        w.push(many[MAX_WARNINGS + 5].clone()).unwrap();
        let list = w.into_vec();
        assert_eq!(list[..MAX_WARNINGS - 1], many[..MAX_WARNINGS - 1]);
        assert_eq!(list[MAX_WARNINGS - 1], many[MAX_WARNINGS + 5]);
    }

    /// The kinds met are known past the cap, and go with the warnings
    /// dropped, from a list that is full too.
    #[test]
    fn the_kinds_met_are_known_past_the_cap() {
        let mut w = Warnings::new(Mode::Lenient);
        assert_eq!(w.kinds().iter().next(), None);
        for offset in 0..MAX_WARNINGS {
            w.push(Warning::BadTileIndex { offset }).unwrap();
        }
        let full = w.mark();
        w.push(Warning::HtNotDeclared).unwrap();
        w.push(Warning::Truncated).unwrap();
        assert_eq!(w.len(), MAX_WARNINGS);
        assert!(w.kinds().contains(WarningKind::HtNotDeclared));
        assert!(!w.kinds().contains(WarningKind::MissingTile));
        let kinds: Vec<WarningKind> = w.kinds().iter().collect();
        assert_eq!(
            kinds,
            [
                WarningKind::Truncated,
                WarningKind::BadTileIndex,
                WarningKind::HtNotDeclared
            ]
        );
        w.truncate(full);
        assert_eq!(
            w.kinds().iter().collect::<Vec<_>>(),
            [WarningKind::BadTileIndex]
        );
        assert_eq!(w.len(), MAX_WARNINGS);
        w.truncate(Mark::default());
        assert_eq!(w.kinds(), Kinds::default());
        assert_eq!(w.into_vec(), []);
    }

    proptest::proptest! {
        /// Whether it looks through its list or keeps a set, and across
        /// the change between them both ways, it records what a list kept
        /// without repeats does, and the kinds that list holds.
        #[test]
        fn warnings_are_those_of_a_list_without_repeats(
            ops in proptest::collection::vec((proptest::bool::weighted(0.85), 0usize..3 * LISTED), 0..300),
        ) {
            let mut w = Warnings::new(Mode::Lenient);
            let mut model: Vec<Warning> = Vec::new();
            // Where it stood at each length of the list.
            let mut marks = vec![w.mark()];
            for (push, n) in ops {
                if push {
                    let x = if n % 8 == 0 {
                        Warning::TilePartOrder { offset: n }
                    } else {
                        Warning::BadTileIndex { offset: n }
                    };
                    w.push(x.clone()).unwrap();
                    if model.len() < MAX_WARNINGS && !model.contains(&x) {
                        model.push(x);
                        marks.push(w.mark());
                    }
                } else {
                    let n = n.min(model.len());
                    w.truncate(marks[n]);
                    model.truncate(n);
                    marks.truncate(n + 1);
                }
                proptest::prop_assert_eq!(w.since(0), &*model);
                let mut kinds = Kinds::default();
                for w in &model {
                    kinds.insert(w.kind());
                }
                proptest::prop_assert_eq!(w.kinds(), kinds);
            }
        }
    }

    /// The kinds' names, which the JavaScript API hands on as they are:
    /// a variant renamed or taken away fails here, and one added is added
    /// here.
    #[test]
    fn the_kinds_keep_their_names() {
        let names: Vec<&str> = WarningKind::ALL.iter().map(|k| k.name()).collect();
        assert_eq!(
            names,
            [
                "Truncated",
                "TrailingData",
                "LengthPastEnd",
                "LengthMismatch",
                "UnknownMarker",
                "SegmentOverrun",
                "BadSegmentLength",
                "InvalidSegment",
                "PackedHeaderSplit",
                "MisplacedMarker",
                "DuplicateSegment",
                "NoTileParts",
                "MissingTile",
                "TilePartOrder",
                "BadTileIndex",
                "BadPacketHeader",
                "TrailingPacketData",
                "MissingEph",
                "MarkerInCodeBlock",
                "TooManyPasses",
                "BackgroundPastMb",
                "BadSegmentationSymbol",
                "BadTermination",
                "BadHtCodeBlock",
                "ColourTransformSkipped",
                "ColourTransformDepth",
                "TooManyVolumes",
                "ProgressionSampling",
                "HtNotDeclared",
                "ProfileRestriction",
                "HtRestriction",
                "MissingBox",
                "MisplacedBox",
                "InvalidBox",
            ]
        );
    }

    /// A warning gives the place it names, and `None` for what it does not
    /// (`pnj2k-capi`'s `every_warning_has_a_kind_of_its_own` has every
    /// variant).
    #[test]
    fn a_warning_gives_the_place_it_names() {
        let place = |w: Warning| (w.offset(), w.tile(), w.marker(), w.box_type());
        let (code, offset, tile) = (0xFF52, 9, 3);
        assert_eq!(place(Warning::Truncated), (None, None, None, None));
        assert_eq!(
            place(Warning::BadTileIndex { offset }),
            (Some(9), None, None, None)
        );
        assert_eq!(
            place(Warning::DuplicateSegment { code, offset }),
            (Some(9), None, Some(0xFF52), None)
        );
        assert_eq!(
            place(Warning::MissingEph { tile }),
            (None, Some(3), None, None)
        );
        let kind = *b"ihdr";
        assert_eq!(
            place(Warning::MissingBox { kind }),
            (None, None, None, Some(*b"ihdr"))
        );
        assert_eq!(
            place(Warning::InvalidBox { kind, offset }),
            (Some(9), None, None, Some(*b"ihdr"))
        );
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
