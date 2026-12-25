//! What an encode is asked for: the image, and the parameters.

use std::ops::{BitOr, BitOrAssign, Range};

use super::jp2::Jp2;
use super::{MAX_SIDE, plan};
use crate::{Error, Progression};

/// What a texture holds, which decides how its components are coded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Content {
    /// Colour: base colour, emissive, any ordinary image.
    ///
    /// The first three components are coded through the colour transform and
    /// weighted as colour.
    #[default]
    Colour,
    /// Data packed into channels: metallic and roughness, masks.
    ///
    /// No colour transform, and every component weighs the same.
    Data,
    /// A normal map: vectors, not colours.
    ///
    /// Resized with the vectors renormalised; coded as data; when reversible,
    /// with whichever of the RCT on or off gives the smaller file, told apart
    /// by an estimate of each one's bits, and coded both ways where the
    /// estimates are close.
    Normal,
}

/// How squared error is weighted when the encoder chooses each layer's passes.
///
/// The weights are by subband and component. Lossy colour content only:
/// data, normal maps and lossless encodes are unweighted; alpha is never
/// weighted by these, nor are three colours or more that the colour
/// transform does not join, which are neither luminance nor chroma.
/// [`EncodeParamsBuilder::weighting_strength`] says how strongly the
/// weights are applied, and [`EncodeParamsBuilder::alpha_weight`] gives
/// alpha a weight of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum Weighting {
    /// Every subband and component by its plain squared error in the image:
    /// [`EncodeParams::new`]'s.
    #[default]
    Off,
    /// Colour textures' chroma weighted down at every level, the finest most.
    ///
    /// Luminance then takes more of each layer, and is weighted as
    /// [`Off`](Self::Off) weights it.
    Chroma,
    /// Luminance and chroma weighted by T.800's contrast sensitivity weights
    /// (Annex J.11.4).
    ///
    /// The weights are those T.800 recommends for texels seen at this many
    /// per degree of view. Its tables are for viewing distances of 1000, 1700
    /// and 3000 samples in colour, about 17, 30 and 52 texels per degree
    /// (1000, 2000 and 4000 in grey); between them the weights are
    /// interpolated, and nearer or farther they are the nearest or farthest
    /// table's.
    Distance(f32),
}

impl Weighting {
    /// [`Distance`](Self::Distance) at T.800's nearest table, 1000 samples:
    /// texels seen close up, [`EncodeParams::second_life`]'s, which applies
    /// it at [half strength](EncodeParamsBuilder::weighting_strength).
    ///
    /// It helps a texture's smaller mips, which is how a texture is mostly
    /// seen, at some cost to its full size; the farther tables give up more
    /// of the full size.
    pub const NEAR: Self = Self::Distance(17.453_293);
}

/// The tile grid (T.800 B.3).
///
/// Tiles are `width` by `height` on the reference grid, the first at
/// `(x0, y0)`. The grid's origin must lie at or above and left of the
/// image's, and its first tile must reach into the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Tiles {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
}

impl Tiles {
    /// Tiles `width` by `height`, from the reference grid's origin.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            x0: 0,
            y0: 0,
        }
    }

    /// The grid's origin: XTOsiz and YTOsiz.
    #[must_use]
    pub fn offset(mut self, x0: u32, y0: u32) -> Self {
        self.x0 = x0;
        self.y0 = y0;
        self
    }
}

/// How each tile's packets are split into tile-parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TileParts {
    /// One tile-part a tile.
    #[default]
    One,
    /// A new tile-part wherever the packet order moves to a new resolution.
    Resolutions,
    /// A new tile-part wherever it moves to a new layer.
    Layers,
    /// A new tile-part wherever it moves to a new component.
    Components,
}

/// How the bytes of each layer are shared out among tiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TileAllocation {
    /// One threshold a layer over every code-block of every tile.
    ///
    /// Each byte then goes where it removes most error. Every tile is coded
    /// before any is written, so the coded image is held whole.
    #[default]
    Global,
    /// Each tile on its own, so that only one tile is held at a time.
    ///
    /// Of each byte target, a tile takes the least its headers and empty
    /// packets take and its area's share of what the target leaves past the
    /// tiles before it and the least of those after it: a small tile whose
    /// headers come to more than its area's share has them, and a tile that
    /// takes less than it was given leaves the rest to the tiles after it.
    /// It meets each slope or PSNR target alone. Only its samples and
    /// codewords are held while it is coded.
    PerTile,
}

/// Code-block coding style flags (T.800 Table A.19), combined with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BlockStyle(u8);

impl BlockStyle {
    /// No flags.
    pub const NONE: Self = Self(0);
    /// Selective arithmetic coding bypass (T.800 D.6, Table D.9).
    ///
    /// Significance propagation and refinement use raw bits from the fifth
    /// coded bit-plane, counting from the most significant one.
    pub const BYPASS: Self = Self(0x01);
    /// Resets the arithmetic coder's contexts at each coding pass (T.800
    /// Table A.19).
    ///
    /// They return to Table D.7's initial states.
    pub const RESET: Self = Self(0x02);
    /// Terminates every coding pass in its own codeword segment (T.800 D.4
    /// and D.6).
    ///
    /// Raw passes are terminated too when BYPASS is also set.
    pub const TERMINATE_ALL: Self = Self(0x04);
    /// Vertically causal contexts: each stripe coded without looking at
    /// the stripe below.
    pub const VERTICALLY_CAUSAL: Self = Self(0x08);
    /// Predictable termination, which lets a decoder detect errors.
    pub const PREDICTABLE: Self = Self(0x10);
    /// A segmentation symbol after each cleanup pass, which lets a decoder
    /// detect errors.
    pub const SEGMENTATION: Self = Self(0x20);
    /// HT code-blocks: High-Throughput JPEG 2000's block coder (T.814) in
    /// place of Part 1's.
    ///
    /// It is several times faster to code and decode, for a few percent more
    /// bytes. The codestream is then an HTJ2K one, which a decoder of Part 1
    /// alone does not read. Of the other flags it takes only
    /// [`VERTICALLY_CAUSAL`](Self::VERTICALLY_CAUSAL), and over several
    /// quality layers its code-blocks are written as [`HtSets`] says.
    pub const HT: Self = Self(0x40);

    /// The flags as the COD marker segment's code-block style byte has
    /// them.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// The flags of a code-block style byte.
    ///
    /// `None` where the byte sets a bit that is none of these flags.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !0x7F == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Whether every flag of `other` is set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for BlockStyle {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for BlockStyle {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Optional marker segments and markers, combined with `|`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Markers(u8);

impl Markers {
    /// None.
    pub const NONE: Self = Self(0);
    /// A start of packet (SOP) marker segment before every packet.
    pub const SOP: Self = Self(0x01);
    /// An end of packet header (EPH) marker after every packet header.
    pub const EPH: Self = Self(0x02);
    /// Every tile-part's length in the main header (TLM).
    pub const TLM: Self = Self(0x04);
    /// Every packet's length in its tile-part's header (PLT).
    ///
    /// Decoders that read it use it to find any layer's bytes exactly, and
    /// others skip it.
    pub const PLT: Self = Self(0x08);
    /// Every packet's length in the main header (PLM).
    pub const PLM: Self = Self(0x10);
    /// Every packet header in the main header (PPM).
    pub const PPM: Self = Self(0x20);
    /// Each tile-part's packet headers in its own header (PPT).
    ///
    /// The segments of each tile-part header are indexed from 0 (Zppt,
    /// T.800 A.7.5). OpenJPEG 2.5.4 takes the index as one through the
    /// whole tile, and refuses a tile whose headers are packed in more than
    /// one of its tile-parts; it reads them where a tile has one tile-part
    /// ([`TileParts::One`]).
    pub const PPT: Self = Self(0x40);

    /// The flags, each a bit, which stay as they are from release to
    /// release.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// The flags of [`bits`](Self::bits).
    ///
    /// `None` where `bits` sets one that is none of these flags.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !0x7F == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Whether every marker of `other` is asked for.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Markers {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Markers {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// How HT code-blocks ([`BlockStyle::HT`]) are written over several
/// quality layers.
///
/// An HT code-block's passes come in HT sets of three, a cleanup pass and
/// two refinement passes, and each set codes the block over again, down
/// to its own bit-plane (T.814 Annex B): a decoder takes one. Part 1's
/// passes each add to the last, so its layers cost nothing; HT's do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HtSets {
    /// One HT set to a code-block, in one layer.
    ///
    /// It is the set, and the passes of it, that the last layer leaves the
    /// block with, sent in the first layer they are worth their bytes to. No
    /// byte is coded twice, and the last layer is as good as one layer of its
    /// size; a layer before it holds the code-blocks most worth their bytes,
    /// as they will be, and nothing of the rest. As with several sets, no
    /// layer takes back what one before it took, so the last layer leaves a
    /// block the most any layer's target asks for: every pass where any
    /// layer is [`Layer::All`]. Every HTJ2K decoder reads it: OpenJPEG and
    /// the reference software read an HT code-block from one packet.
    #[default]
    Single,
    /// A layer may add refinement passes to a code-block's HT set, or send
    /// another set.
    ///
    /// It sends another where what that adds is worth the whole set's bytes.
    /// Each layer is then nearer the best image for its size, and each after
    /// the first the poorer for the sets before it. A code-block's first
    /// packet gives the bit-planes its set skips as placeholder passes (T.814
    /// B.1). Few decoders read more than one HT set of a code-block.
    Multiple,
}

/// What the codestream declares it keeps to, in SIZ's Rsiz (T.800 Table
/// A.10).
///
/// An encode checks the codestream against what it declares and refuses
/// parameters that break it.
///
/// A codestream of HT code-blocks ([`BlockStyle::HT`]) declares Part 15 in
/// Rsiz instead, and names a profile as that of the Part 1 codestream it
/// corresponds to, in a CPF marker segment (T.814 A.6): it keeps to the
/// profile's restrictions all the same.
///
/// These are profiles Rsiz names. One whose number a PRF marker segment
/// gives (T.800 A.5.3) is not among them, and the encoder writes no such
/// segment: Table A.55 keeps every number for future use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Profile {
    /// Every capability of Part 1 (Rsiz 0).
    #[default]
    Unrestricted,
    /// Profile 0's restrictions (Rsiz 1, Table A.45): the widest
    /// interchange.
    Zero,
    /// Profile 1's restrictions (Rsiz 2, Table A.45).
    One,
}

/// A quality layer's target.
///
/// Each layer's slope threshold is at or below the one before it, so a target
/// the layer before already met gives a layer with no new passes.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Layer {
    /// The target bytes from the codestream's start to the end of the layer.
    ///
    /// They count every codestream header, the packet headers and lengths of
    /// later layers that the main or tile-part headers hold, and the end of
    /// codestream marker with the last layer. JP2 boxes are additional. The
    /// layer takes as many passes as fit. Where headers, empty packets and
    /// passes retained from earlier layers already exceed the target, the
    /// layer adds no passes and its size exceeds the target.
    Bytes(u64),
    /// The passes that remove at least this much weighted squared error per
    /// byte: a finite number, at least 0.
    ///
    /// The error is in 8-bit code values, whatever the components' precision.
    /// A slope of `16 ln 2 x mse` sits where a coder spends its bytes at a
    /// mean squared error of `mse` a sample.
    Slope(f64),
    /// The passes that bring the image's peak signal to noise ratio to this,
    /// in decibels.
    ///
    /// The ratio is over every component, each against its own peak, as
    /// estimated from the error each pass removes.
    Psnr(f64),
    /// Every pass: lossless where the wavelet is reversible.
    ///
    /// With the 9/7, each code-block's passes up to the last that removes
    /// error: the passes after it, which as the encoder measures them
    /// remove none or add it, are left out, as no other target takes them
    /// either.
    All,
}

/// The quality layers an encode writes: what [`EncodeParamsBuilder::layers`]
/// or [`EncodeParamsBuilder::rate`] last set.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Layers {
    /// One layer per target, in order.
    Targets(Vec<Layer>),
    /// Second Life's schedule, as [`EncodeParamsBuilder::rate`] describes it.
    SecondLife {
        /// The last lossy layer's share of the raw image: finite and
        /// positive.
        rate: f64,
    },
}

/// A progression order change (T.800 A.6.6).
///
/// It gives the packets of layers up to `layer_end`, of the resolutions and
/// components in their ranges, in `progression`'s order. Changes follow one
/// another; together they must give every packet once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProgressionChange {
    pub(crate) resolutions: Range<u8>,
    pub(crate) components: Range<u16>,
    pub(crate) layer_end: u16,
    pub(crate) progression: Progression,
}

impl ProgressionChange {
    /// A change that gives a range of packets in `progression`'s order.
    ///
    /// The packets are those of the layers below `layer_end`, the resolutions
    /// in `resolutions` and the components in `components`.
    #[must_use]
    pub fn new(
        progression: Progression,
        resolutions: Range<u8>,
        components: Range<u16>,
        layer_end: u16,
    ) -> Self {
        Self {
            resolutions,
            components,
            layer_end,
            progression,
        }
    }
}

/// How the irreversible wavelet's coefficients are quantised (T.800
/// Annex E).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum QuantisationStyle {
    /// A step for every subband in QCD or QCC.
    #[default]
    Expounded,
    /// One step, the others derived from it as T.800 E.1.1.2 has them.
    Derived,
}

/// Quantisation: its style, its step and its guard bits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quantisation {
    pub(crate) style: QuantisationStyle,
    pub(crate) step: f64,
    pub(crate) guard_bits: u8,
}

impl Default for Quantisation {
    fn default() -> Self {
        Self {
            style: QuantisationStyle::Expounded,
            step: DEFAULT_STEP,
            guard_bits: 1,
        }
    }
}

impl Quantisation {
    /// The default quantisation: expounded, with at least one guard bit.
    ///
    /// Its step is 1/256 of the component's range at unit gain.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The style.
    #[must_use]
    pub fn style(mut self, style: QuantisationStyle) -> Self {
        self.style = style;
        self
    }

    /// The step of a subband of unit synthesis gain: finite and positive.
    ///
    /// It is a fraction of the component's range, `2^precision`. Each
    /// subband's step is it divided by the square root of the subband's gain,
    /// so that a unit of error costs the same in every subband. The finer it
    /// is, the more passes a code-block has and the more of them rate
    /// allocation chooses from; its default is fine enough that the layers'
    /// targets, not the step, decide the quality.
    #[must_use]
    pub fn step(mut self, step: f64) -> Self {
        self.step = step;
        self
    }

    /// The fewest guard bits, 0 to 7.
    ///
    /// The encoder writes more where a subband's coefficients need them.
    #[must_use]
    pub fn guard_bits(mut self, bits: u8) -> Self {
        self.guard_bits = bits;
        self
    }
}

/// The default step: 1/256 of a component's range, a code value of an
/// 8-bit one.
const DEFAULT_STEP: f64 = 1.0 / 256.0;

/// One component's coding parameters where they differ from the image's (COC
/// and QCC).
///
/// What it leaves unset, the component takes from the image's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentParams {
    pub(crate) levels: Option<u8>,
    pub(crate) reversible: Option<bool>,
    pub(crate) code_blocks: Option<(u32, u32)>,
    pub(crate) block_style: Option<BlockStyle>,
    pub(crate) precincts: Option<Vec<(u8, u8)>>,
    pub(crate) quantisation: Option<Quantisation>,
}

impl ComponentParams {
    /// Nothing set: the image's parameters.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decomposition levels, 0 to 32.
    #[must_use]
    pub fn levels(mut self, levels: u8) -> Self {
        self.levels = Some(levels);
        self
    }

    /// Whether the component takes the reversible 5/3 wavelet rather than the
    /// irreversible 9/7.
    ///
    /// Components the colour transform joins take one wavelet.
    #[must_use]
    pub fn reversible(mut self, reversible: bool) -> Self {
        self.reversible = Some(reversible);
        self
    }

    /// Code-block width and height, as [`EncodeParamsBuilder::code_blocks`].
    #[must_use]
    pub fn code_blocks(mut self, width: u32, height: u32) -> Self {
        self.code_blocks = Some((width, height));
        self
    }

    /// Code-block style.
    #[must_use]
    pub fn block_style(mut self, style: BlockStyle) -> Self {
        self.block_style = Some(style);
        self
    }

    /// Precinct sizes, as [`EncodeParamsBuilder::precincts`].
    #[must_use]
    pub fn precincts(mut self, exponents: &[(u8, u8)]) -> Self {
        self.precincts = Some(exponents.to_vec());
        self
    }

    /// Quantisation.
    #[must_use]
    pub fn quantisation(mut self, quantisation: Quantisation) -> Self {
        self.quantisation = Some(quantisation);
        self
    }
}

/// A region of interest prioritised by the maxshift method (T.800 H.2).
///
/// Coefficients needed to reconstruct the region are shifted so that their
/// magnitude bits lie above the background's. This places them earlier in
/// each code-block's coding passes; layer allocation still decides which
/// passes from each block are included.
///
/// The shift is one more than the background's bit-planes. An encode
/// refuses one past the 255 RGN carries, or past 37 under Profile 0 or 1
/// (T.800 Table A.45) or where any component's code-blocks are HT ones
/// (T.814 A.5).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roi {
    pub(crate) rects: Vec<(u32, u32, u32, u32)>,
    pub(crate) mask: Option<(u32, u32, Vec<bool>)>,
    pub(crate) components: Option<Vec<u16>>,
}

impl Roi {
    /// No region yet: add rectangles or a mask.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the rectangle `width` by `height` from `(x0, y0)` on the
    /// reference grid.
    ///
    /// Rectangles may overlap; an encode takes as many as the image allows,
    /// counted over the tile-components the region applies to (16 for each of
    /// the image's samples and 2^24 more).
    #[must_use]
    pub fn rect(mut self, x0: u32, y0: u32, width: u32, height: u32) -> Self {
        self.rects.push((x0, y0, width, height));
        self
    }

    /// Adds a mask over the image's area on the reference grid.
    ///
    /// It is `width` by `height` values, row after row: true inside the
    /// region.
    #[must_use]
    pub fn mask(mut self, width: u32, height: u32, inside: Vec<bool>) -> Self {
        self.mask = Some((width, height, inside));
        self
    }

    /// The components the region applies to; every component by default.
    #[must_use]
    pub fn components(mut self, components: &[u16]) -> Self {
        self.components = Some(components.to_vec());
        self
    }
}

/// Encoding parameters for Part 1, each within its own range.
///
/// [`new`](Self::new) and [`Default`] use the usual Part 1 defaults.
/// [`second_life`](Self::second_life) uses the profile streamed by
/// Second Life viewers. [`builder`](Self::builder) starts from the
/// defaults and [`into_builder`](Self::into_builder) from a preset, to set
/// others; [`EncodeParamsBuilder::build`] checks them.
///
/// # Examples
///
/// ```
/// use pnj2k::encode::Layer;
/// use pnj2k::{EncodeParams, Progression};
///
/// let params = EncodeParams::builder()
///     .levels(6)
///     .code_blocks(32, 32)
///     .progression(Progression::Rpcl)
///     .layers(&[Layer::Bytes(20_000), Layer::All])
///     .build()?;
/// let texture = EncodeParams::second_life()
///     .into_builder()
///     .content(pnj2k::encode::Content::Data)
///     .comment("uploaded by pnj2k")
///     .build()?;
/// // A parameter outside its range is refused before any encode.
/// assert!(EncodeParams::builder().levels(33).build().is_err());
/// # let _ = (params, texture);
/// # Ok::<(), pnj2k::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct EncodeParams {
    pub(crate) tiles: Option<Tiles>,
    pub(crate) tile_parts: TileParts,
    pub(crate) allocation: TileAllocation,
    pub(crate) levels: u8,
    pub(crate) reversible: bool,
    pub(crate) colour_transform: Option<bool>,
    pub(crate) code_blocks: (u32, u32),
    pub(crate) block_style: BlockStyle,
    pub(crate) ht_sets: HtSets,
    pub(crate) precincts: Vec<(u8, u8)>,
    pub(crate) quantisation: Quantisation,
    /// Per-component overrides, sorted by component, each once.
    pub(crate) components: Vec<(u16, ComponentParams)>,
    pub(crate) progression: Progression,
    pub(crate) progression_changes: Vec<ProgressionChange>,
    pub(crate) layers: Layers,
    pub(crate) markers: Markers,
    pub(crate) profile: Profile,
    pub(crate) roi: Option<Roi>,
    pub(crate) registration: Vec<(u16, u16)>,
    /// Each comment's registration and bytes, or the first character of
    /// its text that ISO/IEC 8859-15 does not have.
    pub(crate) comments: Vec<(u16, Result<Vec<u8>, char>)>,
    pub(crate) content: Content,
    pub(crate) weighting: Weighting,
    pub(crate) weighting_strength: f64,
    pub(crate) alpha_weight: f64,
    pub(crate) flip_rows: bool,
    pub(crate) drop_opaque_alpha: bool,
    pub(crate) fill_transparent: bool,
    pub(crate) size: Option<(u32, u32)>,
    pub(crate) quality_cap: Option<f64>,
    pub(crate) chroma_weights: Option<[f64; 5]>,
    pub(crate) skip_passes: bool,
    pub(crate) jp2: Option<Jp2>,
}

impl Default for EncodeParams {
    fn default() -> Self {
        Self::new()
    }
}

impl EncodeParams {
    /// Uses the usual Part 1 defaults.
    ///
    /// Writes a raw codestream with Rsiz 0, one tile, LRCP progression and
    /// one layer containing every pass. Uses 5 decomposition levels, 64x64
    /// code-blocks without style flags, and implicit 2^15 by 2^15 precincts.
    ///
    /// The wavelet is irreversible 9/7. The colour transform is enabled when
    /// the first three components support it. Quantisation is scalar expounded
    /// at [`Quantisation::new`]'s step. Weighting and the quality cap are off.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tiles: None,
            tile_parts: TileParts::One,
            allocation: TileAllocation::Global,
            levels: 5,
            reversible: false,
            colour_transform: None,
            code_blocks: (64, 64),
            block_style: BlockStyle::NONE,
            ht_sets: HtSets::Single,
            precincts: Vec::new(),
            quantisation: Quantisation::new(),
            components: Vec::new(),
            progression: Progression::Lrcp,
            progression_changes: Vec::new(),
            layers: Layers::Targets(vec![Layer::All]),
            markers: Markers::NONE,
            profile: Profile::Unrestricted,
            roi: None,
            registration: Vec::new(),
            comments: Vec::new(),
            content: Content::Colour,
            weighting: Weighting::Off,
            weighting_strength: 1.0,
            alpha_weight: 1.0,
            flip_rows: false,
            drop_opaque_alpha: false,
            fill_transparent: false,
            size: None,
            quality_cap: None,
            chroma_weights: None,
            skip_passes: true,
            jp2: None,
        }
    }

    /// Uses Second Life's upload profile.
    ///
    /// Writes one tile with LRCP progression, 64x64 code-blocks and 5
    /// decomposition levels at every image size. Colour content uses the
    /// irreversible colour transform, or the reversible transform when lossless.
    ///
    /// Uses Second Life's layer schedule ([`EncodeParamsBuilder::rate`]) at
    /// an eighth of the raw image size. Every layer is filled to its
    /// target: the preset has no
    /// [quality cap](EncodeParamsBuilder::quality_cap).
    ///
    /// Weights colour by [`Weighting::NEAR`] at
    /// [half strength](EncodeParamsBuilder::weighting_strength) and
    /// [alpha](EncodeParamsBuilder::alpha_weight) by 1.5: of the weightings
    /// measured, the one whose layers score at or above an OpenJPEG-based
    /// viewer's uploads in the PSNR of colour and of alpha and in
    /// SSIMULACRA 2, at full size and at the sizes a viewer shows a
    /// prefix at. Fully opaque alpha channels are dropped. Builder methods
    /// can override the preset, but changes may break Second Life and
    /// OpenSim viewer expectations.
    #[must_use]
    pub fn second_life() -> Self {
        Self {
            layers: Layers::SecondLife { rate: 1.0 / 8.0 },
            weighting: Weighting::NEAR,
            weighting_strength: 0.5,
            alpha_weight: 1.5,
            drop_opaque_alpha: true,
            ..Self::new()
        }
    }

    /// A builder that starts from the usual Part 1 defaults,
    /// [`new`](Self::new)'s.
    #[must_use]
    pub fn builder() -> EncodeParamsBuilder {
        Self::new().into_builder()
    }

    /// A builder that starts from these parameters: a preset's, to change
    /// some of them.
    #[must_use]
    pub fn into_builder(self) -> EncodeParamsBuilder {
        EncodeParamsBuilder { params: self }
    }
}

/// Builds [`EncodeParams`], from [`EncodeParams::builder`] or
/// [`EncodeParams::into_builder`].
///
/// Each method sets one parameter and [`build`](Self::build) checks them
/// all, so that an [`Encoder`](crate::Encoder) holds only parameters some
/// image can be encoded with.
#[derive(Clone, Debug, PartialEq)]
pub struct EncodeParamsBuilder {
    params: EncodeParams,
}

impl EncodeParamsBuilder {
    /// The parameters, each checked against its own range.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidParameter`], its message naming which, for a
    /// parameter outside its own range whatever the image:
    ///
    /// - tiles of no samples, more than 32 decomposition levels, code-blocks
    ///   or precincts outside the sizes Part 1 has, a quantisation step that
    ///   is not finite and positive or more than 7 guard bits, for the image
    ///   or a component;
    /// - no or more than 65,535 layers, a layer's slope or PSNR that is not
    ///   a finite number, a negative slope, or a rate that is not finite
    ///   and positive;
    /// - a progression change that holds no packet or passes Part 1's
    ///   limits, or more changes than one POC marker segment holds;
    /// - packed packet headers in both the main header and the tile-part
    ///   headers;
    /// - a quality cap that is negative or not finite;
    /// - a comment with a character ISO/IEC 8859-15 does not have, or
    ///   longer than 65,531 bytes;
    /// - a region of interest mask whose values are not its width times its
    ///   height;
    /// - a size to resize to of no pixels, or of more than 32,768 per side;
    /// - precincts whose last pair, which repeats, is of exponent 0 at a
    ///   resolution above the lowest;
    /// - what the [profile](Self::profile) declared does not allow any
    ///   image: its code-blocks' sizes and styles, packed packet headers, and
    ///   where its first progression change starts;
    /// - a JP2 file's palette or component mapping that T.800 does not allow,
    ///   or a parameterised colour specification in a file of no HT
    ///   code-blocks.
    ///
    /// What depends on the image is checked when it is encoded.
    pub fn build(self) -> Result<EncodeParams, Error> {
        self.params.check()?;
        Ok(self.params)
    }

    /// The tile grid; one tile over the whole image by default.
    #[must_use]
    pub fn tiles(mut self, tiles: Tiles) -> Self {
        self.params.tiles = Some(tiles);
        self
    }

    /// How tiles are split into tile-parts.
    #[must_use]
    pub fn tile_parts(mut self, tile_parts: TileParts) -> Self {
        self.params.tile_parts = tile_parts;
        self
    }

    /// How layers' bytes are shared out among tiles.
    #[must_use]
    pub fn tile_allocation(mut self, allocation: TileAllocation) -> Self {
        self.params.allocation = allocation;
        self
    }

    /// Decomposition levels, 0 to 32.
    ///
    /// Part 1 allows more levels than a side has samples for; the lowest
    /// resolutions are then a sample across.
    #[must_use]
    pub fn levels(mut self, levels: u8) -> Self {
        self.params.levels = levels;
        self
    }

    /// Lossless: the reversible 5/3 wavelet and, where the colour transform
    /// is used, the reversible one.
    ///
    /// With [`Layer::All`] last, which the Second Life schedule adds itself,
    /// the image decodes exactly; the quality cap does not apply.
    #[must_use]
    pub fn reversible(mut self, reversible: bool) -> Self {
        self.params.reversible = reversible;
        self
    }

    /// Whether the first three components go through the colour transform.
    ///
    /// `None`, the default, uses it where [`Content`] is colour and they have
    /// one sample separation, precision and wavelet. `Some(true)` with
    /// components that cannot take it is refused.
    #[must_use]
    pub fn colour_transform(mut self, mct: Option<bool>) -> Self {
        self.params.colour_transform = mct;
        self
    }

    /// Code-block width and height: powers of two from 4 to 1024.
    ///
    /// Together they are at most 4096 samples. A precinct smaller than a
    /// code-block clips it.
    #[must_use]
    pub fn code_blocks(mut self, width: u32, height: u32) -> Self {
        self.params.code_blocks = (width, height);
        self
    }

    /// Code-block coding style.
    #[must_use]
    pub fn block_style(mut self, style: BlockStyle) -> Self {
        self.params.block_style = style;
        self
    }

    /// How HT code-blocks are written over several quality layers.
    ///
    /// Each has one HT set unless told otherwise.
    #[must_use]
    pub fn ht_sets(mut self, sets: HtSets) -> Self {
        self.params.ht_sets = sets;
        self
    }

    /// Precinct sizes as width and height exponents, from the lowest
    /// resolution up.
    ///
    /// A pair gives 2^x by 2^y, and the last pair repeats for later
    /// resolutions. Exponents range from 0 to 15, and must be at least 1 at
    /// every resolution above the lowest. An empty list uses the implicit
    /// exponents (15, 15) at every resolution (T.800 Tables A.13 and A.23). A
    /// resolution crossing those precinct boundaries has more than one
    /// precinct.
    #[must_use]
    pub fn precincts(mut self, exponents: &[(u8, u8)]) -> Self {
        self.params.precincts = exponents.to_vec();
        self
    }

    /// Quantisation of the irreversible wavelet's coefficients, and the
    /// guard bits of both.
    #[must_use]
    pub fn quantisation(mut self, quantisation: Quantisation) -> Self {
        self.params.quantisation = quantisation;
        self
    }

    /// Component `component`'s parameters where they differ from the
    /// image's, replacing any set before for it.
    #[must_use]
    pub fn component(mut self, component: u16, params: ComponentParams) -> Self {
        match self
            .params
            .components
            .binary_search_by_key(&component, |e| e.0)
        {
            Ok(i) => self.params.components[i].1 = params,
            Err(i) => self.params.components.insert(i, (component, params)),
        }
        self
    }

    /// The progression order.
    ///
    /// RPCL and PCRL take components sampled a power of two apart on each
    /// axis: an encode refuses them over any other separation (T.800
    /// B.12.1.3, B.12.1.4).
    #[must_use]
    pub fn progression(mut self, progression: Progression) -> Self {
        self.params.progression = progression;
        self
    }

    /// Progression order changes (POC), in place of the progression order;
    /// none by default.
    ///
    /// A change to RPCL or PCRL is refused as the progression order is,
    /// over separations that are not powers of two.
    #[must_use]
    pub fn progression_changes(mut self, changes: &[ProgressionChange]) -> Self {
        self.params.progression_changes = changes.to_vec();
        self
    }

    /// The quality layers, one per target, 1 to 65,535 of them.
    ///
    /// They take the place of a schedule [`rate`](Self::rate) set.
    #[must_use]
    pub fn layers(mut self, targets: &[Layer]) -> Self {
        self.params.layers = Layers::Targets(targets.to_vec());
        self
    }

    /// Second Life's layer schedule, its last lossy layer `rate` times the
    /// raw image's bytes.
    ///
    /// The layers are of 600 and 2000 bytes, then each four times larger, up
    /// to `rate`'s share of the raw image, which is the last lossy layer;
    /// then, when lossless, comes one more with every pass. Where the share
    /// is under 2000 bytes the lossy layers are 600 bytes and the share, and
    /// where it is under 600 the only lossy layer is 600 bytes.
    ///
    /// The preset's rate is an eighth. The rate must be finite and positive.
    /// The schedule takes the place of targets [`layers`](Self::layers) set.
    #[must_use]
    pub fn rate(mut self, rate: f64) -> Self {
        self.params.layers = Layers::SecondLife { rate };
        self
    }

    /// Optional markers and marker segments.
    #[must_use]
    pub fn markers(mut self, markers: Markers) -> Self {
        self.params.markers = markers;
        self
    }

    /// The restrictions the codestream declares and keeps to.
    #[must_use]
    pub fn profile(mut self, profile: Profile) -> Self {
        self.params.profile = profile;
        self
    }

    /// A region of interest, prioritised by maxshift (see [`Roi`]).
    #[must_use]
    pub fn roi(mut self, roi: Roi) -> Self {
        self.params.roi = Some(roi);
        self
    }

    /// A JP2 file of `jp2`'s header around the codestream, rather than the
    /// raw codestream.
    ///
    /// Layer byte targets count the codestream's bytes; the boxes come on top
    /// of them.
    #[must_use]
    pub fn jp2(mut self, jp2: Jp2) -> Self {
        self.params.jp2 = Some(jp2);
        self
    }

    /// Component registration (CRG): each component's offset on the reference
    /// grid.
    ///
    /// An offset is in 65,536ths of the component's sample separation,
    /// horizontal then vertical. There is one pair per component, or none.
    #[must_use]
    pub fn registration(mut self, offsets: &[(u16, u16)]) -> Self {
        self.params.registration = offsets.to_vec();
        self
    }

    /// Adds a comment (COM) marker segment holding `text`, written in ISO/IEC
    /// 8859-15 (Latin-9).
    ///
    /// It is registered as Latin-9 text. [`build`](Self::build) refuses text with a
    /// character Latin-9 does not have, or of more than 65,531 bytes in it.
    /// Empty text writes no segment: a COM marker segment holds at least a
    /// byte of comment (T.800 Table A.43).
    #[must_use]
    pub fn comment(mut self, text: &str) -> Self {
        self.params.comments.push((
            1,
            text.chars()
                .map(|c| crate::latin9::encode(c).ok_or(c))
                .collect(),
        ));
        self
    }

    /// Adds a comment (COM) marker segment holding `text`, in the caller's
    /// own bytes.
    ///
    /// It is registered as text (ISO/IEC 8859-15), whatever its bytes are.
    /// [`build`](Self::build) refuses more than 65,531 bytes, and an encode
    /// writes none of no bytes (T.800 Table A.43).
    #[must_use]
    pub fn comment_bytes(mut self, text: &[u8]) -> Self {
        self.params.comments.push((1, Ok(text.to_vec())));
        self
    }

    /// Adds a comment (COM) marker segment of binary data (registration 0).
    ///
    /// [`build`](Self::build) refuses more than 65,531 bytes, and an encode
    /// writes none of no bytes (T.800 Table A.43).
    #[must_use]
    pub fn binary_comment(mut self, data: &[u8]) -> Self {
        self.params.comments.push((0, Ok(data.to_vec())));
        self
    }

    /// What the image holds.
    #[must_use]
    pub fn content(mut self, content: Content) -> Self {
        self.params.content = content;
        self
    }

    /// How errors are weighted.
    ///
    /// The [strength](Self::weighting_strength) stays as it is: a weighting
    /// set on the Second Life preset is applied at the preset's half.
    #[must_use]
    pub fn weighting(mut self, weighting: Weighting) -> Self {
        self.params.weighting = weighting;
        self
    }

    /// How strongly the [`Weighting`] is applied, from 0 to 1: the power
    /// each of its weights is raised to.
    ///
    /// 1, the default of [`EncodeParams::new`], applies the weights as they
    /// are; 0 applies none, as [`Weighting::Off`] does. At 0.5, the Second
    /// Life preset's, a band's squared error is weighted by T.800's
    /// contrast sensitivity weight itself, where
    /// [`Weighting::Distance`] at full strength weights it by that
    /// weight's square.
    ///
    /// The weights buy a texture's look at its smaller sizes with its
    /// PSNR. On Second Life textures, each quarter weaker gave colour 0.05
    /// to 0.2 dB of PSNR at full size and took 0.1 to 0.9 of SSIMULACRA 2,
    /// from 8,000 to 512,000 bytes; at full strength the PSNR of colour
    /// fell under that of an OpenJPEG-based viewer's uploads at the larger
    /// layers, and with no weights SSIMULACRA 2 did.
    #[must_use]
    pub fn weighting_strength(mut self, strength: f64) -> Self {
        self.params.weighting_strength = strength;
        self
    }

    /// How many times alpha's squared error counts against colour's when
    /// each layer's passes are chosen, from 1/64 to 64.
    ///
    /// 1, the default of [`EncodeParams::new`], counts them alike. The
    /// Second Life preset takes 1.5, which gives alpha a larger share of a
    /// layer, and most of all of the first layers a viewer fetches: there
    /// alpha's PSNR was 0.3 to 1.0 dB under that of an OpenJPEG-based
    /// viewer's uploads at 1, and level with it or above at 1.5, for 0.2
    /// to 0.8 dB of colour's.
    ///
    /// The alpha is the second component of two or the fourth of four, as
    /// for [`quality_cap`](Self::quality_cap). Lossy colour content only:
    /// data, normal maps and lossless encodes weigh every component alike.
    #[must_use]
    pub fn alpha_weight(mut self, weight: f64) -> Self {
        self.params.alpha_weight = weight;
        self
    }

    /// Whether the image's rows run bottom to top, as OpenGL's do.
    #[must_use]
    pub fn flip_rows(mut self, flip: bool) -> Self {
        self.params.flip_rows = flip;
        self
    }

    /// Whether an alpha channel that is opaque everywhere is left out.
    ///
    /// The Second Life preset leaves it out. The alpha channel is the second
    /// of two channels or the fourth of four. Interleaved 8-bit images only.
    /// An alpha that a JP2 file's palette looks up ([`Jp2::palette`]) is
    /// kept: its samples are indices, which the file cannot give without it.
    /// So is one the JP2 header's channel definitions ([`Jp2::channels`]),
    /// as a written header completes them, make a colour, or an
    /// application's own (T.800 I.5.3.6, T.814 D.6.3): it is no opacity.
    ///
    /// What the parameters say of the alpha alone then applies to nothing,
    /// and is passed over: its [component parameters](Self::component), its
    /// [registration](Self::registration) offset, its place among a
    /// [region of interest](Self::roi)'s components and a
    /// [progression change](Self::progression_changes) that starts at it.
    /// The same parameters so encode an image whatever its alpha holds.
    #[must_use]
    pub fn drop_opaque_alpha(mut self, drop: bool) -> Self {
        self.params.drop_opaque_alpha = drop;
        self
    }

    /// Fills fully transparent pixels with colour from their neighbours
    /// before encoding.
    ///
    /// This saves bytes and avoids halos during filtering. Uses a pyramid of
    /// alpha-weighted averages, with bilinear interpolation for lossy
    /// encoding and constant colour per pyramid pixel for lossless encoding.
    ///
    /// Off by default because these pixels may be visible if the texture is
    /// used as opaque or masked content. Applies only to interleaved 8-bit images.
    ///
    /// The alpha is the second of two channels or the fourth of four. One
    /// that a JP2 file's palette looks up ([`Jp2::palette`]) holds indices,
    /// not opacity, and nothing is filled. Nor is anything filled under one
    /// the JP2 header's channel definitions ([`Jp2::channels`]) make a
    /// colour; premultiplied opacity, whose colours T.800 Table I.16 has 0
    /// where it is; or opacity of some colours alone, beside which the
    /// others stay seen. Under an alpha taken as it is,
    /// the components such a palette looks up hold indices too, whose
    /// averages look up colours of none of the pixels around: a pixel filled
    /// copies them whole from a pixel with alpha near it.
    #[must_use]
    pub fn fill_transparent(mut self, fill: bool) -> Self {
        self.params.fill_transparent = fill;
        self
    }

    /// Resizes the image to `width` by `height` before coding.
    ///
    /// Colour is averaged in linear light, normal maps are renormalised, and
    /// data is averaged as it is. Interleaved 8-bit images only, to no more
    /// pixels than 64 times the image's and 2048 by 2048 together.
    ///
    /// An image a JP2 file's palette looks up a component of
    /// ([`Jp2::palette`]) holds indices, whose averages look up colours of
    /// none of the pixels they came from: it is resized as image editors
    /// resize an indexed image, each pixel made a copy of the image's pixel
    /// nearest it, its indices and any other channels together.
    #[must_use]
    pub fn resize(mut self, width: u32, height: u32) -> Self {
        self.params.size = Some((width, height));
        self
    }

    /// Sets the mean squared error per sample at which the encoder stops
    /// adding passes.
    ///
    /// The error is in 8-bit code values, and the encoder stops there
    /// regardless of remaining layer space. The estimate uses rate-distortion
    /// slopes. Measured errors fall within about a factor of two of the
    /// estimate: a cap of 0.5, half a code value squared, aims at about
    /// 51 dB, and 49 to 52 dB were measured.
    ///
    /// No set of parameters has a cap unless this sets one. An image
    /// whose layers a cap ends is shorter than its targets allow and
    /// further from its source than an encode that fills them, so a cap
    /// is for a caller that would rather have the bytes.
    ///
    /// The cap is colour's, under every set of parameters. An image's
    /// alpha is left out of it: the second component of two or the fourth
    /// of four, whatever the [`Content`] and however the image is handed
    /// in. Its passes are added up to each layer's target, as with no cap.
    /// The cap is where an error stops being seen, and alpha is not looked
    /// at: a mask's cutoff and a test for opacity turn on its exact 0s and
    /// 255s, of which a capped alpha lost more. An image with an alpha
    /// that varies so comes out longer than the cap alone would leave it.
    ///
    /// The cap uses unweighted image error, independent of [`Weighting`].
    /// `None`, the default of [`EncodeParams::new`] and of the Second Life
    /// preset, fills layers to their targets.
    /// The value must be finite and non-negative. Lossless encoding ignores it.
    #[must_use]
    pub fn quality_cap(mut self, mse: Option<f64>) -> Self {
        self.params.quality_cap = mse;
        self
    }
}

impl EncodeParamsBuilder {
    /// Squared error weights for the chroma components' high-pass bands, for
    /// measuring weightings.
    ///
    /// They are for decomposition levels 1 to 5, in place of [`Weighting`]'s.
    /// Outside semantic versioning, behind the `unstable-measure` feature.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn chroma_weights(mut self, weights: Option<[f64; 5]>) -> Self {
        self.params.chroma_weights = weights;
        self
    }

    /// Whether passes no layer can take go uncoded, as they do by default.
    ///
    /// It is for measuring what leaving them out changes. Outside semantic
    /// versioning, behind the `unstable-measure` feature.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn pass_skipping(mut self, on: bool) -> Self {
        self.params.skip_passes = on;
        self
    }

    /// Whether code-blocks are coded with selective arithmetic coding bypass.
    ///
    /// It adds [`BlockStyle::BYPASS`] to the image's style or takes it from
    /// it. Outside semantic versioning, behind the `unstable-measure`
    /// feature.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn bypass(mut self, on: bool) -> Self {
        self.params.block_style = if on {
            self.params.block_style | BlockStyle::BYPASS
        } else {
            BlockStyle(self.params.block_style.0 & !BlockStyle::BYPASS.0)
        };
        self
    }
}

impl EncodeParams {
    /// Refuses parameters no encode can meet, whatever the image: each
    /// value against its own range. What depends on the image is checked
    /// when the encode plans it.
    pub(crate) fn check(&self) -> Result<(), Error> {
        let bad = |s: String| Err(Error::InvalidParameter(s));
        if let Some(t) = self.tiles
            && (t.width == 0 || t.height == 0)
        {
            return bad(format!(
                "tiles of {}x{}: a tile has samples",
                t.width, t.height
            ));
        }
        if self.levels > 32 {
            return bad(format!("{} decomposition levels: at most 32", self.levels));
        }
        check_blocks("the image's", self.code_blocks)?;
        check_precincts("the image's", &self.precincts)?;
        check_quantisation("the image's", &self.quantisation)?;
        for (c, p) in &self.components {
            let who = format!("component {c}'s");
            if let Some(l) = p.levels
                && l > 32
            {
                return bad(format!("{who} {l} decomposition levels: at most 32"));
            }
            if let Some(b) = p.code_blocks {
                check_blocks(&who, b)?;
            }
            if let Some(pr) = &p.precincts {
                check_precincts(&who, pr)?;
            }
            if let Some(q) = &p.quantisation {
                check_quantisation(&who, q)?;
            }
        }
        match &self.layers {
            Layers::Targets(t) if t.is_empty() || t.len() > 65_535 => {
                return bad(format!("{} quality layers: 1 to 65535", t.len()));
            }
            Layers::Targets(t) => {
                for (i, l) in t.iter().enumerate() {
                    let wrong = match *l {
                        Layer::Slope(s) | Layer::Psnr(s) if !s.is_finite() => {
                            Some("not a finite number")
                        }
                        Layer::Slope(s) if s < 0.0 => {
                            Some("a negative slope, where one is at least 0")
                        }
                        Layer::Bytes(_) | Layer::All | Layer::Slope(_) | Layer::Psnr(_) => None,
                    };
                    if let Some(wrong) = wrong {
                        return bad(format!("layer {i}'s target {l:?}: {wrong}"));
                    }
                }
            }
            Layers::SecondLife { rate } => {
                if !(rate.is_finite() && *rate > 0.0) {
                    return bad(format!("a rate of {rate}: finite and positive"));
                }
            }
        }
        // Table A.32 has each change cover a resolution, a component and a
        // layer, with REpoc at most 33 and CEpoc at most 16,384.
        for (i, pc) in self.progression_changes.iter().enumerate() {
            if pc.resolutions.start >= pc.resolutions.end
                || pc.components.start >= pc.components.end
                || pc.layer_end == 0
                || pc.resolutions.end > 33
                || pc.components.end > 16_384
            {
                return bad(format!(
                    "progression change {i}: resolutions {:?}, components {:?} and layers to {} \
                     hold no packet or pass Part 1's limits",
                    pc.resolutions, pc.components, pc.layer_end
                ));
            }
        }
        // A header holds one POC marker segment (T.800 A.6.6), of at most
        // 65,535 bytes, and a change takes at least 7 of them; the plan
        // holds an image of more than 256 components to its 9.
        if self.progression_changes.len() > MAX_PROGRESSION_CHANGES {
            return bad(format!(
                "{} progression changes: a POC marker segment holds at most \
                 {MAX_PROGRESSION_CHANGES}",
                self.progression_changes.len()
            ));
        }
        let styles = std::iter::once(self.block_style)
            .chain(self.components.iter().filter_map(|c| c.1.block_style));
        for style in styles {
            if !style.contains(BlockStyle::HT) {
                continue;
            }
            if style.bits() & !(BlockStyle::HT | BlockStyle::VERTICALLY_CAUSAL).bits() != 0 {
                return bad(
                    "HT code-blocks with a flag other than vertically causal contexts".to_owned(),
                );
            }
        }
        // A codestream uses one or the other (T.800 Table A.2, note c).
        if self.markers.contains(Markers::PPM) && self.markers.contains(Markers::PPT) {
            return bad("packed packet headers in both the main header (PPM) and the tile-part headers (PPT)".to_owned());
        }
        if let Some(mse) = self.quality_cap
            && !(mse.is_finite() && mse >= 0.0)
        {
            return bad(format!("a quality cap of {mse}: finite and not negative"));
        }
        if !(0.0..=1.0).contains(&self.weighting_strength) {
            return bad(format!(
                "a weighting strength of {}: 0 to 1",
                self.weighting_strength
            ));
        }
        if !(1.0 / 64.0..=64.0).contains(&self.alpha_weight) {
            return bad(format!(
                "an alpha weight of {}: 1/64 to 64",
                self.alpha_weight
            ));
        }
        for (i, (_, c)) in self.comments.iter().enumerate() {
            match c {
                Err(ch) => {
                    return bad(format!(
                        "comment {i}: {ch:?} is a character ISO/IEC 8859-15 does not have"
                    ));
                }
                Ok(c) if c.len() > MAX_COMMENT => {
                    return bad(format!(
                        "comment {i} of {} bytes: at most {MAX_COMMENT}",
                        c.len()
                    ));
                }
                _ => {}
            }
        }
        if let Some(roi) = &self.roi
            && let Some((w, h, m)) = &roi.mask
            && (*w as usize).checked_mul(*h as usize) != Some(m.len())
        {
            return bad(format!(
                "a region of interest mask of {} values for {w}x{h}",
                m.len()
            ));
        }
        if let Some((w, h)) = self.size
            && (w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE)
        {
            return bad(format!("a resize to {w}x{h}: 1 to {MAX_SIDE} a side"));
        }
        plan::check_together(self)
    }

    /// The comments' registrations and bytes, once [`check`](Self::check)
    /// has passed, but for empty ones: Lcom is 5 to 65,535 (T.800 Table
    /// A.43), so a COM marker segment holds Rcom and at least a byte of
    /// comment, and an empty comment has none to be written in.
    pub(crate) fn comment_list(&self) -> impl Iterator<Item = (u16, &[u8])> + '_ {
        self.comments
            .iter()
            .filter_map(|(r, c)| c.as_deref().ok().filter(|c| !c.is_empty()).map(|c| (*r, c)))
    }
}

fn check_blocks(who: &str, (w, h): (u32, u32)) -> Result<(), Error> {
    let pow2 = |v: u32| v.is_power_of_two() && (4..=1024).contains(&v);
    if !pow2(w) || !pow2(h) || w * h > 4096 {
        return Err(Error::InvalidParameter(format!(
            "{who} code-blocks of {w}x{h}: powers of two from 4 to 1024, at most 4096 samples"
        )));
    }
    Ok(())
}

fn check_precincts(who: &str, list: &[(u8, u8)]) -> Result<(), Error> {
    for (r, &(x, y)) in list.iter().enumerate() {
        let least = u8::from(r > 0);
        if x > 15 || y > 15 || x < least || y < least {
            return Err(Error::InvalidParameter(format!(
                "{who} precinct exponents ({x}, {y}) at resolution {r}: 0 to 15, at least 1 past \
                 the lowest resolution"
            )));
        }
    }
    Ok(())
}

fn check_quantisation(who: &str, q: &Quantisation) -> Result<(), Error> {
    if !(q.step.is_finite() && q.step > 0.0) || q.guard_bits > 7 {
        return Err(Error::InvalidParameter(format!(
            "{who} quantisation step {} and {} guard bits: a finite positive step, 0 to 7 guard \
             bits",
            q.step, q.guard_bits
        )));
    }
    Ok(())
}

/// The longest comment a COM marker segment holds: Lcom, at most 65,535,
/// counts itself and Rcom.
const MAX_COMMENT: usize = 65535 - 4;

/// The progression changes one POC marker segment holds (T.800 Table
/// A.32): Lpoc is at most 65,535 and counts itself, and a change takes 7
/// bytes, or 9 where the image has more than 256 components.
pub(crate) const MAX_PROGRESSION_CHANGES: usize = (65_535 - 2) / 7;
pub(crate) const MAX_WIDE_PROGRESSION_CHANGES: usize = (65_535 - 2) / 9;

impl EncodeParams {
    /// Whether an interleaved image whose last channel, `alpha`, is an alpha
    /// ([`alpha_channel`](super::prepare::alpha_channel)) is coded without
    /// it where it is opaque: asked for, and no channel a JP2 file's palette
    /// looks up or its header makes a colour.
    pub(super) fn drops_alpha(&self, alpha: usize) -> bool {
        self.drop_opaque_alpha
            && self
                .jp2
                .as_ref()
                .is_none_or(|jp2| !jp2.looks_up(alpha) && jp2.alpha_use(alpha + 1).drop)
    }

    /// These parameters less what they say of component `c` alone: the
    /// alpha an encode dropped for being opaque, which the image coded no
    /// longer has. Its own parameters, its registration offset, its place
    /// among a region of interest's components and a progression change
    /// that starts at it go; a region of interest left with no component
    /// goes with them.
    pub(crate) fn without_component(&self, c: usize) -> Self {
        let mut p = self.clone();
        p.components.retain(|&(i, _)| usize::from(i) != c);
        if p.registration.len() == c + 1 {
            p.registration.truncate(c);
        }
        p.progression_changes
            .retain(|change| usize::from(change.components.start) != c);
        if let Some(roi) = &mut p.roi
            && let Some(list) = &mut roi.components
        {
            list.retain(|&i| usize::from(i) != c);
            if list.is_empty() {
                p.roi = None;
            }
        }
        p
    }
}

/// An image to encode: rows of interleaved 8-bit samples.
///
/// Rows are `stride` bytes apart, and the image is at the reference grid's
/// origin unless [`offset`](Self::offset) places it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageRef<'a> {
    pub(crate) samples: &'a [u8],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    pub(crate) channels: u8,
    pub(crate) x0: u32,
    pub(crate) y0: u32,
}

impl<'a> ImageRef<'a> {
    /// An image of `channels` interleaved 8-bit channels, 1 to 16.
    ///
    /// One to four are grey, grey and alpha, RGB and RGBA; an image may have
    /// more.
    #[must_use]
    pub fn new(samples: &'a [u8], width: u32, height: u32, stride: usize, channels: u8) -> Self {
        Self {
            samples,
            width,
            height,
            stride,
            channels,
            x0: 0,
            y0: 0,
        }
    }

    /// The image area's origin on the reference grid: XOsiz and YOsiz (T.800
    /// B.2).
    ///
    /// A resize keeps the origin and changes the size.
    #[must_use]
    pub fn offset(mut self, x0: u32, y0: u32) -> Self {
        self.x0 = x0;
        self.y0 = y0;
        self
    }
}
