//! Transcoding a Part 1 codestream to HTJ2K without decoding to pixels:
//! each code-block's passes are decoded to quantised magnitudes and coded
//! again with the HT block coder ([`block`]), its packets written again
//! ([`packets`]), and the marker segments that say how blocks are coded
//! changed ([`markers`]). See [`crate::transcode`].

mod block;
mod blocks;
#[cfg(test)]
mod lenient_tests;
mod markers;
mod packets;
mod rewrite;
#[cfg(test)]
mod tests;

use std::sync::atomic::AtomicU64;

use crate::codestream::markers::COD;
use crate::codestream::{Codestream, MAGNITUDE_BOUNDS, RSIZ_HT, Siz, block_style, jp2};
use crate::encoder::{self, Jp2};
use crate::error::{WarningKind, Warnings};
use crate::executor::Executor;
use crate::jp2::{ChannelDefinition, Jp2Header};
use crate::tier2::{self, Keep};
use crate::tile::{CompParams, Tile, TileParams};
use crate::{Error, Mode, Warning, limits};

/// Which quality layers a transcode writes, and how a code-block's passes
/// lie over them.
///
/// Each decodes at full quality to the samples the input decodes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Layers {
    /// One layer: each code-block's passes in its precinct's first packet,
    /// as one HT set.
    ///
    /// The fewest packets, and a codestream in the order of its
    /// resolutions where the input's progression puts layers first, so
    /// that a prefix holds the lowest resolutions whole.
    #[default]
    One,
    /// The input's layers and packets, one HT set to a code-block, at its
    /// last cleanup pass: the transcoding of T.814 8.8, named in a CPF
    /// marker segment.
    ///
    /// A layer before a block's last cleanup pass gives the block's place
    /// in its packets and nothing more. The bit-planes above a block's HT
    /// set are its zero bit-planes, but for the placeholder passes that
    /// keep it in the packets that held it, as T.803's HTJ2K codestreams
    /// have them.
    Kept,
    /// The input's layers and packets, each layer decoding to what the
    /// input's does: a layer that takes a code-block past the HT set it
    /// has sends another, whole (T.814 Annex B). Named in a CPF marker
    /// segment.
    ///
    /// Each set is coded from a decode of the input's layers up to the
    /// last that takes it. A decoder of fewer layers reads a codeword
    /// segment that a layer ends inside from fewer bytes, the 1 bits fed
    /// past its end standing in for the next layer's (T.800 D.4.1), and
    /// where an encoder cut the segment short there (D.4.3 leaves the
    /// length to it) it decodes the last symbols before the cut otherwise.
    /// So a code-block is decoded again for each layer that ends inside a
    /// segment later layers bring more bytes of and takes a set of its
    /// own. A layer that ends within a bit-plane's passes, whose set a
    /// later layer goes on refining, takes that set as the later layer
    /// decodes it: where a short cut makes the two read it otherwise, no
    /// one set decodes as both, and the later one, and the full quality,
    /// are kept. [`TranscodeReport::code_blocks_inexact`] counts the
    /// code-blocks where that happens.
    ///
    /// Those last symbols may hold a segmentation symbol the decoder of
    /// fewer layers reads wrong, which ends its decode short of the passes
    /// they take (T.800 D.5): each layer then ends where its decode ends,
    /// as a lenient decode of those layers does. Where a layer's decode
    /// holds more passes than a later layer's, it takes the later layer's
    /// passes, and the block is counted too.
    ///
    /// Each set codes the block over again, so a codestream of many layers
    /// takes several times the bytes. Some decoders read one HT set of a
    /// code-block only.
    Exact,
}

/// What a [`Transcoder`] writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TranscodeParams {
    layers: Layers,
    magnitude_bound: Option<u8>,
}

impl TranscodeParams {
    /// One layer, and no bound on the HT magnitudes but the codestream's.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Which layers to write.
    #[must_use]
    pub fn layers(mut self, layers: Layers) -> Self {
        self.layers = layers;
        self
    }

    /// Holds the HT cleanup magnitudes to the MAGB set of parameter `b`
    /// (T.814 8.7.3), as a decoder that claims a bound of `b` reads them,
    /// dropping as few of each code-block's last passes as that takes
    /// (T.814 8.8); `None` drops none.
    ///
    /// A cleanup pass is held to the bit-planes from its subband's Mb down
    /// to it, as T.803's HTJ2K codestreams count them: `b` of them in a
    /// subband of the reversible wavelet, and `b` and the subband's
    /// decomposition level of the irreversible, 31 at most where `b` is.
    /// Its magnitudes, which lie within the bit-planes below its block's
    /// zero bit-planes, are held to 8.7.3's bound as printed besides,
    /// which allows the irreversible one bit fewer: the two differ only
    /// where a magnitude reaches its subband's top bit-plane.
    /// `b` lies from 8 to 74; between the values Ccap15 can say (8 to 27,
    /// then 31 to 71 in fours, and 74), it is taken down to the one below.
    #[must_use]
    pub fn magnitude_bound(mut self, b: Option<u8>) -> Self {
        self.magnitude_bound = b;
        self
    }
}

/// What a transcode gives: the HTJ2K file, and what was done to make it.
///
/// # Examples
///
/// ```
/// use pnj2k::transcode::{TranscodeParams, Transcoder};
/// use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode};
///
/// let grey = [128u8; 64 * 64];
/// let part1 = Encoder::new(EncodeParams::new()).encode(&ImageRef::new(&grey, 64, 64, 64, 1))?;
/// let cs = Codestream::parse(&part1, Mode::Lenient)?;
/// let made = Transcoder::new(TranscodeParams::new()).transcode(&cs, &part1)?;
/// // Nothing the input had wrong is in the output.
/// assert!(!made.report.repairs.carried());
/// let ht = made.bytes;
/// # assert!(!ht.is_empty());
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Transcoded {
    /// The HTJ2K codestream, or the JPH file.
    pub bytes: Vec<u8>,
    /// What the transcode did: what it read, repaired and carried.
    pub report: TranscodeReport,
}

/// What a transcode did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TranscodeReport {
    /// The quality layers the input held whole: as many as it has, unless
    /// it is a prefix; of a codestream whose tiles have layers of their
    /// own, the most a tile has. A prefix holds a layer whole where every
    /// tile that has it does: a tile of fewer layers, all whole, takes none
    /// from the others. 0 only for a prefix of an HTJ2K input that holds
    /// none whole, which passes through all the same
    /// ([`Repairs::PASSED_THROUGH`]).
    pub layers_held: u16,
    /// The quality layers written: of the most any tile has. Of an input
    /// passed through, those its headers give, more than
    /// [`layers_held`](Self::layers_held) where it is a prefix that holds
    /// some of them in part or not at all.
    pub layers: u16,
    /// The code-blocks that held a coding pass.
    pub code_blocks: u64,
    /// The coding passes dropped to keep to the magnitude bound.
    pub passes_dropped: u64,
    /// The code-blocks that lost a pass to the magnitude bound.
    pub code_blocks_dropping: u64,
    /// The HT sets written beyond one a code-block.
    pub extra_ht_sets: u64,
    /// The code-blocks of which a layer of [`Layers::Exact`] decodes
    /// otherwise than the input's layer, beyond the passes
    /// [`passes_dropped`](Self::passes_dropped) counts.
    ///
    /// A layer that ends within a bit-plane's passes takes the HT set of
    /// that plane that a later layer goes on to take: T.814 8.8 keeps each
    /// pass in its packet, so the two share the set's cleanup pass. The set
    /// is coded as the later layer decodes it. Where the input's encoder
    /// cut the codeword segment the earlier layer ends inside short, so
    /// that a decoder of the layers up to it reads the passes it takes
    /// otherwise, no one set decodes as both, and the earlier layer
    /// decodes otherwise than the input's. So does a layer that holds more
    /// passes of a block of segmentation symbols than a later layer, whose
    /// decode a wrong symbol ends sooner. The full quality is the input's;
    /// 0 where every layer decodes as the input's does.
    pub code_blocks_inexact: u64,
    /// The MAGB parameter B that CAP gives (T.814 8.7.3): the least that
    /// holds every HT cleanup pass written, as
    /// [`TranscodeParams::magnitude_bound`] holds them.
    pub magnitude_bound: u8,
    /// What a lenient decode of the input warns of, of the layers the
    /// transcode keeps: the parse's warnings, then each tile's, in the
    /// tiles' order, as the decode gives them, and as it does each once and
    /// no more than 256. Empty for a transcode of a codestream parsed in
    /// [`Mode::Strict`], which refuses what a strict decode refuses.
    ///
    /// A tile's warnings come as a decode gives them: those of its packets,
    /// then of its colour transform, then of its code-blocks, of which a
    /// decode gives each kind the first time a code-block it decodes has
    /// it. The transcode looks at the code-blocks in the order the tile
    /// lays them out, by component, resolution, subband and place, and a
    /// decode, whose wavelet takes them by rows, may meet two kinds the
    /// other way round.
    pub warnings: Vec<Warning>,
    /// What the transcode repaired of what [`warnings`](Self::warnings)
    /// says, so that the output conforms and decodes as the input does, and
    /// what it carried into the output, which then decodes as the input
    /// does in lenient mode alone.
    pub repairs: Repairs,
}

/// What a lenient transcode repaired, or carried into its output, of what a
/// lenient decode of its input works around ([`TranscodeReport::repairs`]).
///
/// It is a set of flags, each a bit of [`bits`](Self::bits), which stay as
/// they are from release to release. Bit 12 is reserved.
///
/// Each repair is pixel-free: the output decodes, at every resolution and
/// every layer the transcode keeps, to the samples a lenient decode of the
/// input gives there, and conforms where nothing is carried, so that a
/// strict decode reads it with no warning.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Repairs(u32);

impl Repairs {
    /// Nothing repaired or carried.
    pub const NONE: Self = Self(0);
    /// Marker segments written again from what a lenient parse took of the
    /// input's, where the parse worked around damage to them: SIZ, the
    /// coding parameters of the main header and of each tile whose own
    /// differ, comments and registration offsets, in segments that conform;
    /// a segment the parse skipped (misplaced, unknown, superseded or of a
    /// value it does not take) left out, and a bit or value it reads as
    /// another written as it reads it; each tile's tile-parts in the order
    /// a decode reads them, numbered and of lengths as they are written.
    /// Also where some tiles apply the main header's colour transform and
    /// others skip it, which a tile COD that names none then says (Ccap15
    /// bit 11 set to match). The pointer marker segments (TLM, PLM, PLT)
    /// are written where the walk of the input's segments by their lengths
    /// finds them.
    pub const HEADERS: Self = Self(1);
    /// Tiles the codestream holds no tile-part of
    /// ([`Warning::MissingTile`], [`Warning::NoTileParts`]), each written as
    /// a tile-part of no packets, which decodes as the missing tile does, to
    /// the middle of each component's range.
    pub const MISSING_TILES: Self = Self(1 << 1);
    /// A colour transform that a decode of a tile skips
    /// ([`Warning::ColourTransformSkipped`]), written as none: in the main
    /// header's COD where every tile that takes it skips it, and otherwise
    /// in a COD of the tile's own.
    pub const COLOUR_TRANSFORM: Self = Self(1 << 4);
    /// Carried: a colour transform of components of other bit depths
    /// ([`Warning::ColourTransformDepth`]), which T.800 G.2 and G.3 do not
    /// allow and a lenient decode applies all the same. No marker segment
    /// says what that decode does but the one the input has, which the
    /// output keeps: a lenient decode of the output applies it as one of
    /// the input does, and a strict decode refuses it.
    pub const COLOUR_TRANSFORM_DEPTH: Self = Self(1 << 5);
    /// Code-blocks coded again from what a lenient decode recovers of
    /// them, conforming: of data that holds a marker
    /// ([`Warning::MarkerInCodeBlock`]) or a raw segment that ends with
    /// 0xFF ([`Warning::BadTermination`]), as the decode reads them; of more
    /// passes than their bit-planes allow ([`Warning::TooManyPasses`]), or a
    /// wrong segmentation symbol ([`Warning::BadSegmentationSymbol`]), ended
    /// where the decode ends them, and a block of no bit-plane left out;
    /// and of background coefficients with bits from 2^Mb under a
    /// region-of-interest shift ([`Warning::BackgroundPastMb`]), those bits
    /// cut, as the decode cuts them (T.800 H.1).
    pub const CODE_BLOCKS: Self = Self(1 << 3);
    /// Packets written again from what a lenient read of them recovers:
    /// one damage leaves unread ([`Warning::BadPacketHeader`]), and each
    /// the read passes over to take up again at a later tile-part's SOP
    /// marker segment, written empty, as a decode gives them nothing, so
    /// that those read after them keep their places; bytes that no packet
    /// takes ([`Warning::TrailingPacketData`]) left out; an EPH marker the
    /// coding style promises ([`Warning::MissingEph`]) put in; and packed
    /// headers' marker segments ended with whole headers
    /// ([`Warning::PackedHeaderSplit`]).
    pub const PACKETS: Self = Self(1 << 2);

    /// A tile's packets in RPCL or PCRL order over a component whose
    /// samples are not a power of two apart
    /// ([`Warning::ProgressionSampling`]), which T.800 B.12.1.3 and B.12.1.4
    /// do not allow and a decode reads in the order B.12's loops give all
    /// the same: the output's headers are made again, the tile given a
    /// progression of CPRL alone (a POC of one volume, B.12.1.5 asking
    /// nothing of the sampling), and its packets written in that order in
    /// its first tile-part, each the read took as it was and the rest
    /// empty, as a decode gives them nothing.
    pub const PROGRESSION_SAMPLING: Self = Self(1 << 6);
    /// A tile whose progression changes give more volumes than the
    /// codestream's limits allow ([`Warning::TooManyVolumes`]), of which a
    /// decode walks the first the limits allow: the output's headers are
    /// made again with those alone, and the packets the decode read.
    pub const PROGRESSION_VOLUMES: Self = Self(1 << 7);
    /// JP2 boxes a lenient parse read past ([`Warning::MissingBox`],
    /// [`Warning::MisplacedBox`], [`Warning::InvalidBox`]): the JPH file's
    /// boxes are written afresh from what the parse read of the input's
    /// header box, and say what a lenient decode uses of it, so that a
    /// decode into pixels gives what one of the input does: a palette the
    /// decode does not apply (without a component mapping, or of one that
    /// names what the file lacks) goes, and the channel definitions say the
    /// channels in the order the decode gives them, which leaves out a
    /// definition of a channel the image lacks.
    pub const BOXES: Self = Self(1 << 8);
    /// The input is HTJ2K already, an HTJ2K codestream or a JPH file (of a
    /// tile-component of HT code-blocks), and the output is the input as
    /// it is, after a decode in the codestream's mode, whose warnings the
    /// report gives. It carries what the input has: a strict decode of it
    /// refuses what one of the input refuses.
    pub const PASSED_THROUGH: Self = Self(1 << 9);
    /// Carried: what a JP2 file's header box says that a JPH file has no
    /// way to say, left out of the output's boxes: channel definitions of a
    /// kind Table I.16 reserves, a second definition of one channel, opacity
    /// a JPH file cannot hold (T.814 D.6.1: one channel at most, of the
    /// whole image), a colour specification the JP2 file writer cannot
    /// write (an enumerated space other than sRGB, greyscale and sYCC, an
    /// ICC profile that cannot be read: the colour space is then said to be
    /// unknown), and, where the writer refuses the rest, every channel
    /// definition and the palette. The codestream's samples are as they
    /// were; a decode into pixels may give them otherwise than one of the
    /// input.
    pub const BOXES_LEFT_OUT: Self = Self(1 << 10);
    /// A region-of-interest shift past T.814 A.5's 37, which HTJ2K does not
    /// allow, lowered to the least that still sets the region apart from
    /// the background, every subband's Mb (T.800 H.2), which is 37 at the
    /// most (7 guard bits and an exponent of 31, less one): the output
    /// takes the region's coefficients down by the difference before it
    /// codes them, which a decode under the lower shift gives back as one
    /// under the input's does, and its RGN marker segments say the lower
    /// shift.
    pub const REGION_SHIFT: Self = Self(1 << 11);

    /// Carried: background coefficients' bits from 2^Mb under a
    /// region-of-interest shift past Mb ([`Warning::BackgroundPastMb`]) in a
    /// code-block where, cut as [`CODE_BLOCKS`](Self::CODE_BLOCKS) cuts
    /// them, they leave a coefficient no HT set codes: one a SigProp pass
    /// made significant, whose significant neighbours the cut took to zero,
    /// beside others decoded to a bit-plane above it. An HT set's SigProp
    /// pass reaches no sample without a significant neighbour. The block is
    /// coded as it was, its passes in an HT set, so that a lenient decode of
    /// the output cuts those bits as one of the input does (T.800 H.1); a
    /// strict decode refuses it.
    pub const BACKGROUND_BITS: Self = Self(1 << 13);

    /// What is carried rather than repaired.
    const CARRIED: u32 = Self::COLOUR_TRANSFORM_DEPTH.0
        | Self::PASSED_THROUGH.0
        | Self::BOXES_LEFT_OUT.0
        | Self::BACKGROUND_BITS.0;

    /// The flags, each a bit.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether nothing was repaired or carried.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every flag of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether a flaw was carried into the output, which a strict decode
    /// then refuses; or an HTJ2K input passed through, which carries
    /// whatever it has.
    #[must_use]
    pub const fn carried(self) -> bool {
        self.0 & Self::CARRIED != 0
    }
}

impl std::ops::BitOr for Repairs {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for Repairs {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// The boxes of the JPH file a transcode of the JP2 file `cs`, of header
/// `h`, writes before its codestream box: the JP2 file writer's
/// ([`Jp2`](crate::jp2::Jp2)), for the output's SIZ, which names HTJ2K and
/// so the JPH brand (T.814 D.3), from what the input's header box says.
/// That is its colour specification, the first, which a JP2 reader uses
/// (T.800 I.5.3.3), its palette and component mapping, its channel
/// definitions, its resolutions and whether its colour space is unknown;
/// the image header and bits per component box follow from SIZ, which
/// they matched. A JPH file has one opacity channel at most, of the whole
/// image (T.814 D.6.1): a strict transcode refuses a JP2 file of more, or
/// of one of a single colour.
///
/// Where `lenient` and the writer refuses what the header says, which a
/// lenient parse reads as it stands, the boxes say what a lenient decode
/// uses of it, so that a decode of the output into pixels gives what one of
/// the input does ([`Repairs::BOXES`]): a palette the decode does not
/// apply, without a component mapping or of one that names what the file
/// lacks, goes, and the channel definitions say the channels in the order
/// the decode gives them, which leaves out a definition of a channel the
/// image lacks and gives a colour no channel defines the one the decode
/// takes for it. What a JPH file has no way to say is
/// left out, and said to be ([`Repairs::BOXES_LEFT_OUT`]): channel
/// definitions of a kind Table I.16 reserves, a second of one channel, and
/// opacity a JPH file cannot hold (T.814 D.6.1: one channel at most, of the
/// whole image), then a colour specification the writer cannot write (an
/// enumerated space other than sRGB, greyscale and sYCC, an ICC profile
/// that cannot be read), the image header then saying the colour space is
/// unknown, and last, where the writer still refuses, every channel
/// definition and the palette. Gives the boxes, and what was repaired or
/// left out.
fn jph_boxes(cs: &Codestream, h: &Jp2Header, lenient: bool) -> Result<(Vec<u8>, Repairs), Error> {
    let refused = |r: &Result<Vec<u8>, Error>| {
        matches!(
            r,
            Err(Error::InvalidParameter(_) | Error::Unsupported(OPACITY_JPH_CANNOT_HOLD))
        )
    };
    let first = written_boxes(cs, h);
    if !lenient || !refused(&first) {
        return first.map(|b| (b, Repairs::NONE));
    }
    let n = cs.siz.components.len();
    let mut h = h.clone();
    let mut repairs = Repairs::NONE;
    // What a decode does not apply: a palette without a mapping, or of one
    // that names a component or a column the file lacks (a decode into
    // pixels refuses it), and definitions of channels the image lacks.
    if let Some(palette) = &h.palette {
        let columns = palette.columns.len();
        let lacks = |m: &crate::jp2::ComponentMapping| {
            usize::from(m.component) >= n
                || m.palette_column.is_some_and(|k| usize::from(k) >= columns)
        };
        if h.mapping.is_empty() || h.mapping.iter().any(lacks) {
            h.palette = None;
            h.mapping.clear();
            repairs |= Repairs::BOXES;
        }
    }
    let channels = if h.palette.is_some() {
        h.mapping.len()
    } else {
        n
    };
    // The channels in the order a decode into pixels gives them (colours by
    // association, then the rest by number: `output::channel_order`), said
    // so: each of the first as many as the colour space has colours that
    // colour, the rest as their own definitions say, or unspecified.
    if !h.channels.is_empty() {
        let order = crate::output::channel_order(&h.channels, channels, false)?;
        let colours = crate::colour::colours(&h, n);
        let defs: Vec<ChannelDefinition> = (0u16..)
            .zip(&order)
            .map(|(at, &c)| {
                let channel = c as u16;
                if usize::from(at) < colours {
                    return ChannelDefinition::new(channel, ChannelDefinition::COLOUR, at + 1);
                }
                h.channels
                    .iter()
                    .find(|d| d.channel == channel)
                    .copied()
                    .unwrap_or(ChannelDefinition::new(
                        channel,
                        ChannelDefinition::UNSPECIFIED,
                        ChannelDefinition::NO_ASSOCIATION,
                    ))
            })
            .collect();
        // The same definitions in another order say the same.
        let sorted = |d: &[ChannelDefinition]| {
            let mut d = d.to_vec();
            d.sort_by_key(|c| (c.channel, c.kind, c.association));
            d
        };
        if sorted(&defs) != sorted(&h.channels) {
            h.channels = defs;
            repairs |= Repairs::BOXES;
        }
    }
    let mut last = written_boxes(cs, &h);
    // What a JPH file has no way to say, each left out in turn while the
    // writer refuses.
    let colours = crate::colour::colours(&h, n);
    let steps: [&dyn Fn(&mut Jp2Header); 4] = [
        &|h| {
            let mut seen = vec![false; channels];
            let mut opacity = false;
            h.channels.retain(|c| {
                let whole = c.association == ChannelDefinition::WHOLE_IMAGE;
                !std::mem::replace(&mut seen[usize::from(c.channel)], true)
                    && matches!(c.kind, 0..=2 | 65535)
                    && (matches!(c.association, 0 | 65535) || usize::from(c.association) <= colours)
                    && (!matches!(c.kind, 1 | 2) || whole && !std::mem::replace(&mut opacity, true))
            });
        },
        &|h| {
            h.colour.clear();
            h.colourspace_unknown = true;
        },
        &|h| h.channels.clear(),
        &|h| {
            h.palette = None;
            h.mapping.clear();
        },
    ];
    for step in steps {
        if !refused(&last) {
            break;
        }
        step(&mut h);
        repairs |= Repairs::BOXES_LEFT_OUT;
        last = written_boxes(cs, &h);
    }
    last.map(|b| (b, repairs))
}

/// Why a JP2 file whose opacity channels a JPH file cannot hold is refused.
const OPACITY_JPH_CANNOT_HOLD: &str = "a JP2 file of opacity channels a JPH file cannot hold: \
     more than one, or one of a single colour (T.814 D.6.1)";

/// The boxes [`jph_boxes`] writes for header `h`, as the JP2 file writer
/// writes them.
fn written_boxes(cs: &Codestream, h: &Jp2Header) -> Result<Vec<u8>, Error> {
    let opacity = [
        ChannelDefinition::OPACITY,
        ChannelDefinition::PREMULTIPLIED_OPACITY,
    ];
    let mut opacities = h.channels.iter().filter(|c| opacity.contains(&c.kind));
    let first = opacities.next();
    if first.is_some_and(|c| c.association != ChannelDefinition::WHOLE_IMAGE)
        || opacities.next().is_some()
    {
        return Err(Error::Unsupported(OPACITY_JPH_CANNOT_HOLD));
    }
    let mut file = Jp2::new()
        .channels(&h.channels)
        .colourspace_unknown(h.colourspace_unknown);
    if let Some(colour) = h.colour.first() {
        file = file.colour(colour.clone());
    }
    if let Some(palette) = &h.palette {
        file = file.palette(palette.clone(), &h.mapping);
    }
    if let Some(r) = h.capture_resolution {
        file = file.capture_resolution(r);
    }
    if let Some(r) = h.display_resolution {
        file = file.display_resolution(r);
    }
    let mut siz = cs.siz.clone();
    // As the output's Rsiz is written: Part 15's bit, a Part 2 flag kept.
    siz.rsiz = (siz.rsiz & 0x8000) | RSIZ_HT;
    file.boxes(&siz, false)
}

/// What a decode of every component of a tile of parameters `p` warns of
/// its colour transform, which joins the first three components (T.800
/// G.2, G.3), as the decoder decides it (`transform_in`): of an image of
/// fewer than three components, or of three that differ in their wavelets
/// or in their separation on the reference grid, the decode skips it
/// ([`Warning::ColourTransformSkipped`]); of three that differ in bit
/// depth, which G.2 and G.3 do not allow either, it applies it all the
/// same ([`Warning::ColourTransformDepth`]). `None` where the tile has no
/// colour transform or applies it as G.2 and G.3 have it.
fn colour_transform(siz: &Siz, p: &TileParams, tile: u32) -> Option<Warning> {
    if !p.mct {
        return None;
    }
    let skipped = Some(Warning::ColourTransformSkipped { tile });
    if p.comps.len() < 3 {
        return skipped;
    }
    let reversible = p.comps[0].style.reversible;
    let component = |c: usize| &siz.components[c];
    let separation = |c: usize| (component(c).dx, component(c).dy);
    if (1..3).any(|c| p.comps[c].style.reversible != reversible || separation(c) != separation(0)) {
        return skipped;
    }
    (1..3)
        .any(|c| component(c).precision != component(0).precision)
        .then_some(Warning::ColourTransformDepth { tile })
}

/// Whether `cs` is HTJ2K already: a JPH file, or a codestream with a
/// tile-component of HT code-blocks, which T.814 A.2 has Rsiz's bit 14 say
/// and of which a parse warns where it does not ([`Warning::HtNotDeclared`]):
/// a Part 1 codestream of neither pays one compare.
fn is_htj2k(cs: &Codestream) -> bool {
    if cs.jp2_header().is_some_and(|h| h.jph) {
        return true;
    }
    let declared = cs.siz.rsiz & RSIZ_HT != 0 || cs.kinds.contains(WarningKind::HtNotDeclared);
    let ht = |p: &TileParams| {
        p.comps
            .iter()
            .any(|c| c.style.block_style & block_style::HT != 0)
    };
    declared && (0..cs.siz.tiles()).any(|t| ht(cs.tile_params(t)))
}

/// Passes an HTJ2K input through ([`Repairs::PASSED_THROUGH`]): `data` onto
/// the end of `out` as it is, once a decode of every component, layer and
/// resolution in the codestream's mode has succeeded, which refuses what a
/// strict decode refuses of a strictly parsed codestream, and whose
/// warnings the report gives.
///
/// The report counts the layers held as a Part 1 input's are: of a prefix,
/// those it holds whole at full size, which may be none; of a whole
/// codestream, all it has, damaged or not. The layers written are those the
/// headers copied give. The count can fail too, so the copy is last: an
/// error leaves `out` as it was.
fn pass_through(cs: &Codestream, data: &[u8], out: &mut Vec<u8>) -> Result<TranscodeReport, Error> {
    let decoded = crate::Decoder::new().decode_planes(cs, data, &crate::DecodeRequest::new())?;
    let layers = (0..cs.siz.tiles())
        .map(|t| cs.tile_params(t).layers)
        .max()
        .unwrap_or(cs.main_params.layers);
    let held = if cs.truncated {
        crate::decoder::layers_held(cs, data)?
    } else {
        u16::MAX
    };
    let report = TranscodeReport {
        layers_held: layers.min(held),
        layers,
        magnitude_bound: cs.magnitude_bound.unwrap_or(0),
        warnings: decoded.warnings().to_vec(),
        repairs: Repairs::PASSED_THROUGH,
        ..TranscodeReport::default()
    };
    out.try_reserve(data.len())?;
    out.extend_from_slice(data);
    Ok(report)
}

/// Whether a tile of `cs` has more progression volumes than the
/// codestream's limits let a decode walk
/// ([`Limits::max_progression_volumes`](crate::Limits::max_progression_volumes)),
/// which a decode warns of as it reads the tile ([`Warning::TooManyVolumes`]):
/// headers made again keep those it walks. One look at the main header's
/// and at each tile's own parameters.
fn past_volumes(cs: &Codestream) -> bool {
    let most = usize::try_from(cs.limits.max_progression_volumes).unwrap_or(usize::MAX);
    cs.main_params.pocs.len() > most
        || cs
            .tiles
            .iter()
            .flatten()
            .any(|t| t.own.as_ref().is_some_and(|p| p.pocs.len() > most))
}

/// Whether tile `t` of `cs` follows RPCL or PCRL over a component whose
/// samples are not a power of two apart, which T.800 B.12.1.3 and B.12.1.4
/// do not allow and a decode warns of ([`Warning::ProgressionSampling`]):
/// one look at the components, which are powers of two apart in nearly
/// every codestream.
fn resampled(cs: &Codestream, t: u32) -> bool {
    if !off_powers_of_two(cs) {
        return false;
    }
    let p = cs.tile_params(t);
    let most = usize::try_from(cs.limits.max_progression_volumes).unwrap_or(usize::MAX);
    tier2::position_order_off_powers_of_two(&cs.siz.components, p.progression, &p.pocs, most)
}

/// Whether a component of `cs` has samples that are not a power of two
/// apart on either axis (XRsiz, YRsiz), which RPCL and PCRL do not allow.
fn off_powers_of_two(cs: &Codestream) -> bool {
    let off = |c: &crate::Component| !c.dx.is_power_of_two() || !c.dy.is_power_of_two();
    cs.siz.components.iter().any(off)
}

/// The region-of-interest shift the output gives a tile-component of
/// parameters `cp`: its own, where it is at most T.814 A.5's 37; past it,
/// the least that still sets the region apart from the background, the
/// largest Mb of its subbands (T.800 H.2, E-2), which is at most 37: 7
/// guard bits and an exponent of 31 at the most, less one (T.800 A.6.4).
pub(super) fn region_shift(cp: &CompParams) -> u8 {
    let shift = cp.roi_shift;
    if shift <= 37 {
        return shift;
    }
    let levels = cp.style.levels;
    let largest = (0..=3 * usize::from(levels))
        .filter_map(|b| {
            let level = if b == 0 {
                levels
            } else {
                levels - ((b - 1) / 3) as u8
            };
            cp.quant
                .step(b, level, levels)
                .map(|(eps, _)| cp.quant.mb(eps))
        })
        .max()
        .unwrap_or(0);
    debug_assert!(largest <= 37, "an Mb of {largest}");
    u8::try_from(largest.clamp(0, 37)).unwrap_or(37)
}

/// Whether a tile-component of `cs` has a region-of-interest shift past
/// T.814 A.5's 37, which the output lowers in headers made again: one
/// look at the main header's and at each tile's own parameters.
fn past_37(cs: &Codestream) -> bool {
    let past = |p: &TileParams| p.comps.iter().any(|c| c.roi_shift > 37);
    past(&cs.main_params)
        || cs
            .tiles
            .iter()
            .flatten()
            .any(|t| t.own.as_ref().is_some_and(past))
}

/// Whether a JP2 box's warning is of `kind`: the output's boxes are written
/// afresh from what the parse read of the input's header box.
fn is_box(kind: WarningKind) -> bool {
    matches!(
        kind,
        WarningKind::MissingBox | WarningKind::MisplacedBox | WarningKind::InvalidBox
    )
}

/// Whether a lenient transcode of `cs` makes its headers again
/// ([`rewrite`]) where its parse gave a warning of `kind`: of anything but
/// the end of a prefix, a tile-part a prefix cuts short, bytes after EOC,
/// which the output does not hold, and a JP2 box's warning.
fn rewrites(kind: WarningKind, cs: &Codestream) -> bool {
    match kind {
        WarningKind::Truncated | WarningKind::TrailingData => false,
        WarningKind::LengthPastEnd => !cs.truncated,
        kind => !is_box(kind),
    }
}

/// Whether the main header's colour transform is applied in some tiles of
/// `cs`, whose tile-parts `scan` finds, and skipped in others, which no
/// COD the input has says: tiles without a COD of their own, of which a
/// tile COC that changes a wavelet of the first three components leaves
/// one skipping it.
fn mixed_colour(cs: &Codestream, scan: &markers::Scan) -> bool {
    // Of each tile: whether the data holds a tile-part of it, and whether
    // one holds a COD of its own.
    const HELD: u8 = 1;
    const OWN: u8 = 2;
    // Tiles take the main header's transform only where it names one.
    if !cs.main_params.mct {
        return false;
    }
    let mut tiles = vec![0u8; cs.siz.tiles() as usize];
    for part in &scan.parts {
        if let Some(t) = tiles.get_mut(usize::from(part.tile)) {
            *t |= HELD;
            if part.header.iter().any(|s| s.marker == COD) {
                *t |= OWN;
            }
        }
    }
    let (mut skipped, mut applied) = (false, false);
    for (t, &flags) in (0..).zip(&tiles) {
        if flags != HELD {
            continue;
        }
        let p = cs.tile_params(t);
        match colour_transform(&cs.siz, p, t) {
            Some(Warning::ColourTransformSkipped { .. }) => skipped = true,
            _ => applied |= p.mct,
        }
    }
    skipped && applied
}

/// What a lenient transcode repairs of a tile whose packets a lenient read
/// gives a warning of `kind` of, or `None` where it cannot: a code-block
/// given more passes than its bit-planes allow, which the block's transcode
/// ends where a decode ends it; and the packets, written again from what the read
/// recovers, which leaves out bytes no packet takes, puts in each EPH
/// marker the coding style promises, ends each packed header's marker
/// segment with a whole header, and writes a packet damage leaves unread,
/// and each the read passes over to take up again after it, empty
/// ([`tier2::LOST`]). A progression the read takes as it is, though T.800
/// does not allow it or the limits stop it, is carried.
fn read_through(kind: WarningKind) -> Option<Repairs> {
    match kind {
        WarningKind::TooManyPasses => Some(Repairs::CODE_BLOCKS),
        WarningKind::BadPacketHeader
        | WarningKind::TrailingPacketData
        | WarningKind::MissingEph
        | WarningKind::PackedHeaderSplit => Some(Repairs::PACKETS),
        WarningKind::ProgressionSampling => Some(Repairs::PROGRESSION_SAMPLING),
        WarningKind::TooManyVolumes => Some(Repairs::PROGRESSION_VOLUMES),
        _ => None,
    }
}

/// Why a codestream with an RGN marker segment of SPrgn past T.814 A.5's 37
/// is refused.
const ROI_PAST_37: &str = "a region-of-interest shift past 37, which HTJ2K does not allow";

/// A transcoder from Part 1 codestreams to HTJ2K ones, keeping its working
/// memory from one to the next.
#[derive(Debug)]
pub struct Transcoder {
    params: TranscodeParams,
    tile: Tile,
    t2: tier2::Scratch,
    /// The code-block coders of each thread it has transcoded on.
    crew: blocks::Crew,
    /// The tile's subbands that have code-blocks, and what each block
    /// became.
    lanes: Vec<blocks::Lane>,
    outs: Vec<block::Out>,
    trees: packets::Trees,
    /// The input's marker segments and tile-parts, and the output's
    /// tile-parts, and what writing them keeps.
    scan: markers::Scan,
    parts: Vec<markers::PartOut>,
    marks: markers::Scratch,
    /// The headers made again for an input whose parse worked around damage
    /// to them ([`rewrite`]), which `scan` then points into, and the walk of
    /// the input's own that finds its pointer marker segments.
    rewritten: Vec<u8>,
    raw: markers::Scan,
    /// A walk of a tile's packets in CPRL order, for a tile whose
    /// progression its sampling does not allow ([`resampled`]).
    walk: tier2::Walk,
    walked: Vec<tier2::Packet>,
    /// What a tile's packet headers are read with, kept from tile to tile:
    /// each packet read, the input's tile-parts by tile, and those of the
    /// tile read and its components' resolutions and code-block styles.
    record: Vec<(tier2::Packet, u32)>,
    by_tile: Vec<(u16, usize)>,
    at: Vec<usize>,
    resolutions: Vec<Option<u8>>,
    styles: Vec<u8>,
}

impl Transcoder {
    /// A transcoder that writes what `params` says.
    #[must_use]
    pub fn new(params: TranscodeParams) -> Self {
        Self {
            params,
            tile: Tile::default(),
            t2: tier2::Scratch::default(),
            crew: blocks::Crew::new(fearless_simd::Level::new()),
            lanes: Vec::new(),
            outs: Vec::new(),
            trees: packets::Trees::default(),
            scan: markers::Scan::default(),
            parts: Vec::new(),
            marks: markers::Scratch::default(),
            rewritten: Vec::new(),
            raw: markers::Scan::default(),
            walk: tier2::Walk::default(),
            walked: Vec::new(),
            record: Vec::new(),
            by_tile: Vec::new(),
            at: Vec::new(),
            resolutions: Vec::new(),
            styles: Vec::new(),
        }
    }

    /// The parameters.
    #[must_use]
    pub fn params(&self) -> &TranscodeParams {
        &self.params
    }

    /// Replaces the parameters, keeping the working memory.
    pub fn set_params(&mut self, params: TranscodeParams) {
        self.params = params;
    }

    /// The transcoder with its transcodes spread over `executor`'s
    /// threads, the caller's thread among them.
    ///
    /// What it gives transcodes as the transcoder does, to the same bytes:
    /// a transcode is the same on any executor, any number of threads and
    /// whatever order its jobs run in. The library starts no thread of its
    /// own; the executor is the caller's, as an encode's is
    /// ([`Encoder::parallel_in`](crate::Encoder::parallel_in)):
    /// [`ScopedThreads`](crate::transcode::ScopedThreads), which starts
    /// threads for each transcode, a rayon pool with the `parallel`
    /// feature, or any [`Executor`]. A rayon pool named here takes the
    /// transcode from any thread, the caller's working too; `parallel`,
    /// with the `parallel` feature, is the pool the caller's thread is in.
    ///
    /// Each tile's code-blocks are decoded and coded again over as many of
    /// the executor's threads as they have work for, and on the caller's
    /// alone where they have little: a tile of fewer than about 32,000
    /// samples. What comes before and after stays on the caller's thread:
    /// reading the packet headers, and writing the packets and marker
    /// segments.
    ///
    /// The transcoder keeps a code-block decoder, an HT block coder and
    /// their buffers for each thread it has transcoded on. What the
    /// threads past the first reserve of those, a code-block decoder's
    /// buffers and the magnitudes of the largest code-block, counts
    /// against the codestream's
    /// [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes), as
    /// a decode's code-block decoders do: a transcode is refused on many
    /// threads only where that limit is below a few hundred kilobytes a
    /// thread, and a transcode on one thread reserves nothing against it.
    /// What a transcode writes counts against the limit on its own, alike
    /// on any number of threads ([`transcode_into`](Transcoder::transcode_into)).
    ///
    /// # Examples
    ///
    /// ```
    /// use pnj2k::transcode::{ScopedThreads, TranscodeParams, Transcoder};
    /// use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode};
    ///
    /// let pixels: Vec<u8> = (0..256 * 256 * 3).map(|i| (i % 251) as u8).collect();
    /// let part1 = Encoder::new(EncodeParams::second_life())
    ///     .encode(&ImageRef::new(&pixels, 256, 256, 256 * 3, 3))?;
    /// let cs = Codestream::parse(&part1, Mode::Strict)?;
    ///
    /// let mut transcoder = Transcoder::new(TranscodeParams::new());
    /// let threads = ScopedThreads::new(4);
    /// let ht = transcoder.parallel_in(&threads).transcode(&cs, &part1)?;
    /// assert_eq!(ht, transcoder.transcode(&cs, &part1)?);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    #[must_use]
    pub fn parallel_in<'a>(&'a mut self, executor: &'a dyn Executor) -> Threaded<'a> {
        Threaded {
            transcoder: self,
            executor,
        }
    }

    /// The transcoder with its transcodes spread over the threads of the
    /// rayon pool the calling thread is in, or of rayon's global pool where
    /// it is in none.
    ///
    /// It is [`parallel_in`](Self::parallel_in) with that pool, and
    /// transcodes as that says. Called inside
    /// [`ThreadPool::install`](rayon::ThreadPool::install), or from a
    /// thread of a pool, it transcodes on that pool; called from no pool, it
    /// starts rayon's global pool the first time, with a thread for each CPU
    /// unless the program set it up. To transcode on a pool of your own from
    /// a thread outside it, with that thread working too, name the pool
    /// with [`parallel_in`](Self::parallel_in).
    #[cfg(feature = "parallel")]
    #[cfg_attr(docsrs, doc(cfg(feature = "parallel")))]
    #[must_use]
    pub fn parallel(&mut self) -> Threaded<'_> {
        Threaded {
            transcoder: self,
            executor: &crate::executor::Current,
        }
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, to an
    /// HTJ2K one; a JP2 file to a JPH file.
    ///
    /// # Errors
    ///
    /// As [`transcode_into`](Self::transcode_into).
    pub fn transcode(&mut self, cs: &Codestream, data: &[u8]) -> Result<Transcoded, Error> {
        let mut bytes = Vec::new();
        let report = self.transcode_into(cs, data, &mut bytes)?;
        Ok(Transcoded { bytes, report })
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, into
    /// `out`, and says what it did.
    ///
    /// What `out` holds is replaced, and its allocation used again; it is
    /// left empty where the transcode fails.
    ///
    /// A prefix of a codestream gives the layers it holds whole; one that
    /// holds none whole is refused, in either mode.
    ///
    /// The transcode keeps the codestream's [`mode`](Codestream::mode). A
    /// codestream parsed in [`Mode::Strict`] is refused what a strict
    /// decode refuses. One parsed in [`Mode::Lenient`] is transcoded
    /// wherever a lenient decode of it succeeds, whatever that decode works
    /// around, and the output decodes, at every resolution and every layer
    /// the transcode keeps, to the samples the decode gives there. Where a
    /// flaw has a pixel-free repair, the output is repaired, and conforms:
    ///
    /// - What a lenient decode does not look for: codeword segments that
    ///   end otherwise than the predictable termination their style
    ///   declares (T.800 D.4.2), a code-block's bytes in a packet that end
    ///   with 0xFF (B.10.7), and SOP marker segments numbered otherwise than
    ///   their packets (A.8.1). The output's code-blocks are coded afresh,
    ///   and SOP numbers the packets written.
    /// - Damaged marker segments and tile-parts, which a lenient parse
    ///   works around ([`Repairs::HEADERS`]): the output's headers are made
    ///   again from what the parse took, which is what the decode reads, and
    ///   its tile-parts written in the order the decode reads them; a tile
    ///   the codestream holds no tile-part of becomes a tile-part of no
    ///   packets ([`Repairs::MISSING_TILES`]). An undamaged codestream's
    ///   headers are copied but for what a transcode changes.
    /// - A colour transform that a lenient decode of a tile skips
    ///   ([`Warning::ColourTransformSkipped`]): one named for fewer than
    ///   three components, or for three that differ in their separation on
    ///   the reference grid or in their wavelets, which T.800 G.2 and G.3 do
    ///   not allow. The output's COD names none: the main header's, where
    ///   every tile that takes it skips it, and a tile's own; and where some
    ///   tiles take the main header's and apply it and others skip it, the
    ///   headers are made again, a COD of the tile's own naming none in each
    ///   that skips it.
    /// - Damaged packets, written again from what a lenient read of them
    ///   recovers ([`Repairs::PACKETS`]): one damage leaves unread, and each
    ///   the read passes over to take up again at a later tile-part's SOP
    ///   marker segment, written empty, as a decode gives them nothing, so
    ///   that those read after them keep their places; bytes no packet
    ///   takes left out; a missing EPH marker put in; and packed headers in
    ///   marker segments that each end with a whole header.
    /// - A region-of-interest shift past T.814 A.5's 37, which HTJ2K does
    ///   not allow, lowered to the least that still sets the region apart
    ///   from the background, every subband's Mb, where that is 37 or less
    ///   ([`Repairs::REGION_SHIFT`]): the region's coefficients are taken
    ///   down by the difference, as a decode under the lower shift gives
    ///   them back.
    /// - Damaged code-blocks, which are coded again from what a lenient
    ///   decode recovers of them ([`Repairs::CODE_BLOCKS`]): data that
    ///   holds a marker or a raw segment that ends with 0xFF, read as the
    ///   decode reads it; more passes than a block's bit-planes allow, or a
    ///   wrong segmentation symbol, the block ended where the decode ends
    ///   it, and a block of no bit-plane left out; and background
    ///   coefficients with bits from 2^Mb under a region-of-interest shift
    ///   past Mb, those bits cut as the decode cuts them (T.800 H.1).
    ///
    /// A flaw with no pixel-free repair is carried into the output, which a
    /// lenient decode then reads as one of the input does, and a strict
    /// decode refuses ([`Repairs::carried`]): a colour transform of three
    /// components of other bit depths, which G.2 and G.3 do not allow
    /// either and a lenient decode applies all the same
    /// ([`Repairs::COLOUR_TRANSFORM_DEPTH`]). Packets in RPCL or PCRL order
    /// over a component whose samples are not a power of two apart are
    /// written in CPRL order, which any sampling allows
    /// ([`Repairs::PROGRESSION_SAMPLING`]), and progression changes past
    /// the codestream's limits cut to those a decode walks
    /// ([`Repairs::PROGRESSION_VOLUMES`]), each in headers made again.
    ///
    /// The [`TranscodeReport`] gives what a lenient decode of the input
    /// warns of and what the transcode repaired or carried. A transcode of
    /// an undamaged codestream does nothing it did not do before, and
    /// writes the same bytes.
    ///
    /// An input that is HTJ2K already, an HTJ2K codestream or a JPH file,
    /// passes through as it is ([`Repairs::PASSED_THROUGH`]), once a decode
    /// of it in its codestream's mode succeeds: a strict transcode refuses
    /// what a strict decode refuses, and the report gives a lenient decode's
    /// warnings. So does a prefix of one, whatever it holds whole, and the
    /// report counts the layers it does
    /// ([`TranscodeReport::layers_held`]).
    ///
    /// A JP2 file, or a prefix of one, gives a JPH file (T.814 Annex D):
    /// its codestream transcoded, after the boxes the JP2 file writer
    /// ([`Jp2`](crate::jp2::Jp2)) writes for the header the input's header
    /// box gives. That is the JPH brand in the file type box, and the
    /// image header, bits per component, colour specification, palette,
    /// component mapping, channel definition and resolution boxes, which
    /// say what the input's do. Of several colour specifications the first
    /// is kept, the one a JP2 reader uses (T.800 I.5.3.3). Boxes outside
    /// the header box, as XML, UUID and IPR boxes, are not carried. Where
    /// the writer refuses what a leniently parsed file's header says, a
    /// lenient transcode writes what a lenient decode uses of it, so that a
    /// decode into pixels gives what one of the input does
    /// ([`Repairs::BOXES`]), and leaves out what a JPH file has no way to
    /// say, as two opacity channels, and says so
    /// ([`Repairs::BOXES_LEFT_OUT`]).
    ///
    /// # Errors
    ///
    /// - [`Error::DataMismatch`] where `data` is not what `cs` was parsed
    ///   from.
    /// - [`Error::Unsupported`] for a code-block of more bit-planes than
    ///   the decoder holds, a PLM marker segment the transcoded packets'
    ///   lengths outgrow, and, in a strict transcode, an RGN marker segment
    ///   whose region-of-interest shift passes T.814 A.5's 37, one that
    ///   tiles of their own override among them, and a JP2 file of more
    ///   than one opacity channel or of one of a single colour, which a JPH
    ///   file cannot hold (T.814 D.6.1); and for an output its marker
    ///   segments cannot
    ///   say: a tile of more than 4 GiB of code-block bytes, a tile-part
    ///   longer than Psot can say, a packet header longer than a marker
    ///   segment holds, packet headers, packet lengths or tile-part
    ///   lengths past the 256 segments their index numbers, and, of headers
    ///   made again, progression changes, comments or registration offsets
    ///   longer than their marker segment holds.
    /// - [`Error::Strict`], with the warning a strict decode gives, for
    ///   anything a strict decode would fail at, in a transcode of a
    ///   codestream parsed strictly.
    /// - [`Error::InvalidRequest`] for a prefix that holds no layer whole,
    ///   unless it is of an HTJ2K input.
    /// - [`Error::ExecutorStopped`] on an executor that does not run every
    ///   job it is given.
    /// - [`Error::InvalidParameter`] for a magnitude bound outside 8 to 74,
    ///   and for a JP2 file whose header the JP2 file writer does not
    ///   write, as [`EncodeParamsBuilder::jp2`] says, the message saying
    ///   why: in a lenient transcode, one it does not write even with what
    ///   it refuses left out.
    /// - [`Error::LimitExceeded`] as a decode gives it, and where what the
    ///   transcode writes passes the codestream's
    ///   [`max_decoded_bytes`](crate::Limits::max_decoded_bytes): the HT
    ///   bytes of a tile's code-blocks with the packets of the tiles before
    ///   it, counted block by block, the tile's packets beside those bytes,
    ///   and then the output beside the packets it is made of. A
    ///   codestream of many layers takes [`Layers::Exact`] to several times
    ///   its bytes, which this bounds.
    /// - [`Error::OutOfMemory`] as a decode gives it, and where the system
    ///   refuses the memory of what the transcode writes.
    ///
    /// [`EncodeParamsBuilder::jp2`]: crate::encode::EncodeParamsBuilder::jp2
    pub fn transcode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<TranscodeReport, Error> {
        self.replace(cs, data, out, None)
    }

    /// [`transcode_into`](Self::transcode_into), its code-blocks spread over
    /// `executor`'s threads where one is given.
    fn replace(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
        executor: Option<&dyn Executor>,
    ) -> Result<TranscodeReport, Error> {
        out.clear();
        let result = self.run(cs, data, out, executor);
        if result.is_err() {
            out.clear();
        }
        result
    }

    /// Transcodes `cs` onto the end of `out`, its code-blocks spread over
    /// `executor`'s threads where one is given.
    fn run(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
        executor: Option<&dyn Executor>,
    ) -> Result<TranscodeReport, Error> {
        cs.check_data(data)?;
        if is_htj2k(cs) {
            return pass_through(cs, data, out);
        }
        let mut box_repairs = Repairs::NONE;
        // A JP2 file's codestream is its first codestream box's contents,
        // which the codestream's offsets point into, and it becomes a JPH
        // file of the same header (T.814 Annex D), whose boxes are made
        // before anything is transcoded, so that one a JPH file cannot hold
        // is refused first.
        let (code, boxes) = match cs.jp2_header() {
            None => (0..data.len(), None),
            Some(h) => {
                let lenient = cs.mode() == Mode::Lenient;
                let (boxes, repaired) = jph_boxes(cs, h, lenient)?;
                box_repairs = repaired;
                (jp2::find_codestream_box(data)?.0, Some(boxes))
            }
        };
        // A codestream parsed strictly is transcoded strictly: what a strict
        // decode of it refuses, the transcode refuses. One parsed leniently
        // is transcoded whatever a lenient decode works around, and what it
        // warns of is kept for the report, in the order the decode gives
        // it: the parse's warnings, then each tile's.
        let mode = cs.mode();
        let mut warned = Warnings::new(Mode::Lenient);
        let mut repairs = Repairs::NONE;
        warned.extend_from(cs.warnings());
        repairs |= box_repairs;
        if cs.kinds.iter().any(is_box) {
            repairs |= Repairs::BOXES;
        }
        let bound = match self.params.magnitude_bound {
            None => None,
            Some(b @ 8..=74) => Some(
                MAGNITUDE_BOUNDS
                    .iter()
                    .copied()
                    .filter(|&v| v <= b)
                    .max()
                    .unwrap_or(8),
            ),
            Some(b) => {
                return Err(Error::InvalidParameter(format!(
                    "a magnitude bound of {b}: T.814 A.3.7 gives 8 to 74"
                )));
            }
        };
        // The output's headers are the input's, copied but for what a
        // transcode changes; or, where a lenient parse worked around damage
        // to them, or a colour transform of the main header's is skipped in
        // some tiles and applied in others, which no COD the input has says,
        // made again from what the parse took ([`rewrite`]).
        let codestream = &data[..code.end];
        let mut rewrite = mode == Mode::Lenient
            && (cs.kinds.iter().any(|kind| rewrites(kind, cs))
                || past_volumes(cs)
                || past_37(cs)
                || (off_powers_of_two(cs) && (0..cs.siz.tiles()).any(|t| resampled(cs, t))));
        if !rewrite {
            markers::scan(codestream, code.start, &mut self.scan)?;
            rewrite = mode == Mode::Lenient && mixed_colour(cs, &self.scan);
        }
        if rewrite {
            let siz = &cs.siz;
            let applied = |p: &TileParams, t| {
                p.mct
                    && !matches!(
                        colour_transform(siz, p, t),
                        Some(Warning::ColourTransformSkipped { .. })
                    )
            };
            let mct: Vec<bool> = (0..siz.tiles())
                .map(|t| applied(cs.tile_params(t), t))
                .collect();
            let main_mct = applied(&cs.main_params, 0);
            let cprl: Vec<bool> = (0..siz.tiles()).map(|t| resampled(cs, t)).collect();
            let pointers = rewrite::pointers(codestream, code.start, &mut self.raw);
            let missing = rewrite::lay_out(
                cs,
                &mct,
                main_mct,
                &cprl,
                &pointers,
                &mut self.rewritten,
                &mut self.scan,
                &mut self.by_tile,
            )?;
            repairs |= Repairs::HEADERS;
            if missing {
                repairs |= Repairs::MISSING_TILES;
            }
        }
        // What the output's headers are written from.
        let head = if rewrite { &*self.rewritten } else { data };
        let scan = &self.scan;
        // Every RGN segment is copied, so each is held to T.814 A.5's 37,
        // one a tile's own overrides among them; a tile's shift is checked
        // again below, as the codestream gives it.
        if mode == Mode::Strict && markers::widest_rgn(head, scan) > 37 {
            return Err(Error::Unsupported(ROI_PAST_37));
        }
        let held = if cs.truncated {
            match crate::decoder::layers_held(cs, data)? {
                0 => {
                    return Err(Error::InvalidRequest(
                        "a transcode of a prefix that holds no quality layer whole",
                    ));
                }
                n => n,
            }
        } else {
            u16::MAX
        };
        let layers = self.params.layers;

        // Each tile-part of the output: every one whose header the data
        // holds, in its order, each in the buffers of the last
        // transcode's.
        let n = scan.parts.len();
        self.parts.truncate(n);
        for (part, out) in self.parts.iter_mut().enumerate() {
            out.clear(part);
        }
        self.parts
            .extend((self.parts.len()..n).map(|part| markers::PartOut {
                part,
                ..markers::PartOut::default()
            }));
        // The tile-parts of each tile, the tiles in order, each tile's in
        // the order a decode reads them (as [`rewrite::lay_out`] gives them).
        if !rewrite {
            self.by_tile.clear();
            self.by_tile
                .extend(scan.parts.iter().enumerate().map(|(i, p)| (p.tile, i)));
            self.by_tile.sort_unstable();
        }
        let mut report = TranscodeReport::default();
        // The most layers a tile has, of those held: a tile's own COD may
        // give it more or fewer than the main header's.
        let mut most = 0;
        // What the blocks came to: among it the widest cleanup pass of
        // each kind of subband, for CAP's bound, and whether any block
        // takes two sets; and whether any HT tile-component is
        // irreversible.
        let mut tally = blocks::Tally::default();
        let mut irreversible = false;
        // Of the tiles that take the main header's colour transform, the
        // first whose decode skips it.
        let mut main_skipped = None;
        // What the transcode writes, the packets of the tiles done and the
        // HT bytes of the tile being transcoded, and then the output, held
        // to the limit on decoded bytes.
        let limit = cs.limits.max_decoded_bytes;
        let mut written = 0u64;
        let mut next = 0;
        while next < self.by_tile.len() {
            // The tile's tile-parts, in the order the data holds them.
            let tile = self.by_tile[next].0;
            let first = next;
            while next < self.by_tile.len() && self.by_tile[next].0 == tile {
                next += 1;
            }
            self.at.clear();
            self.at
                .extend(self.by_tile[first..next].iter().map(|&(_, i)| i));
            let t = u32::from(tile);
            if t >= cs.siz.tiles() {
                continue;
            }
            let p = cs.tile_params(t);
            if p.comps
                .iter()
                .any(|c| c.style.block_style & block_style::HT != 0)
            {
                return Err(Error::Unsupported("an HTJ2K codestream"));
            }
            // A shift past T.814 A.5's 37: a strict transcode refuses it; a
            // lenient one lowers it to the least that sets the region apart
            // from the background, which is 37 at the most.
            if p.comps.iter().any(|c| c.roi_shift > 37) {
                if mode == Mode::Strict {
                    return Err(Error::Unsupported(ROI_PAST_37));
                }
                repairs |= Repairs::REGION_SHIFT;
            }
            let tile_held = p.layers.min(held);
            most = most.max(tile_held);
            irreversible |= p.comps.iter().any(|c| !c.style.reversible);
            // A tile the codestream holds no tile-part of is written as one
            // of no packets, which decodes as the missing tile does.
            if cs.tiles[t as usize]
                .as_deref()
                .is_none_or(|ct| ct.parts.is_empty())
            {
                continue;
            }
            // A colour transform that a decode of the tile skips, which
            // T.800 G.2 and G.3 do not allow, is written as none, which
            // decodes alike and conforms: in the tile's own COD where it has
            // one, and otherwise in the main header's, where every tile that
            // takes it skips it (headers made again say so already). A
            // strict transcode refuses it, as a strict decode does. One
            // applied to components of other bit depths, which a lenient
            // decode works around by applying it all the same, is carried:
            // the output keeps the COD that names it, of which a lenient
            // decode applies it as one of the input does.
            let colour = colour_transform(&cs.siz, p, t);
            match &colour {
                Some(w) if mode == Mode::Strict => return Err(Error::Strict(w.clone())),
                Some(Warning::ColourTransformDepth { .. }) => {
                    repairs |= Repairs::COLOUR_TRANSFORM_DEPTH;
                }
                Some(Warning::ColourTransformSkipped { .. }) if !rewrite => {
                    if markers::has_own_cod(&self.scan, &self.at) {
                        for &i in &self.at {
                            self.parts[i].mct_off = true;
                        }
                    } else {
                        main_skipped = main_skipped.or(Some(t));
                    }
                }
                _ => {}
            }
            if matches!(colour, Some(Warning::ColourTransformSkipped { .. })) {
                repairs |= Repairs::COLOUR_TRANSFORM;
            }
            // A decode warns of a colour transform of fewer than three
            // components as it begins the tile, and of one of three it
            // cannot apply once it has read the tile's packets.
            let (colour_first, colour_after) = if p.comps.len() < 3 {
                (colour, None)
            } else {
                (None, colour)
            };
            if let Some(w) = colour_first {
                warned.push(w)?;
            }
            let rect = cs.siz.tile_rect(t);
            self.tile.layout(cs, rect, p)?;
            self.resolutions.clear();
            self.resolutions
                .extend(self.tile.comps.iter().map(|tc| Some(tc.levels)));
            self.styles.clear();
            self.styles
                .extend(p.comps.iter().map(|c| c.style.block_style));
            let keep = Keep {
                resolutions: &self.resolutions,
                layers: tile_held,
                stop: None,
            };
            // In the codestream's mode, so that a strict transcode holds the
            // packets to what a strict decode does: SOP's Lsop and Nsop
            // (T.800 A.8.1). A lenient one notes what the read warns of, the
            // tile's apart from the others', so that it knows them where
            // `warned` has no room left.
            let mut met = Warnings::new(mode);
            self.record.clear();
            self.t2.record = Some(std::mem::take(&mut self.record));
            let read = tier2::read(
                cs,
                data,
                t,
                rect,
                p,
                &mut self.tile,
                &keep,
                &self.styles,
                &mut met,
                &mut self.t2,
                None,
            );
            self.record = self.t2.record.take().unwrap_or_default();
            read?;
            let unmended = |w: &&Warning| read_through(w.kind()).is_none();
            if let Some(w) = met.since(0).iter().find(unmended) {
                return Err(Error::Strict(w.clone()));
            }
            for repair in met.kinds().iter().filter_map(read_through) {
                repairs |= repair;
            }
            warned.extend_from(met.since(0));
            if let Some(w) = colour_after {
                warned.push(w)?;
            }

            // Each code-block, transcoded: the tile's subbands in the order
            // it lays them out, each with what its blocks share.
            let out_layers = match layers {
                Layers::One => 1,
                _ => tile_held,
            };
            // A tile whose progression its sampling does not allow has its
            // packets written in CPRL order, which any sampling allows, and
            // which the headers made again give it: each the read took, the
            // rest empty, all in its first tile-part.
            if rewrite && resampled(cs, t) {
                self.walked.clear();
                let saved: Vec<u16> = self.tile.precincts.iter().map(|p| p.visited).collect();
                for p in &mut self.tile.precincts {
                    p.visited = 0;
                }
                let walked = &mut self.walked;
                let _ = tier2::Order::new(
                    rect,
                    out_layers,
                    crate::Progression::Cprl,
                    &[],
                    usize::MAX,
                    &mut self.walk,
                )
                .visit(&mut self.tile, |_, pkt| {
                    walked.push(pkt);
                    std::ops::ControlFlow::Continue(())
                });
                for (p, v) in self.tile.precincts.iter_mut().zip(saved) {
                    p.visited = v;
                }
                let read: std::collections::HashSet<(u32, u16)> = self
                    .record
                    .iter()
                    .filter(|(_, part)| part & tier2::LOST == 0)
                    .map(|(pkt, _)| (pkt.index, pkt.layer))
                    .collect();
                self.record.clear();
                self.record.extend(self.walked.iter().map(|&pkt| {
                    let lost = if read.contains(&(pkt.index, pkt.layer)) {
                        0
                    } else {
                        tier2::LOST
                    };
                    (pkt, lost)
                }));
            }
            let tile = &self.tile;
            self.lanes.clear();
            let mut first = 0;
            for (c, tc) in tile.comps.iter().enumerate() {
                let cp = &p.comps[c];
                for r in 0..=tc.levels {
                    let res = tile.resolutions[(tc.res + u32::from(r)) as usize];
                    let level = u32::from(if r == 0 { tc.levels } else { tc.levels - r + 1 });
                    for b in 0..u32::from(res.band_count) {
                        let band = tile.bands[(res.bands + b) as usize];
                        let count = (band.bw * band.bh) as usize;
                        if count == 0 {
                            continue;
                        }
                        self.lanes.push(blocks::Lane {
                            band,
                            first,
                            style: cp.style.block_style,
                            reversible: cp.style.reversible,
                            roi_shift: cp.roi_shift,
                            shift_down: cp.roi_shift - region_shift(cp),
                            level,
                        });
                        first += count;
                    }
                }
            }
            self.outs.clear();
            self.outs.resize(tile.blocks.len(), block::Out::empty());
            let sweep = blocks::Sweep {
                tile,
                lanes: &self.lanes,
                blocks: first,
                data,
                layers,
                out_layers,
                bound,
                t,
                strict: mode == Mode::Strict,
                written,
                limit,
                ht_bytes: AtomicU64::new(0),
            };
            let faulty = tally.faulty;
            self.crew
                .run(&sweep, &mut self.outs, &mut tally, executor, limit)?;
            // What a lenient decode warns of the tile's code-blocks, each kind
            // the first time a block has it, the blocks in the tile's order:
            // looked for only where a block was damaged.
            if tally.faulty > faulty {
                for (_, _, bi) in sweep.places(0, sweep.blocks) {
                    let faults = self.outs[bi].faults;
                    // Background bits carried are not repaired.
                    let carried = faults & block::CARRIED != 0;
                    let mended = if carried {
                        faults & !(block::CARRIED | block::BACKGROUND)
                    } else {
                        faults
                    };
                    if mended != 0 {
                        repairs |= Repairs::CODE_BLOCKS;
                    }
                    if carried {
                        repairs |= Repairs::BACKGROUND_BITS;
                    }
                    for w in block::warnings(faults, t) {
                        warned.push(w)?;
                    }
                }
            }
            let ht_bytes = sweep.ht_bytes.into_inner();

            // The tile's packets, into the tile-parts that held them; their
            // headers packed where the input's were read packed, in PPM or
            // in the tile's PPT segments, which T.800 A.7.5 lets one tile
            // have and another not.
            let packed = !cs.ppm.is_empty()
                || cs.tiles[t as usize]
                    .as_deref()
                    .is_some_and(|ct| !ct.ppt.is_empty());
            written += packets::write(
                &self.tile,
                &mut self.outs,
                self.crew.workers(),
                &mut self.trees,
                &self.record,
                out_layers,
                &self.at,
                &mut self.parts,
                p.sop,
                p.eph,
                packed,
            )?;
            // The packets, beside the HT bytes they were made of.
            limits::check(blocks::WRITTEN, written.saturating_add(ht_bytes), limit)?;
        }

        // CAP's Ccap15 (T.814 Table A.2): every code-block HT (bits 15
        // and 14 clear), more than one set to a block, an RGN marker
        // segment, functional marker segments in tile-part headers, the
        // irreversible wavelet under HT code-blocks, and B: the least that
        // holds every cleanup pass to T.803's count of bit-planes and its
        // magnitudes to 8.7.3's bound.
        let p = MAGNITUDE_BOUNDS
            .iter()
            .position(|&b| {
                tally.widest.iter().all(|&(planes, bits, rev, level)| {
                    planes <= block::bound_planes(b.into(), rev, level)
                        && bits <= block::bound_bits(b.into(), rev, level)
                })
            })
            .unwrap_or(31);
        report.magnitude_bound = MAGNITUDE_BOUNDS[p];
        if most == 0 {
            most = cs.main_params.layers.min(held);
        }
        report.layers_held = most;
        report.layers = if layers == Layers::One { 1 } else { most };
        report.code_blocks = tally.code_blocks;
        report.passes_dropped = tally.passes_dropped;
        report.code_blocks_dropping = tally.code_blocks_dropping;
        report.extra_ht_sets = tally.extra_ht_sets;
        report.code_blocks_inexact = tally.code_blocks_inexact;
        report.warnings = warned.into_vec();
        report.repairs = repairs;
        let mut ccap15 = p as u16;
        if tally.multi {
            ccap15 |= 1 << 13;
        }
        let scan = &self.scan;
        if markers::has_rgn(scan) {
            ccap15 |= 1 << 12;
        }
        if markers::heterogeneous(scan) {
            ccap15 |= 1 << 11;
        }
        if irreversible {
            ccap15 |= 1 << 5;
        }
        // CPF names the input's profile where the output is its T.814 8.8
        // transcoding, packet for packet; one layer is not. Of an input that
        // breaks the profile it declares, none: Rsiz 0's, of Part 1 alone.
        // Where Rsiz says 4095, PRF's as the parse read it (A.5.3).
        let breaks = cs.kinds.contains(WarningKind::ProfileRestriction);
        let profile = match u32::from(cs.siz.rsiz & 0x0FFF) {
            _ if breaks => 0,
            4095 => cs.info().profile_number.unwrap_or(4095),
            n => n,
        };
        let cpf = match layers {
            Layers::One => None,
            _ => u16::try_from(profile).ok().filter(|&n| n < u16::MAX),
        };
        let header = markers::Header {
            ccap15,
            cpf,
            one_layer: layers == Layers::One,
            held,
            wide: cs.siz.components.len() > 256,
            mct_off: main_skipped.is_some(),
        };
        // The output, beside the packets it is made of; and a JPH file's
        // boxes, then its codestream box, before the codestream.
        let len = markers::prepare(head, scan, &self.parts, &header, &mut self.marks)?;
        let size = len + boxes.as_ref().map_or(0, |b| b.len() + 16);
        limits::check(blocks::WRITTEN, written.saturating_add(size as u64), limit)?;
        out.try_reserve(size)?;
        let start = out.len();
        markers::put(head, scan, &self.parts, &self.marks, out);
        if let Some(mut boxes) = boxes {
            encoder::jp2::codestream_box(&mut boxes, len as u64);
            out.splice(start..start, boxes);
        }
        Ok(report)
    }
}

/// A [`Transcoder`] with its transcodes spread over an executor's threads:
/// what [`Transcoder::parallel_in`] gives, and `Transcoder::parallel` with
/// the `parallel` feature.
///
/// Each method is the transcoder's own of the same name, and gives the
/// same bytes or the same error, but for a transcode whose threads'
/// working memory passes what the codestream's limits allow, which is
/// refused.
pub struct Threaded<'a> {
    transcoder: &'a mut Transcoder,
    executor: &'a dyn Executor,
}

impl std::fmt::Debug for Threaded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Threaded")
            .field("transcoder", &self.transcoder)
            .field("threads", &self.executor.threads())
            .finish()
    }
}

impl Threaded<'_> {
    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, to an
    /// HTJ2K one, or a JP2 file to a JPH file, as [`Transcoder::transcode`]
    /// does.
    ///
    /// # Errors
    ///
    /// As [`transcode_into`](Self::transcode_into).
    pub fn transcode(&mut self, cs: &Codestream, data: &[u8]) -> Result<Transcoded, Error> {
        let mut bytes = Vec::new();
        let report = self.transcode_into(cs, data, &mut bytes)?;
        Ok(Transcoded { bytes, report })
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, into
    /// `out`, as [`Transcoder::transcode_into`] does.
    ///
    /// # Errors
    ///
    /// As [`Transcoder::transcode_into`]; and [`Error::LimitExceeded`]
    /// where what the threads reserve passes the codestream's
    /// [`max_decoded_bytes`](crate::Limits::max_decoded_bytes)
    /// ([`Transcoder::parallel_in`]), [`Error::OutOfMemory`] where the system
    /// refuses a thread the memory it reserves, or
    /// [`Error::ExecutorStopped`] where the executor returns with a job not
    /// run to its end.
    pub fn transcode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<TranscodeReport, Error> {
        self.transcoder.replace(cs, data, out, Some(self.executor))
    }
}
