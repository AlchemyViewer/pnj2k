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
use crate::error::Warnings;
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
    /// A single quality layer. This is the default.
    ///
    /// It has the fewest packets: each code-block's passes go in its precinct's
    /// first packet, as one HT set. Where the input puts layers first in its
    /// progression, the output is in the order of its resolutions, so that a prefix
    /// holds the lowest resolutions whole.
    #[default]
    One,
    /// The input's layers and packets, with each code-block written once. This is
    /// the transcoding that T.814 8.8 defines.
    ///
    /// Each code-block's one HT set goes in the layer of its last cleanup pass. A
    /// decode of fewer layers than that lacks the block: those layers hold only its
    /// place in their packets. A CPF marker segment names the input's profile.
    ///
    /// The bit-planes above a block's HT set count as its zero bit-planes, except
    /// for the placeholder passes that keep it in the packets that held it, as in
    /// T.803's HTJ2K codestreams.
    Kept,
    /// The input's layers and packets, each layer decoding to what it did before.
    ///
    /// Where a layer adds to a code-block that an earlier one already holds, the
    /// block is sent again, whole, in another HT set (T.814 Annex B). With many
    /// layers this takes several times the bytes. Some decoders read only one HT
    /// set of a code-block, so check yours. A CPF marker segment names the input's
    /// profile.
    ///
    /// # When a layer cannot be exact
    ///
    /// In rare cases a layer decodes slightly differently from the input's.
    /// [`TranscodeReport::code_blocks_inexact`] counts the code-blocks where that
    /// happens. Full quality is always the input's.
    ///
    /// It comes of encoders that cut a codeword segment short. Where a layer ends
    /// inside a segment, a decoder of only those layers reads 1 bits in place of the
    /// bytes that the next layer brings (T.800 D.4.1). If the encoder cut the
    /// segment short there, which D.4.3 allows, that decoder reads the last symbols
    /// before the cut differently. To match it, the transcoder decodes a code-block
    /// again for each layer that ends inside such a segment and takes a set of its
    /// own.
    ///
    /// Two layers may have to share a set, though: where one ends within a
    /// bit-plane's passes, and a later layer goes on to refine them. If a short cut
    /// makes the two read it differently, no one set decodes as both, and the later
    /// layer's is kept.
    ///
    /// The last symbols may also hold a segmentation symbol that the decoder of
    /// fewer layers reads wrong, which ends its decode early (T.800 D.5). Each layer
    /// then ends where its own decode does, as a lenient decode of those layers
    /// ends. Where a layer holds more passes than a later one, it takes the later
    /// one's, and the block is counted too.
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

    /// Holds the output to the largest magnitudes that a decoder says it can
    /// handle.
    ///
    /// Set this only if your decoder claims such a bound: it is the parameter B of
    /// its MAGB set (T.814 8.7.3). `b` is from 8 to 74. As few of each code-block's
    /// last passes as possible are dropped to meet it (T.814 8.8), so the output may
    /// then differ slightly from the input. `None`, the default, drops nothing.
    ///
    /// # How magnitudes are counted
    ///
    /// A cleanup pass may use the bit-planes from its subband's Mb down to its own,
    /// as T.803's HTJ2K codestreams count them. There may be `b` of them in a
    /// subband of the reversible wavelet. In one of the irreversible wavelet there
    /// may be `b` and the subband's decomposition level together, and 31 at most
    /// where `b` is.
    ///
    /// Its magnitudes are also held to 8.7.3's bound as printed, which allows the
    /// irreversible wavelet one bit fewer. The two differ only where a magnitude
    /// reaches its subband's top bit-plane.
    ///
    /// CAP's Ccap15 can express only some values: 8 to 27, then 31 to 71 in fours,
    /// and 74. One in between is taken down to the next that it can.
    #[must_use]
    pub fn magnitude_bound(mut self, b: Option<u8>) -> Self {
        self.magnitude_bound = b;
        self
    }
}

/// What a transcode did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TranscodeReport {
    /// The quality layers the input held whole: as many as it has, unless
    /// it is a prefix; of a codestream whose tiles have layers of their
    /// own, the most a tile has.
    pub layers_held: u16,
    /// The quality layers written: of the most any tile has.
    pub layers: u16,
    /// The code-blocks that held a coding pass.
    pub code_blocks: u64,
    /// The coding passes dropped to keep to the magnitude bound.
    pub passes_dropped: u64,
    /// The code-blocks that lost a pass to the magnitude bound.
    pub code_blocks_dropping: u64,
    /// The HT sets written beyond one a code-block.
    pub extra_ht_sets: u64,
    /// The code-blocks of which some layer decodes differently from the input's,
    /// under [`Layers::Exact`]. 0 where every layer matches.
    ///
    /// Full quality is always the input's. [`Layers::Exact`] explains how this can
    /// happen. Code-blocks that lost passes to the magnitude bound are counted by
    /// [`passes_dropped`](Self::passes_dropped) instead.
    pub code_blocks_inexact: u64,
    /// The MAGB parameter B that CAP gives (T.814 8.7.3): the least that
    /// holds every HT cleanup pass written, as
    /// [`TranscodeParams::magnitude_bound`] holds them.
    pub magnitude_bound: u8,
    /// What a lenient decode of the input would warn of, in the layers the
    /// transcode keeps.
    ///
    /// As in a decode, each warning is given once, and there are no more than 256.
    /// It is empty for a codestream parsed in [`Mode::Strict`], where any of them
    /// makes the transcode fail.
    ///
    /// The parse's warnings come first, then each tile's, in the tiles' order: those
    /// of its packets, its colour transform, then its code-blocks. Two kinds of
    /// code-block warning may come the other way round from a decode's. A transcode
    /// meets the blocks by component, resolution, subband and place, and a decode
    /// meets them by rows.
    pub warnings: Vec<Warning>,
    /// What the transcode repaired of what [`warnings`](Self::warnings)
    /// says, so that the output conforms and decodes as the input does, and
    /// what it carried into the output, which then decodes as the input
    /// does in lenient mode alone.
    pub repairs: Repairs,
}

/// What a lenient transcode did about problems in its input
/// ([`TranscodeReport::repairs`]).
///
/// It is a set of flags. Most say that something was **repaired**: the output
/// conforms, and decodes to the same samples as the input, at every resolution
/// and in every layer kept. A few say that something was **carried** into the
/// output, because repairing it would have changed the samples. Lenient
/// decoders read such an output as they read the input, and strict ones refuse
/// it. [`carried`](Self::carried) tells you whether there were any.
///
/// Each flag is a bit of [`bits`](Self::bits), and keeps it from release to
/// release. Bit 12 is reserved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Repairs(u32);

impl Repairs {
    /// Nothing repaired or carried.
    pub const NONE: Self = Self(0);
    /// Repaired: damaged headers, written again from what the parse read.
    ///
    /// This covers SIZ, the coding parameters of the main header and of each tile
    /// whose own differ, comments and registration offsets:
    ///
    /// - A segment that the parse skipped is left out: one that was misplaced,
    ///   unknown, superseded, or had a value it does not take.
    /// - A bit or value that the parse reads as another is written as it reads it.
    /// - Each tile's tile-parts are written in the order a decode reads them,
    ///   numbered, and with their lengths as written.
    /// - The pointer marker segments (TLM, PLM, PLT) are written where a walk of the
    ///   input's segments by their lengths finds them.
    ///
    /// It is also set where some tiles apply the main header's colour transform and
    /// others skip it. Each that skips it then gets a COD that names none, and
    /// Ccap15's bit 11 is set to match.
    pub const HEADERS: Self = Self(1);
    /// Repaired: tiles that the codestream holds no tile-part of
    /// ([`Warning::MissingTile`], [`Warning::NoTileParts`]).
    ///
    /// Each is written as a tile-part of no packets. It decodes as the missing tile
    /// does, to the middle of each component's range.
    pub const MISSING_TILES: Self = Self(1 << 1);
    /// A colour transform that a decode of a tile skips
    /// ([`Warning::ColourTransformSkipped`]), written as none: in the main
    /// header's COD where every tile that takes it skips it, and otherwise
    /// in a COD of the tile's own.
    pub const COLOUR_TRANSFORM: Self = Self(1 << 4);
    /// Carried: a colour transform of components of different bit depths
    /// ([`Warning::ColourTransformDepth`]).
    ///
    /// T.800 G.2 and G.3 do not allow it, and a lenient decode applies it all the
    /// same. No other marker segment would say what that decode does, so the output
    /// keeps it.
    pub const COLOUR_TRANSFORM_DEPTH: Self = Self(1 << 5);
    /// Repaired: damaged code-blocks, coded again from what a lenient decode
    /// recovers of them.
    ///
    /// | Damage | How the block is coded |
    /// |---|---|
    /// | Data that holds a marker ([`Warning::MarkerInCodeBlock`]), or a raw segment that ends with 0xFF ([`Warning::BadTermination`]) | As the decode reads it. |
    /// | More passes than its bit-planes allow ([`Warning::TooManyPasses`]), or a wrong segmentation symbol ([`Warning::BadSegmentationSymbol`]) | Ended where the decode ends it. A block of no bit-plane is left out. |
    /// | Background coefficients with bits from 2^Mb, under a region-of-interest shift ([`Warning::BackgroundPastMb`]) | With those bits cut, as the decode cuts them (T.800 H.1). |
    pub const CODE_BLOCKS: Self = Self(1 << 3);
    /// Repaired: damaged packets, written again from what a lenient decode reads of
    /// them.
    ///
    /// - A packet that damage leaves unread ([`Warning::BadPacketHeader`]) is
    ///   written empty. So is each one that the decode passes over, to take up again
    ///   at a later tile-part's SOP marker segment. The packets after them then keep
    ///   their places.
    /// - Bytes that no packet takes ([`Warning::TrailingPacketData`]) are left out.
    /// - An EPH marker that the coding style promises ([`Warning::MissingEph`]) is
    ///   put in.
    /// - Marker segments of packed headers end with whole headers
    ///   ([`Warning::PackedHeaderSplit`]).
    pub const PACKETS: Self = Self(1 << 2);

    /// Repaired: a tile's packets in an order its sampling does not allow
    /// ([`Warning::ProgressionSampling`]).
    ///
    /// RPCL and PCRL need each component's samples to be a power of two apart
    /// (T.800 B.12.1.3 and B.12.1.4). A decode reads the packets all the same, in
    /// the order B.12's loops give. The output writes them in CPRL order, which
    /// allows any sampling (B.12.1.5): its headers are made again, with a POC of one
    /// volume for the tile, and the tile's packets go in its first tile-part.
    /// Packets that were not read are written empty.
    pub const PROGRESSION_SAMPLING: Self = Self(1 << 6);
    /// Repaired: a tile with more progression changes than the codestream's limits
    /// allow ([`Warning::TooManyVolumes`]).
    ///
    /// A decode reads only as many as the limits allow. The output's headers are
    /// made again with those alone, and it holds the packets the decode read.
    pub const PROGRESSION_VOLUMES: Self = Self(1 << 7);
    /// Repaired: JP2 boxes that the parse read past ([`Warning::MissingBox`],
    /// [`Warning::MisplacedBox`], [`Warning::InvalidBox`]).
    ///
    /// The JPH file's boxes are written from what the parse read of the input's
    /// header box. They say what a lenient decode uses of it, so that a decode into
    /// pixels gives the same:
    ///
    /// - A palette that the decode does not apply is left out: one without a
    ///   component mapping, or whose mapping names something the file lacks.
    /// - The channel definitions give the channels in the order the decode does,
    ///   without any for channels the image lacks.
    pub const BOXES: Self = Self(1 << 8);
    /// Carried: the input is already HTJ2K, so the output is the input, unchanged.
    ///
    /// That is an HTJ2K codestream or a JPH file, with a tile-component of HT
    /// code-blocks. It is decoded first, in the codestream's mode, and the report
    /// gives the warnings. Any problem it has, the output has too.
    pub const PASSED_THROUGH: Self = Self(1 << 9);
    /// Carried: something a JP2 file's header says that a JPH file cannot, left out
    /// of the output.
    ///
    /// The codestream's samples are unchanged, but a decode into pixels may differ
    /// from the input's. What is left out:
    ///
    /// - channel definitions of a kind that Table I.16 reserves, or a second
    ///   definition of one channel;
    /// - opacity that a JPH file cannot hold: it may have one opacity channel, of
    ///   the whole image (T.814 D.6.1);
    /// - a colour specification that the JP2 file writer cannot write: an enumerated
    ///   space other than sRGB, greyscale and sYCC, or an ICC profile that cannot be
    ///   read. The colour space is then said to be unknown;
    /// - where the writer refuses the rest, every channel definition, and the
    ///   palette.
    pub const BOXES_LEFT_OUT: Self = Self(1 << 10);
    /// Repaired: a region-of-interest shift larger than HTJ2K allows, which is 37
    /// (T.814 A.5).
    ///
    /// It is lowered to the least that still sets the region apart from the
    /// background: every subband's Mb (T.800 H.2). That is 37 at most, from 7 guard
    /// bits and an exponent of 31, less one. The region's coefficients are taken
    /// down by the difference before they are coded, so a decode gives the same
    /// samples. The RGN marker segments say the new shift.
    pub const REGION_SHIFT: Self = Self(1 << 11);

    /// Carried: damage under a region of interest that no HT set can code once it is
    /// repaired ([`Warning::BackgroundPastMb`]).
    ///
    /// [`CODE_BLOCKS`](Self::CODE_BLOCKS) cuts bits from 2^Mb out of background
    /// coefficients. In a few code-blocks, that would leave a coefficient with no
    /// significant neighbour. A SigProp pass had made it significant, and the cut
    /// took its neighbours to zero, beside others decoded to a bit-plane above it.
    /// An HT set's SigProp pass cannot reach such a sample. So the block is coded as
    /// it was, and a lenient decode of the output cuts those bits as it does the
    /// input's (T.800 H.1).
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
    let declared = cs.siz.rsiz & RSIZ_HT != 0
        || cs
            .warnings()
            .iter()
            .any(|w| matches!(w, Warning::HtNotDeclared));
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
fn pass_through(cs: &Codestream, data: &[u8], out: &mut Vec<u8>) -> Result<TranscodeReport, Error> {
    let decoded = crate::Decoder::new().decode_planes(cs, data, &crate::DecodeRequest::new())?;
    out.try_reserve(data.len())?;
    out.extend_from_slice(data);
    let layers = (0..cs.siz.tiles())
        .map(|t| cs.tile_params(t).layers)
        .max()
        .unwrap_or(cs.main_params.layers);
    Ok(TranscodeReport {
        layers_held: layers,
        layers,
        magnitude_bound: cs.magnitude_bound.unwrap_or(0),
        warnings: decoded.warnings().to_vec(),
        repairs: Repairs::PASSED_THROUGH,
        ..TranscodeReport::default()
    })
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

/// Whether a JP2 box's warning is `w`: the output's boxes are written
/// afresh from what the parse read of the input's header box.
fn is_box(w: &Warning) -> bool {
    matches!(
        w,
        Warning::MissingBox { .. } | Warning::MisplacedBox { .. } | Warning::InvalidBox { .. }
    )
}

/// Whether a lenient transcode of `cs` makes its headers again
/// ([`rewrite`]) where its parse warned of `w`: of anything but the end of
/// a prefix, a tile-part a prefix cuts short, bytes after EOC, which the
/// output does not hold, and a JP2 box's warning.
fn rewrites(w: &Warning, cs: &Codestream) -> bool {
    match w {
        Warning::Truncated | Warning::TrailingData { .. } => false,
        Warning::LengthPastEnd { .. } => !cs.truncated,
        w => !is_box(w),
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
/// warns of `w`, or `None` where it cannot: a code-block given more passes
/// than its bit-planes allow, which the block's transcode ends where a
/// decode ends it; and the packets, written again from what the read
/// recovers, which leaves out bytes no packet takes, puts in each EPH
/// marker the coding style promises, ends each packed header's marker
/// segment with a whole header, and writes a packet damage leaves unread,
/// and each the read passes over to take up again after it, empty
/// ([`tier2::LOST`]). A progression the read takes as it is, though T.800
/// does not allow it or the limits stop it, is carried.
fn read_through(w: &Warning) -> Option<Repairs> {
    match w {
        Warning::TooManyPasses { .. } => Some(Repairs::CODE_BLOCKS),
        Warning::BadPacketHeader { .. }
        | Warning::TrailingPacketData { .. }
        | Warning::MissingEph { .. }
        | Warning::PackedHeaderSplit { .. } => Some(Repairs::PACKETS),
        Warning::ProgressionSampling { .. } => Some(Repairs::PROGRESSION_SAMPLING),
        Warning::TooManyVolumes { .. } => Some(Repairs::PROGRESSION_VOLUMES),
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

    /// Spreads the transcoder's work over the threads of `executor`.
    ///
    /// Call the same methods on what it returns:
    /// `transcoder.on(&threads).transcode(&codestream, &data)`. The bytes are the
    /// same as on one thread.
    ///
    /// The executor may be a
    /// [`ScopedThreads`](crate::transcode::ScopedThreads), which starts threads for
    /// each transcode, a rayon pool with the `parallel` feature, or any
    /// [`Executor`]. The library starts no threads of its own.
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
    /// let ht = transcoder.on(&threads).transcode(&cs, &part1)?;
    /// assert_eq!(ht, transcoder.transcode(&cs, &part1)?);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # What runs where
    ///
    /// The threads decode each tile's code-blocks and code them again. Reading the
    /// packet headers, and writing the packets and marker segments, stay on the
    /// calling thread. So does a whole tile of fewer than about 32,000 samples.
    ///
    /// # Memory
    ///
    /// The transcoder keeps a code-block decoder, an HT block coder and their
    /// buffers for each thread it has used. What the threads past the first
    /// reserve, a decoder's buffers and the largest code-block's magnitudes, counts
    /// toward the codestream's
    /// [`Limits::max_decoded_bytes`](crate::Limits::max_decoded_bytes). That
    /// refuses a transcode only where the limit is below a few hundred kilobytes a
    /// thread. What a transcode writes counts on its own, on any number of threads
    /// ([`transcode_into`](Transcoder::transcode_into)).
    #[must_use]
    pub fn on<'a>(&'a mut self, executor: &'a dyn Executor) -> Threaded<'a> {
        Threaded {
            transcoder: self,
            executor,
        }
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, to an
    /// HTJ2K one; a JP2 file to a JPH file.
    ///
    /// # Errors
    ///
    /// As [`transcode_into`](Self::transcode_into).
    pub fn transcode(&mut self, cs: &Codestream, data: &[u8]) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.transcode_into(cs, data, &mut out)?;
        Ok(out)
    }

    /// Transcodes the codestream `cs`, parsed from `data`, onto the end of `out`,
    /// and reports what it did.
    ///
    /// The output decodes to the same samples as the input, unless you set a
    /// [magnitude bound](TranscodeParams::magnitude_bound). The
    /// [`TranscodeReport`] says how many layers there were, and what had to be
    /// repaired. If you do not need the report, [`transcode`](Self::transcode)
    /// returns the bytes.
    ///
    /// | Input | Output |
    /// |---|---|
    /// | A Part 1 codestream | An HTJ2K codestream |
    /// | A JP2 file | A JPH file ([below](#jp2-files)) |
    /// | A prefix of either | The quality layers it holds whole. One that holds none is refused, in either mode. |
    /// | An HTJ2K codestream or a JPH file | The input, unchanged, once a decode of it succeeds ([`Repairs::PASSED_THROUGH`]) |
    ///
    /// # Damaged input
    ///
    /// The transcode keeps the codestream's [`mode`](Codestream::mode). One parsed
    /// in [`Mode::Strict`] is refused whatever a strict decode refuses. One parsed
    /// in [`Mode::Lenient`] is transcoded wherever a lenient decode succeeds, and
    /// the output decodes to the samples that decode gives, at every resolution and
    /// in every layer kept.
    ///
    /// The flags in [`Repairs`] describe each repair in full:
    ///
    /// | Problem | What is done | Flag |
    /// |---|---|---|
    /// | Damaged marker segments and tile-parts | The headers are made again from what the parse read | [`HEADERS`](Repairs::HEADERS) |
    /// | A tile with no tile-part | A tile-part of no packets is written | [`MISSING_TILES`](Repairs::MISSING_TILES) |
    /// | Damaged packets | They are written again, or left empty | [`PACKETS`](Repairs::PACKETS) |
    /// | Damaged code-blocks | They are coded again from what decodes | [`CODE_BLOCKS`](Repairs::CODE_BLOCKS) |
    /// | A colour transform that a decode skips ([below](#colour-transforms)) | It is written as none | [`COLOUR_TRANSFORM`](Repairs::COLOUR_TRANSFORM) |
    /// | RPCL or PCRL order over sampling that does not allow it | The packets are written in CPRL order | [`PROGRESSION_SAMPLING`](Repairs::PROGRESSION_SAMPLING) |
    /// | More progression changes than the limits allow | Those a decode reads are kept | [`PROGRESSION_VOLUMES`](Repairs::PROGRESSION_VOLUMES) |
    /// | A region-of-interest shift past 37 | It is lowered | [`REGION_SHIFT`](Repairs::REGION_SHIFT) |
    /// | JP2 boxes that the writer refuses | They are written again from what a decode uses | [`BOXES`](Repairs::BOXES) |
    ///
    /// A few problems cannot be repaired without changing the samples. They are
    /// carried into the output, which lenient decoders still read and strict ones
    /// refuse ([`Repairs::carried`]).
    ///
    /// Some departures from the standard that a lenient decode does not look for
    /// are put right without a flag, because the code-blocks and SOP marker segments
    /// are written afresh: codeword segments that do not end as predictable
    /// termination declares (T.800 D.4.2), a code-block's bytes in a packet that end
    /// with 0xFF (B.10.7), and SOP marker segments numbered otherwise than their
    /// packets (A.8.1).
    ///
    /// An undamaged codestream's headers are copied, but for what a transcode
    /// changes.
    ///
    /// # Colour transforms
    ///
    /// A decode skips a colour transform ([`Warning::ColourTransformSkipped`]) that
    /// is named for fewer than three components, or for three that differ in their
    /// wavelets or in their separation on the reference grid. T.800 G.2 and G.3 do
    /// not allow either.
    ///
    /// The output's COD then names none: the main header's, where every tile that
    /// uses it skips it, or else the tile's own. Where some tiles apply the main
    /// header's and others skip it, the headers are made again, with a COD that
    /// names none in each tile that skips it.
    ///
    /// # JP2 files
    ///
    /// The JPH file (T.814 Annex D) is written as [`Jp2`](crate::jp2::Jp2) writes
    /// one: the JPH brand, then the image header, bits per component, colour
    /// specification, palette, component mapping, channel definition and resolution
    /// boxes, saying what the input's do.
    ///
    /// - Only the first colour specification is kept, the one a JP2 reader uses
    ///   (T.800 I.5.3.3).
    /// - Boxes outside the header box, such as XML, UUID and IPR boxes, are not
    ///   kept.
    /// - A lenient transcode leaves out anything a JPH file cannot say, such as a
    ///   second opacity channel, and reports it
    ///   ([`Repairs::BOXES_LEFT_OUT`]).
    ///
    /// # Errors
    ///
    /// - [`Error::DataMismatch`] where `data` is not what `cs` was parsed from.
    /// - [`Error::InvalidRequest`] for a prefix that holds no layer whole, and for
    ///   an executor that does not run every job it is given.
    /// - [`Error::Strict`], with the warning a strict decode gives, for anything a
    ///   strict decode would fail at, where the codestream was parsed strictly.
    /// - [`Error::InvalidParameter`] for a magnitude bound outside 8 to 74, and for
    ///   a JP2 file whose header cannot be written, as [`EncodeParamsBuilder::jp2`]
    ///   says. The message says why. In a lenient transcode, that is one that cannot
    ///   be written even with what is refused left out.
    /// - [`Error::Unsupported`] for:
    ///   - a code-block of more bit-planes than the decoder holds;
    ///   - a PLM marker segment that the new packets' lengths outgrow;
    ///   - in a strict transcode, a region-of-interest shift past 37 in any RGN
    ///     marker segment, even one that tiles override (T.814 A.5);
    ///   - in a strict transcode, a JP2 file with more than one opacity channel, or
    ///     one for a single colour (T.814 D.6.1);
    ///   - an output that its marker segments cannot describe: a tile of more than 4
    ///     GiB of code-block bytes; a tile-part longer than Psot can say; a packet
    ///     header longer than a marker segment holds; packet headers, packet lengths
    ///     or tile-part lengths past the 256 segments their index numbers; or, in
    ///     headers made again, progression changes, comments or registration offsets
    ///     longer than their marker segment holds.
    /// - [`Error::LimitExceeded`] as a decode gives it, and where what is written
    ///   passes the codestream's
    ///   [`max_decoded_bytes`](crate::Limits::max_decoded_bytes). That counts the HT
    ///   bytes of a tile's code-blocks with the packets of the tiles before it, block
    ///   by block; then the tile's packets beside those bytes; then the output beside
    ///   its packets. It bounds [`Layers::Exact`], which can take several times the
    ///   input's bytes.
    /// - [`Error::OutOfMemory`] as a decode gives it, and where the system refuses
    ///   memory for what is written.
    ///
    /// [`EncodeParamsBuilder::jp2`]: crate::encode::EncodeParamsBuilder::jp2
    pub fn transcode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<TranscodeReport, Error> {
        self.run(cs, data, out, None)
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
        if cs.warnings().iter().any(is_box) {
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
            && (cs.warnings().iter().any(|w| rewrites(w, cs))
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
            match cs.reach(data)?.layers(0) {
                Some(n) if n > 0 => n,
                _ => {
                    return Err(Error::InvalidRequest(
                        "a transcode of a prefix that holds no quality layer whole",
                    ));
                }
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
            // (T.800 A.8.1). A lenient one notes what the read warns of.
            let mut strict = Warnings::new(Mode::Strict);
            let w = if mode == Mode::Strict {
                &mut strict
            } else {
                &mut warned
            };
            let before = w.len();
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
                w,
                &mut self.t2,
                None,
            );
            self.record = self.t2.record.take().unwrap_or_default();
            read?;
            for w in w.since(before) {
                repairs |= read_through(w).ok_or_else(|| Error::Strict(w.clone()))?;
            }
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
        let profile = if rewrite {
            let breaks = cs
                .warnings()
                .iter()
                .any(|w| matches!(w, Warning::ProfileRestriction { .. }));
            match u32::from(cs.siz.rsiz & 0x0FFF) {
                _ if breaks => 0,
                4095 => cs.info().profile_number.unwrap_or(4095),
                n => n,
            }
        } else {
            markers::corresponding_profile(data, scan, cs.siz.rsiz)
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
/// what [`Transcoder::on`] gives.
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
    pub fn transcode(&mut self, cs: &Codestream, data: &[u8]) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.transcode_into(cs, data, &mut out)?;
        Ok(out)
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, onto the
    /// end of `out`, as [`Transcoder::transcode_into`] does.
    ///
    /// # Errors
    ///
    /// As [`Transcoder::transcode_into`]; and [`Error::LimitExceeded`]
    /// where what the threads reserve passes the codestream's
    /// [`max_decoded_bytes`](crate::Limits::max_decoded_bytes)
    /// ([`Transcoder::on`]), [`Error::OutOfMemory`] where the system
    /// refuses a thread the memory it reserves, or
    /// [`Error::InvalidRequest`] where the executor returns with a job not
    /// run to its end.
    pub fn transcode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<TranscodeReport, Error> {
        self.transcoder.run(cs, data, out, Some(self.executor))
    }
}
