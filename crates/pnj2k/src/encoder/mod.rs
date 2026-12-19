//! Encodes images as codestreams using T.800 Annexes A to G.
//!
//! The encoder resolves parameters in [`plan`], applies DC level shift and
//! colour transform, then wavelet-transforms each tile-component. Tier-1
//! quantises and codes the coefficients. Rate allocation assigns coding
//! passes to quality layers using distortion-rate slopes and counts all
//! header bytes against the targets.
//!
//! The encoder uses the decoder's tile layout and progression walk, so
//! both use the same code-block geometry and packet order.

mod alloc;
pub(crate) mod block;
mod blocks;
mod forward;
pub(crate) mod ht;
pub(crate) mod jp2;
mod kernels;
mod mq;
pub(crate) mod packets;
mod params;
mod plan;
mod prepare;
mod roi;
mod samples;
mod source;
mod vector;
mod weights;
pub(crate) mod write;

pub use jp2::Jp2;
use params::Layers;
pub use params::{
    BlockStyle, ComponentParams, Content, EncodeParams, EncodeParamsBuilder, HtSets, ImageRef,
    Layer, Markers, Profile, ProgressionChange, Quantisation, QuantisationStyle, Roi,
    TileAllocation, TileParts, Tiles, Weighting,
};
pub use source::{ComponentRef, ComponentSamples, Components, ImageRef16};

use std::ops::ControlFlow;
use std::sync::Mutex;

use fearless_simd::Level;

use crate::codestream::{Rect, block_style};
use crate::executor::Executor;
use crate::tier2::{Packet, Walk};
use crate::tile::{
    Orient, Tile, TileParams, component_rect, items, precinct_counts, rect_at_level, subbands,
};
use crate::{Component, Error, Limits};
use block::PassOut;
use blocks::{Crew, Lane, Mode, Sink, Sweep};
use forward::{Forward, band_scale};
use plan::{Plan, Shape};
use samples::{Planes, Source};
use weights::{Gains, ICT_ENERGY, RCT_ENERGY};

/// The most samples per side the encoder takes from an interleaved image.
const MAX_SIDE: u32 = 1 << 15;

/// A subband's place and coding parameters.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Band {
    pub(crate) comp: u16,
    pub(crate) orient: Orient,
    /// Its decomposition level, from 1; LL's is the last level, and 0 where
    /// the component has none.
    pub(crate) level: u8,
    /// Its area on its own grid, as the decoder's layout has it.
    pub(crate) rect: Rect,
    /// Where its first sample lies in its tile-component's plane, as the
    /// transform left it.
    pub(crate) px: usize,
    pub(crate) py: usize,
    /// Its code-block grid: the first column and row, the size, and the
    /// first block's index.
    pub(crate) bx0: u32,
    pub(crate) by0: u32,
    pub(crate) bw: u32,
    pub(crate) bh: u32,
    pub(crate) blocks: u32,
    /// The code-block style.
    pub(crate) style: u8,
    /// Its component's region of interest shift (RGN's SPrgn), 0 for none.
    pub(crate) roi: u8,
    /// The quantisation step's exponent and mantissa (QCD), and the
    /// magnitude bit-planes they give with the guard bits (Mb).
    pub(crate) eps: u8,
    pub(crate) mant: u16,
    pub(crate) mb: u8,
    /// The image's weighted squared error a unit squared error in one of
    /// the band's quantised coefficients makes.
    pub(crate) weight: f64,
    /// The visual weight within `weight`, which the quality cap leaves out.
    pub(crate) visual: f64,
    /// The image's squared error, against the component's peak and
    /// unweighted, a unit squared error in one of the band's quantised
    /// coefficients makes: what PSNR targets are met in.
    pub(crate) plain: f64,
}

/// A coded code-block: where its codeword lies, and its hull.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Block {
    pub(crate) planes: u8,
    /// Its bit-planes before a region of interest's shift: those the
    /// band's Mb must hold.
    pub(crate) depth: u8,
    pub(crate) data: usize,
    /// Its first point in [`Coded::hull`], and how many it has.
    pub(crate) hull: u32,
    pub(crate) points: u8,
    /// The passes a layer of every pass sends of it: every pass it was
    /// coded with, where it is reversible. Where it is not, those to its
    /// hull's last point, the last pass that removes error, or under a
    /// quality cap the last above the cap: the passes after it remove none
    /// or add it, and no layer takes them.
    pub(crate) all: u8,
    /// The image's squared error it holds before any pass, as
    /// [`Point::removed`] measures it, where a layer has a PSNR target.
    pub(crate) initial: f32,
    /// Where its passes' lengths start in [`Coded::lens`], for code-blocks
    /// whose passes end codeword segments of their own.
    pub(crate) lens: u32,
}

/// A point of a code-block's distortion-rate hull: the passes up to it,
/// the bytes they take, and its slope as a 16-bit log.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Point {
    pub(crate) passes: u8,
    pub(crate) len: u32,
    pub(crate) slope: u16,
    /// The image's squared error the passes up to it remove, each
    /// component's against its peak, unweighted.
    pub(crate) removed: f32,
}

/// One tile, laid out and coded.
#[derive(Debug, Default)]
pub(crate) struct TileCoded {
    /// Its geometry as the decoder lays it out.
    pub(crate) layout: Tile,
    /// Its first band, block and precinct band in [`Coded`]'s lists, and
    /// its first packet slot in the allocator's.
    pub(crate) bands: usize,
    pub(crate) blocks: usize,
    pub(crate) precinct_bands: usize,
    pub(crate) slots: usize,
    /// Its packets in the order the progression gives them.
    pub(crate) packets: Vec<Packet>,
    /// Where each of its tile-parts' packets start in `packets`.
    pub(crate) parts: Vec<u32>,
}

impl TileCoded {
    /// Its layout, packets and tile-parts, for the next encode's tile in
    /// its place to lay out and fill again in the storage they hold, rather
    /// than allocate its own: a small texture's encode laid out a dozen
    /// lists a tile anew, every encode.
    fn lend(&mut self) -> (Tile, Vec<Packet>, Vec<u32>) {
        (
            std::mem::take(&mut self.layout),
            std::mem::take(&mut self.packets),
            std::mem::take(&mut self.parts),
        )
    }
}

/// Every code-block of an image, coded.
#[derive(Debug, Default)]
pub(crate) struct Coded {
    pub(crate) tiles: Vec<TileCoded>,
    pub(crate) bands: Vec<Band>,
    pub(crate) blocks: Vec<Block>,
    pub(crate) hull: Vec<Point>,
    pub(crate) data: Vec<u8>,
    /// For blocks whose passes end codeword segments of their own, the
    /// bytes each block's passes need, pass by pass from its first: its
    /// packets give the length of each codeword segment.
    pub(crate) lens: Vec<u32>,
    pub(crate) layers: u16,
    /// The guard bits of each component.
    pub(crate) guard_bits: Vec<u8>,
    /// Each tile's samples, every component's together.
    pub(crate) samples: Vec<u64>,
    /// Each component's region of interest shift, 0 for none.
    pub(crate) roi: Vec<u8>,
}

impl Coded {
    pub(crate) fn points(&self, b: &Block) -> &[Point] {
        &self.hull[b.hull as usize..b.hull as usize + usize::from(b.points)]
    }

    /// Tile `t`'s bands of component `c`, in the order of T.800 F.3.1 (the
    /// order QCD and QCC give steps in), and the first one's index.
    pub(crate) fn comp_bands(&self, t: usize, c: usize) -> (usize, &[Band]) {
        let tile = &self.tiles[t];
        let tc = tile.layout.comps[c];
        let first = tile.layout.resolutions[tc.res as usize].bands as usize;
        let n = 3 * usize::from(tc.levels) + 1;
        let start = tile.bands + first;
        (start, &self.bands[start..start + n])
    }
}

/// A quality layer's target, as the allocator meets it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Target {
    /// Bytes from the start of the output to the end of the layer.
    Bytes(u64),
    /// Every pass above a slope, as a 16-bit log.
    Slope(u16),
    /// Peak signal to noise ratio, in decibels.
    Psnr(f64),
    /// Every pass: of a reversible code-block, every pass coded, and of an
    /// irreversible one every pass to the last that removes error
    /// ([`Block::all`]).
    All,
}

impl Target {
    fn bytes(self) -> Option<u64> {
        match self {
            Target::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

/// What an encode made: each layer's target and size, for measurement.
///
/// Outside semantic versioning: it serves the repository's measurement
/// tools, behind the `unstable-measure` feature, and may change or go in
/// any release.
#[derive(Clone, Debug, Default)]
#[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
#[cfg_attr(
    not(feature = "unstable-measure"),
    expect(
        unreachable_pub,
        dead_code,
        reason = "exported, and read whole, only with the `unstable-measure` feature"
    )
)]
pub struct Report {
    /// Each layer's size target, cumulative from the codestream's start.
    ///
    /// `None` for a layer of every pass.
    pub targets: Vec<Option<u64>>,
    /// The bytes up to the end of each layer's packets.
    ///
    /// The last also counts EOC, so it is the codestream's length.
    pub ends: Vec<u64>,
    /// Each layer's slope threshold.
    pub thresholds: Vec<u16>,
    /// The components coded, after an opaque alpha was dropped.
    pub components: u16,
    /// Whether the colour transform was used.
    pub colour_transform: bool,
    /// The bytes of the packet length marker segments.
    pub plt_bytes: u64,
    /// The bytes before the first packet.
    pub header_bytes: u64,
}

/// An encoder: one per thread, keeping its working memory between images.
///
/// # Examples
///
/// ```
/// let pixels = vec![128u8; 16 * 16 * 3];
/// let image = pnj2k::ImageRef::new(&pixels, 16, 16, 16 * 3, 3);
/// let mut encoder = pnj2k::Encoder::new(pnj2k::EncodeParams::new());
/// let bytes = encoder.encode(&image)?;
/// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
/// assert_eq!(cs.info().levels, 5);
/// # Ok::<(), pnj2k::Error>(())
/// ```
pub struct Encoder {
    params: EncodeParams,
    prepared: prepare::Prepared,
    working: Working,
}

/// The parameters and the instruction set alone: the working memory is
/// megabytes of samples.
impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encoder")
            .field("params", &self.params)
            .field("level", &self.working.level)
            .finish_non_exhaustive()
    }
}

/// Reusable coding buffers, borrowed separately from the parameters and
/// the prepared image throughout an encode.
#[derive(Debug)]
struct Working {
    level: Level,
    /// The forward transform's working memory, one for each thread an
    /// encode has transformed components on.
    forwards: Vec<Mutex<Forward>>,
    /// The coders of code-blocks and their buffers, a set for each thread
    /// an encode has spread over.
    crew: Crew,
    /// Whether the encode keeps every pass: its one layer has no target.
    keeps_all: bool,
    /// Whether an HT block's one HT set is the one a layer of every pass
    /// takes: a reversible block's last, an irreversible one's where its
    /// error is least.
    keeps_last: bool,
    /// How many encodes coded their HT blocks for a threshold the
    /// allocation did not come to, and then again ([`Skip::held`]); and
    /// whether none is to be coded as its last set alone for a size
    /// ([`Skip::fits`]), or as one set on trust ([`Skip::trust`]).
    #[cfg(test)]
    recoded: u32,
    #[cfg(test)]
    no_fit: bool,
    #[cfg(test)]
    no_trust: bool,
    /// The planes of the tile being coded.
    planes: Planes,
    coded: Coded,
    /// What the last layout was laid out from ([`Laid`]).
    laid: Laid,
    walk: Walk,
    /// For each component a region of interest applies to, the current
    /// tile's mask of the coefficients it needs.
    roi_masks: Vec<Vec<bool>>,
    /// How many of a region's rectangles cover each sample of the
    /// tile-component being masked.
    roi_counts: Vec<u32>,
    alloc: alloc::Allocator,
    /// Bytes of hull segments coded so far by their slope, for the bound on
    /// the last layer's threshold.
    forecast: Vec<u64>,
    /// The same of a tile's HT code-blocks as their sets are estimated,
    /// before any is coded; and every block's estimated hull, the passes
    /// and the slope of each point, with where each block's begin, in the
    /// order the blocks are coded.
    estimate: Vec<u64>,
    sketches: Vec<(u8, u16)>,
    sketch_at: Vec<u32>,
    /// The bands of the tile being coded that have code-blocks, a lane
    /// each, as [`Working::code_tile`] lists them.
    lanes: Vec<Lane>,
    /// What [`Working::set_guard_bits`] works the guard bits out in.
    guards: Guards,
    /// The codestream of a second try, where an encode makes two.
    spare: Vec<u8>,
    /// What the last encode made.
    report: Report,
    /// For the tests: the most bytes the tiles' layouts and the threads'
    /// working memory may come to, in place of what the image allows; and
    /// what the last encode counted of each.
    #[cfg(test)]
    most_laid: Option<u64>,
    #[cfg(test)]
    counted: (u64, u64),
}

/// What the last layout was laid out from, and what it made that an encode
/// changes: an encode of the same plan, layers and weights, as a
/// texture's of the size and channels of the last is, takes the tiles'
/// layouts, packets and tile-parts as they are ([`Working::layout`]),
/// which nothing after the layout changes, the bands as they were made
/// (the guard bits and a region of interest's shift change them), and
/// the blocks new. The bands' copy is what it adds to the layouts' memory,
/// at most half a megabyte ([`LAID_BANDS`] bands), and an encode counts it
/// with them while it is held ([`Working::count_threads`]): it is kept
/// only where the layouts, the copy and what the encode's threads reserve
/// fit what the image allows together, so that an encode taken without
/// it is taken, a tight allowance leaving none.
#[derive(Debug, Default)]
struct Laid {
    /// Whether it holds a layout and its bands' copy: none past one that
    /// failed, one of more bands or one whose copy did not fit.
    valid: bool,
    plan: Option<Plan>,
    layers: u16,
    /// The most bytes the layouts were allowed.
    most: u64,
    weights: Weights,
    bands: Vec<Band>,
    blocks: usize,
    /// The layouts' bytes, as counted.
    bytes: u64,
}

/// What a layout reads of the parameters beyond the plan: the profile, the
/// tile-parts and the weights of the bands, the floating point ones as
/// their bits.
type Weights = (
    Profile,
    TileParts,
    Content,
    Weighting,
    u64,
    u64,
    Option<[u64; 5]>,
);

/// The most bands of a layout [`Laid`] keeps.
const LAID_BANDS: usize = 1 << 12;

impl Laid {
    /// The bytes of the bands' copy it holds, as the layouts' are counted.
    fn held(&self) -> u64 {
        if self.valid {
            items::<Band>(self.bands.len() as u64)
        } else {
            0
        }
    }

    /// Holds no layout, and lets the bands' copy go.
    fn forget(&mut self) {
        self.valid = false;
        self.bands = Vec::new();
    }

    /// What a layout reads of `params` beyond the plan.
    fn weights(params: &EncodeParams) -> Weights {
        (
            params.profile,
            params.tile_parts,
            params.content,
            params.weighting,
            params.weighting_strength.to_bits(),
            params.alpha_weight.to_bits(),
            params.chroma_weights.map(|w| w.map(f64::to_bits)),
        )
    }

    /// Whether it holds the layout of `plan` with `layers` layers, of at
    /// most `most` bytes, under `weights`.
    fn holds(&self, plan: &Plan, layers: u16, most: u64, weights: Weights) -> bool {
        self.valid
            && self.layers == layers
            && self.most == most
            && self.weights == weights
            && self.plan.as_ref() == Some(plan)
    }
}

/// The lists [`Working::set_guard_bits`] works in, kept from encode to
/// encode as the bands they are worked out from are: each component's
/// group, where each component's bands start in `most`, the most
/// bit-planes of each band of a group, and each group's guard bits.
#[derive(Debug, Default)]
struct Guards {
    group: Vec<usize>,
    at: Vec<usize>,
    most: Vec<u8>,
    guard: Vec<u8>,
}

impl Encoder {
    /// An encoder for `params`, at the best instruction set level the CPU
    /// has.
    #[must_use]
    pub fn new(params: EncodeParams) -> Self {
        Self {
            params,
            prepared: prepare::Prepared::default(),
            working: Working {
                level: Level::new(),
                forwards: Vec::new(),
                crew: Crew::default(),
                keeps_all: false,
                keeps_last: false,
                #[cfg(test)]
                recoded: 0,
                #[cfg(test)]
                no_fit: false,
                #[cfg(test)]
                no_trust: false,
                planes: Planes::default(),
                coded: Coded::default(),
                laid: Laid::default(),
                walk: Walk::default(),
                roi_masks: Vec::new(),
                roi_counts: Vec::new(),
                alloc: alloc::Allocator::default(),
                forecast: Vec::new(),
                estimate: Vec::new(),
                sketches: Vec::new(),
                sketch_at: Vec::new(),
                lanes: Vec::new(),
                guards: Guards::default(),
                spare: Vec::new(),
                report: Report::default(),
                #[cfg(test)]
                most_laid: None,
                #[cfg(test)]
                counted: (0, 0),
            },
        }
    }

    /// The parameters.
    #[must_use]
    pub fn params(&self) -> &EncodeParams {
        &self.params
    }

    /// Replaces the parameters, keeping the working memory.
    pub fn set_params(&mut self, params: EncodeParams) {
        self.params = params;
    }

    /// Encodes interleaved 8-bit pixels, and returns the file's bytes.
    ///
    /// You get a raw codestream, or a JP2 file if the parameters ask for one
    /// ([`EncodeParamsBuilder::jp2`]). To reuse a buffer from one encode to the
    /// next, use [`encode_into`](Self::encode_into).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] for an image or a size that cannot be encoded:
    ///
    /// - an image of no samples, of more than 32,768 a side, or of no channels or
    ///   more than 16;
    /// - a buffer too short for the image's rows, or a stride whose rows no buffer
    ///   can hold;
    /// - a size to resize to of no samples, of more than 32,768 a side, or of more
    ///   pixels than 64 times the image's and 2048 by 2048 together, or whose
    ///   working buffer the address space cannot hold;
    /// - coded data longer than one tile-part can hold, 4 GiB.
    ///
    /// [`Error::InvalidParameter`] for parameters that do not suit this image. The
    /// message names which. ([`EncodeParamsBuilder::build`] has already checked
    /// each parameter's own range.) They are refused where:
    ///
    /// - they break Part 1's limits with this image, or do not fit it;
    /// - an image placed by [`ImageRef::offset`] has its far corner, after any
    ///   resize, past 2^32 - 1 (T.800 Table A.9);
    /// - they ask for [far more memory or work](#the-allowance) than the image is
    ///   worth.
    ///
    /// [`Error::OutOfMemory`] where the system refuses memory for the working
    /// planes, the transform, a resize, a region of interest's masks, the tiles'
    /// layouts or the largest code-block. The working planes of the largest images
    /// do not fit in a 32-bit address space.
    ///
    /// # The allowance
    ///
    /// Some parameters, such as tiny code-blocks or precincts, cost far more than
    /// the image itself. An encode refuses them past these bounds:
    ///
    /// | What | At most |
    /// |---|---|
    /// | Packets, or resolutions and subbands | 4 for each sample, and 2^20 more |
    /// | Steps of ordering the tiles' packets, one for each progression change and each resolution of each tile | 16 for each sample, and 2^24 more |
    /// | Memory for tile layouts: code-blocks, precincts and tag trees, with what [threads](Self::on) reserve | 16 bytes for each sample, and 64 MiB more |
    /// | Times that a code-block or a packet is sized to fill the layers | 16 for each sample, and 2^24 more |
    /// | A region of interest's rectangles, over the tile-components it applies to | 16 for each sample, and 2^24 more |
    pub fn encode(&mut self, image: &ImageRef<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes `image` into `out`, replacing what it holds and reusing its
    /// allocation.
    ///
    /// # Errors
    ///
    /// As [`encode`](Self::encode), leaving `out` empty.
    pub fn encode_into(&mut self, image: &ImageRef<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        self.interleaved(image, None, out)
    }

    /// [`encode_into`](Self::encode_into), spread over `executor`'s threads
    /// where one is given.
    fn interleaved(
        &mut self,
        image: &ImageRef<'_>,
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let Self {
            params,
            prepared,
            working,
        } = self;
        let result = check(image).and_then(|()| {
            prepared.run(working.level, image, params).and_then(|()| {
                // The far corner of the image as coded, after any resize.
                let (x1, y1) = source::far(image.x0, image.y0, prepared.width, prepared.height)?;
                let shape = Shape {
                    x0: image.x0,
                    y0: image.y0,
                    x1,
                    y1,
                    comps: vec![
                        Component {
                            precision: 8,
                            signed: false,
                            dx: 1,
                            dy: 1,
                        };
                        usize::from(prepared.channels)
                    ],
                };
                let raw = u64::from(prepared.width)
                    * u64::from(prepared.height)
                    * u64::from(prepared.given_channels);
                let dropped = prepared.channels < prepared.given_channels;
                let src = Source::Interleaved(prepared.pixels(image));
                working.encode_source(src, &shape, raw, dropped, params, executor, out)
            })
        });
        if result.is_err() {
            out.clear();
        }
        result
    }

    /// Encodes separate planes, each with its own size, depth and sign, and returns
    /// the file's bytes.
    ///
    /// Use it for images that interleaved pixels cannot hold: subsampled, signed or
    /// deeper than 16 bits. It does not have the limits of 16 channels and 32,768
    /// samples a side that interleaved pixels have.
    ///
    /// Some options are for interleaved 8-bit images only.
    /// [`EncodeParamsBuilder::resize`] and [`EncodeParamsBuilder::fill_transparent`]
    /// are refused with [`Error::InvalidParameter`], and
    /// [`EncodeParamsBuilder::drop_opaque_alpha`] does nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use pnj2k::encode::{ComponentRef, Components};
    /// use pnj2k::{EncodeParams, Encoder};
    ///
    /// // A 12-bit image with a chroma-like second component at half the
    /// // first's resolution across and down.
    /// let full: Vec<u16> = (0..16 * 16).map(|i| (i * 13 % 4096) as u16).collect();
    /// let half: Vec<u16> = (0..8 * 8).map(|i| (i * 51 % 4096) as u16).collect();
    /// let comps = [
    ///     ComponentRef::new(&full[..], 16, 16, 16).precision(12, false),
    ///     ComponentRef::new(&half[..], 8, 8, 8)
    ///         .precision(12, false)
    ///         .subsampling(2, 2),
    /// ];
    /// let image = Components::new(16, 16, &comps);
    /// let params = EncodeParams::builder().reversible(true).build()?;
    /// let bytes = Encoder::new(params).encode_components(&image)?;
    /// let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict)?;
    /// assert_eq!(cs.components()[1].dx, 2);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] for:
    ///
    /// - an image of no samples;
    /// - a buffer too short for its component, or a stride shorter than a row or
    ///   whose rows no buffer can hold;
    /// - a sample outside its component's precision;
    /// - coded data longer than one tile-part can hold, 4 GiB.
    ///
    /// [`Error::InvalidParameter`] for:
    ///
    /// - no components, or more than 16,384;
    /// - a component's precision, subsampling or dimensions out of range;
    /// - an image's far corner past 2^32 - 1;
    /// - parameters outside Part 1's limits, or that do not fit the image.
    pub fn encode_components(&mut self, image: &Components<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode_components_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes the planar image `image` into `out`, replacing what it holds
    /// and reusing its allocation.
    ///
    /// # Errors
    ///
    /// As [`encode_components`](Self::encode_components), leaving `out`
    /// empty.
    pub fn encode_components_into(
        &mut self,
        image: &Components<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.planar(image, None, out)
    }

    /// [`encode_components_into`](Self::encode_components_into), spread
    /// over `executor`'s threads where one is given.
    fn planar(
        &mut self,
        image: &Components<'_>,
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let Self {
            params, working, ..
        } = self;
        let result = image.check().and_then(|()| {
            if params.size.is_some() || params.fill_transparent {
                return Err(Error::InvalidParameter(
                    "a resize or a fill under alpha of a planar image: interleaved 8-bit images \
                         only"
                        .to_owned(),
                ));
            }
            let (x1, y1) = image.far()?;
            let shape = Shape {
                x0: image.x0,
                y0: image.y0,
                x1,
                y1,
                comps: image
                    .comps
                    .iter()
                    .map(|c| Component {
                        precision: c.precision,
                        signed: c.signed,
                        dx: c.dx,
                        dy: c.dy,
                    })
                    .collect(),
            };
            let raw = image
                .comps
                .iter()
                .map(|c| {
                    u64::from(c.width) * u64::from(c.height) * u64::from(c.precision.div_ceil(8))
                })
                .sum();
            let src = Source::Planar(image, params.flip_rows);
            working.encode_source(src, &shape, raw, false, params, executor, out)
        });
        if result.is_err() {
            out.clear();
        }
        result
    }

    /// Encodes interleaved 16-bit samples, and returns the file's bytes.
    ///
    /// Use it for images of 9 to 16 bits a channel. Set the precision on the
    /// [`ImageRef16`]. Each channel becomes one component, coded as
    /// [`encode_components`](Self::encode_components) codes a plane.
    ///
    /// Some options are for 8-bit images only. [`EncodeParamsBuilder::resize`] and
    /// [`EncodeParamsBuilder::fill_transparent`] are refused with
    /// [`Error::InvalidParameter`], and [`EncodeParamsBuilder::drop_opaque_alpha`]
    /// does nothing.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] for:
    ///
    /// - an image of no samples, or of no channels or more than 16;
    /// - a buffer too short for its rows, or a stride shorter than a row or whose
    ///   rows no buffer can hold;
    /// - a sample outside the image's precision;
    /// - coded data longer than one tile-part can hold, 4 GiB.
    ///
    /// [`Error::InvalidParameter`] for a precision that is not 1 to 16 bits, an
    /// image's far corner past 2^32 - 1, or parameters outside Part 1's limits or
    /// that do not fit the image.
    pub fn encode16(&mut self, image: &ImageRef16<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode16_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes `image` into `out`, replacing what it holds and reusing its
    /// allocation.
    ///
    /// # Errors
    ///
    /// As [`encode16`](Self::encode16), leaving `out` empty.
    pub fn encode16_into(
        &mut self,
        image: &ImageRef16<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.sixteen(image, None, out)
    }

    /// [`encode16_into`](Self::encode16_into), spread over `executor`'s
    /// threads where one is given.
    fn sixteen(
        &mut self,
        image: &ImageRef16<'_>,
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let (width, height, x0, y0) = image.area();
        let (channels, n) = image.components().inspect_err(|_| out.clear())?;
        let planar = Components::new(width, height, &channels[..n]).offset(x0, y0);
        self.planar(&planar, executor, out)
    }

    /// Spreads the encoder's work over the threads of `executor`.
    ///
    /// Call the same encode methods on what it returns:
    /// `encoder.on(&threads).encode(&image)`. The bytes are the same as on one
    /// thread. This helps with one large image. To encode many images, use an
    /// encoder on each thread.
    ///
    /// The executor may be a [`ScopedThreads`](crate::encode::ScopedThreads), which
    /// starts threads for each encode, a rayon pool with the `parallel` feature, or
    /// any [`Executor`]. The library starts no threads of its own.
    ///
    /// # Examples
    ///
    /// ```
    /// use pnj2k::encode::ScopedThreads;
    /// use pnj2k::{EncodeParams, Encoder, ImageRef};
    ///
    /// let pixels: Vec<u8> = (0..512 * 512 * 3).map(|i| (i % 251) as u8).collect();
    /// let image = ImageRef::new(&pixels, 512, 512, 512 * 3, 3);
    /// let mut encoder = Encoder::new(EncodeParams::second_life());
    /// let threads = ScopedThreads::new(4);
    /// let bytes = encoder.on(&threads).encode(&image)?;
    /// assert_eq!(bytes, encoder.encode(&image)?);
    /// # Ok::<(), pnj2k::Error>(())
    /// ```
    ///
    /// # What runs where
    ///
    /// | On the threads | On the calling thread |
    /// |---|---|
    /// | Reading rows in, and the colour transform | Resizing, and filling under alpha |
    /// | Each component's wavelet | Choosing what goes in each layer |
    /// | Quantising and coding the code-blocks | Writing the codestream |
    ///
    /// Each step uses as many threads as it has work for. A small tile is encoded
    /// on the calling thread alone.
    ///
    /// # Memory
    ///
    /// The encoder keeps, for each thread it has used, a block coder, and working
    /// memory for the wavelet as large as a component. What the threads past the
    /// first reserve counts against what the image allows its tile layouts: 16
    /// bytes a sample and 64 MiB, as [`encode`](Self::encode) says. They
    /// reserve:
    ///
    /// - for each thread that codes, the largest code-block's magnitudes: 4 bytes a
    ///   sample, or 12 under a region of interest or past 16 bits;
    /// - for each thread that transforms, the wavelet's working memory.
    ///
    /// This matters only for unusual parameters. Under the Second Life preset,
    /// sixteen threads add 8 MiB to a megapixel texture's 0.1 MiB of layouts, of
    /// 112 MiB allowed. An encode whose layouts come near the allowance may be
    /// refused on many threads, with [`Error::InvalidParameter`], though one thread
    /// would take it.
    #[must_use]
    pub fn on<'a>(&'a mut self, executor: &'a dyn Executor) -> Threaded<'a> {
        Threaded {
            encoder: self,
            executor,
        }
    }

    /// What the last encode made. Outside semantic versioning, as
    /// [`Report`] is.
    #[cfg(feature = "unstable-measure")]
    #[cfg_attr(docsrs, doc(cfg(feature = "unstable-measure")))]
    #[must_use]
    pub fn report(&self) -> &Report {
        &self.working.report
    }
}

/// An [`Encoder`] with its encodes spread over an executor's threads:
/// what [`Encoder::on`] gives.
///
/// Each method is the encoder's own of the same name, and gives the same
/// bytes or the same error, but for an encode that its threads' working
/// memory takes past what its image allows, which is refused.
pub struct Threaded<'a> {
    encoder: &'a mut Encoder,
    executor: &'a dyn Executor,
}

impl std::fmt::Debug for Threaded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Threaded")
            .field("encoder", &self.encoder)
            .field("threads", &self.executor.threads())
            .finish()
    }
}

impl Threaded<'_> {
    /// Encodes `image` as a codestream, as [`Encoder::encode`] does.
    ///
    /// # Errors
    ///
    /// As [`Encoder::encode`]; and [`Error::InvalidParameter`] where
    /// what the threads reserve, counted with the tile layouts, passes
    /// what the image allows those ([`Encoder::on`]),
    /// [`Error::OutOfMemory`] where the system refuses a thread the
    /// memory it reserves, or [`Error::InvalidRequest`] where the executor
    /// returns with a job not run to its end.
    pub fn encode(&mut self, image: &ImageRef<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes `image` into `out`, as [`Encoder::encode_into`] does.
    ///
    /// # Errors
    ///
    /// As [`encode`](Self::encode), leaving `out` empty.
    pub fn encode_into(&mut self, image: &ImageRef<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        self.encoder.interleaved(image, Some(self.executor), out)
    }

    /// Encodes the planar image `image` as a codestream, as
    /// [`Encoder::encode_components`] does.
    ///
    /// # Errors
    ///
    /// As [`Encoder::encode_components`], and as [`encode`](Self::encode)
    /// adds.
    pub fn encode_components(&mut self, image: &Components<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode_components_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes the planar image `image` into `out`, as
    /// [`Encoder::encode_components_into`] does.
    ///
    /// # Errors
    ///
    /// As [`encode_components`](Self::encode_components), leaving `out`
    /// empty.
    pub fn encode_components_into(
        &mut self,
        image: &Components<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.encoder.planar(image, Some(self.executor), out)
    }

    /// Encodes `image`, rows of interleaved 16-bit samples, as a
    /// codestream, as [`Encoder::encode16`] does.
    ///
    /// # Errors
    ///
    /// As [`Encoder::encode16`], and as [`encode`](Self::encode) adds.
    pub fn encode16(&mut self, image: &ImageRef16<'_>) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.encode16_into(image, &mut out)?;
        Ok(out)
    }

    /// Encodes `image` into `out`, as [`Encoder::encode16_into`] does.
    ///
    /// # Errors
    ///
    /// As [`encode16`](Self::encode16), leaving `out` empty.
    pub fn encode16_into(
        &mut self,
        image: &ImageRef16<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.encoder.sixteen(image, Some(self.executor), out)
    }
}

impl Working {
    /// Encodes `src`, of `shape` and `raw` bytes as handed in, an opaque
    /// alpha channel of it dropped where `dropped`, spread over
    /// `executor`'s threads where one is given.
    #[expect(
        clippy::too_many_arguments,
        reason = "an image as either kind of encode hands it in, and where the encode runs"
    )]
    fn encode_source(
        &mut self,
        src: Source<'_>,
        shape: &Shape,
        raw: u64,
        dropped: bool,
        params: &EncodeParams,
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // What the parameters say of an alpha dropped for being opaque they
        // say of no component: the image is coded without it, where it
        // would otherwise be refused or taken by what its pixels hold.
        let without_alpha;
        let params = if dropped {
            without_alpha = params.without_component(shape.comps.len());
            &without_alpha
        } else {
            params
        };
        let plan = Plan::new(params, shape, None)?;
        // A JP2 file's boxes, checked before anything is coded.
        let boxes = params
            .jp2
            .as_ref()
            .map(|jp2| jp2.boxes(&plan.siz, dropped))
            .transpose()?;
        if params.content == Content::Normal
            && params.colour_transform.is_none()
            && plan.comps[0].style.reversible
            && Plan::new(params, shape, Some(true)).is_ok()
        {
            self.encode_normal_map(src, shape, raw, params, executor, out)?;
        } else {
            self.code(src, raw, params, &plan, false, executor, out)?;
        }
        if let Some(mut boxes) = boxes {
            jp2::codestream_box(&mut boxes, out.len() as u64);
            out.splice(0..0, boxes);
        }
        Ok(())
    }

    /// Chooses whether to use the RCT for a lossless normal map.
    /// Images above [`RCT_BOTH_SAMPLES`] use estimates of the first three
    /// components' coded bits after the wavelet transform. If the estimates
    /// are within [`RCT_MARGIN`], or the image is smaller, both versions are
    /// encoded and the smaller file is kept. The RCT is disabled if its
    /// coefficients need more bit-planes than the codestream can describe.
    fn encode_normal_map(
        &mut self,
        src: Source<'_>,
        shape: &Shape,
        raw: u64,
        params: &EncodeParams,
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let on = Plan::new(params, shape, Some(true))?;
        let off = Plan::new(params, shape, Some(false))?;
        let one_tile = on.siz.tiles() == 1;
        let area = u64::from(shape.x1 - shape.x0) * u64::from(shape.y1 - shape.y0);
        let mut both = true;
        let coded_on = if area > RCT_BOTH_SAMPLES {
            // What the parameters ask of the image is refused before
            // either estimate reads and transforms it: the plans differ
            // in the colour transform alone, and are laid out alike.
            self.admit(raw, params, &on, executor)?;
            let bits_off = self.estimate(src, &off, executor)?;
            let bits_on = self.estimate(src, &on, executor)?;
            if bits_on.abs_diff(bits_off) as f64 > RCT_MARGIN * bits_on.min(bits_off) as f64 {
                if bits_on > bits_off {
                    return self.code(src, raw, params, &off, false, executor, out);
                }
                both = false;
            }
            // One tile's planes still hold the last estimate's.
            self.code(src, raw, params, &on, one_tile, executor, out)
        } else {
            self.code(src, raw, params, &on, false, executor, out)
        };
        match coded_on {
            Ok(()) if !both => return Ok(()),
            Ok(()) => {}
            // Coefficients the transform leaves too many bit-planes for the
            // guard bits a codestream carries, which those of the
            // components themselves may not need: the image codes as it
            // is, as with the transform turned off.
            Err(Error::InvalidParameter(_)) => {
                return self.code(src, raw, params, &off, false, executor, out);
            }
            Err(e) => return Err(e),
        }
        let first = std::mem::take(&mut self.report);
        let mut spare = std::mem::take(&mut self.spare);
        // Where it has too much coded data for a tile-part, the transform
        // stays on.
        let coded_off = self.code(src, raw, params, &off, false, executor, &mut spare);
        if coded_off.is_ok() && spare.len() < out.len() {
            out.clear();
            out.extend_from_slice(&spare);
        } else {
            self.report = first;
        }
        self.spare = spare;
        Ok(())
    }

    /// Reads the tile whose tile-components are `rects` from `src` into
    /// the planes, level shifted and through the colour transform, and
    /// transforms each plane by its wavelet: both over `executor`'s
    /// threads where one is given.
    fn transform(
        &mut self,
        src: Source<'_>,
        plan: &Plan,
        rects: &[Rect],
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        self.planes.fill(self.level, src, plan, rects, executor)?;
        self.planes
            .transform(self.level, &mut self.forwards, plan, rects, executor)
    }

    /// Transforms every tile of `src` under `plan` and estimates the bits
    /// of its first three components, leaving the last tile's planes. The
    /// tiles are those [`admit`](Self::admit) laid out, for a plan of
    /// `plan`'s geometry.
    fn estimate(
        &mut self,
        src: Source<'_>,
        plan: &Plan,
        executor: Option<&dyn Executor>,
    ) -> Result<u64, Error> {
        let mut bits = 0;
        for t in 0..self.coded.tiles.len() {
            let rects = comp_rects(&self.coded.tiles[t].layout);
            self.transform(src, plan, &rects, executor)?;
            bits += self.planes.rct_estimate(plan.comps[0].kind);
        }
        Ok(bits)
    }

    /// Counts, for the tests, an encode whose HT blocks were coded again
    /// ([`Skip::held`]).
    #[cfg(test)]
    fn coded_again(&mut self) {
        self.recoded += 1;
    }

    /// Transforms and codes every tile of `src` under `plan`, lays out the
    /// layers and writes the codestream into `out`. Where `transformed`,
    /// the image is one tile and the planes already hold it transformed.
    #[expect(
        clippy::too_many_arguments,
        reason = "an encode's image and parameters, and where it runs"
    )]
    fn code(
        &mut self,
        src: Source<'_>,
        raw: u64,
        params: &EncodeParams,
        plan: &Plan,
        transformed: bool,
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let targets = self.admit(raw, params, plan, executor)?;
        let layers = targets.len() as u16;
        // Every pass is kept where the one layer takes every pass; and an
        // HT block written with one HT set takes the set the last layer
        // leaves it, the one a layer of every pass takes where any does,
        // which leaves every later layer nothing to add.
        self.keeps_all = targets == [Target::All];
        self.keeps_last = params.ht_sets == HtSets::Single && targets.contains(&Target::All);
        self.roi_shifts(src, params, plan, executor)?;
        // The largest layer's size bounds what any layer can take, where
        // every layer is a size (skip_budget); a layer of every pass, a
        // PSNR or a slope takes the bound away. Below 64 KB the budget is
        // left alone: skipping saves little there, and the fill after each
        // layer's search may want points far below its threshold. The
        // quality cap ends each block's hull but skips nothing: a plane's
        // slope, taken over its passes, is no guide to the slopes of the
        // passes at the cap.
        if params.allocation == TileAllocation::PerTile && self.coded.tiles.len() > 1 {
            return self.code_per_tile(src, params, plan, &targets, executor, out);
        }
        let budget = skip_budget(&targets, params);
        let psnr = targets.iter().any(|t| matches!(t, Target::Psnr(_)));
        let mut skip = Skip::new(&targets, params, true);
        // One tile can be allocated, looked at, and its blocks coded
        // again: so it can be coded as its estimate says, each block as
        // the one set a layer is expected to take, and the threshold the
        // allocation comes to held against the one expected. The tiles of
        // several are each estimated against a share of the size, and
        // allocated together.
        let one = self.coded.tiles.len() == 1;
        #[cfg(test)]
        let (may_fit, trust) = (one && !self.no_fit, one && !self.no_trust);
        #[cfg(not(test))]
        let (may_fit, trust) = (one, one);
        skip.may_fit = may_fit;
        skip.trust |= trust;
        let done = loop {
            // Only a budget reads the forecast: 32 KiB to zero is a
            // fifth of a microsecond, of a small texture's sixty.
            self.forecast.clear();
            if budget.is_some() {
                self.forecast.resize(FORECAST_BUCKETS, 0);
            }
            for t in 0..self.coded.tiles.len() {
                let rects = comp_rects(&self.coded.tiles[t].layout);
                if !transformed || params.roi.is_some() {
                    self.transform(src, plan, &rects, executor)?;
                }
                self.roi_masks(params, plan, &rects)?;
                self.code_tile(
                    plan,
                    t,
                    &rects,
                    budget,
                    params.quality_cap,
                    &mut skip,
                    true,
                    psnr,
                    executor,
                )?;
            }
            self.set_guard_bits(plan)?;
            let header = write::Header {
                plan,
                comments: params.comment_list().collect(),
                layers,
                tlm: params.markers.contains(Markers::TLM),
                ppt: params.markers.contains(Markers::PPT),
                ht_sets: layers > 1 && params.ht_sets == HtSets::Multiple,
            };
            let done = self
                .alloc
                .run(&self.coded, &targets, params, &header, out)?;
            if skip.held(done.last) {
                break done;
            }
            // The estimate said the size takes every pass, and each HT
            // block was coded as the one set a layer of every pass takes,
            // or it said where the threshold would come, and each was coded
            // as the one set that chooses; and the allocation says
            // otherwise. The blocks are coded again, every set of each: an
            // estimate that far out is no guide to which of them a layer
            // will take.
            skip = Skip::new(&targets, params, true);
            skip.sets = false;
            self.coded.data.clear();
            self.coded.hull.clear();
            self.coded.lens.clear();
            #[cfg(test)]
            self.coded_again();
        };
        self.report = Report {
            targets: targets.iter().map(|t| t.bytes()).collect(),
            ends: done.ends,
            thresholds: done.thresholds,
            components: plan.comps.len() as u16,
            colour_transform: plan.mct,
            plt_bytes: done.plt_bytes,
            header_bytes: done.header_bytes,
        };
        Ok(())
    }

    /// Codes and writes one tile at a time, each tile meeting alone its
    /// area's share of what each byte target leaves after the tiles before
    /// it, so that only one tile's samples and codewords are held. The
    /// main header's quantisation needs every
    /// tile's bit-planes before any tile is written, so each tile is
    /// transformed twice: once to count its code-blocks' bit-planes, and
    /// once to code it.
    fn code_per_tile(
        &mut self,
        src: Source<'_>,
        params: &EncodeParams,
        plan: &Plan,
        targets: &[Target],
        executor: Option<&dyn Executor>,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let tiles = self.coded.tiles.len();
        let psnr = targets.iter().any(|t| matches!(t, Target::Psnr(_)));
        let mut skip = Skip::default();
        for t in 0..tiles {
            let rects = comp_rects(&self.coded.tiles[t].layout);
            self.transform(src, plan, &rects, executor)?;
            self.roi_masks(params, plan, &rects)?;
            self.code_tile(
                plan, t, &rects, None, None, &mut skip, false, false, executor,
            )?;
        }
        self.set_guard_bits(plan)?;
        let layers = targets.len() as u16;
        let header = write::Header {
            plan,
            comments: params.comment_list().collect(),
            layers,
            tlm: params.markers.contains(Markers::TLM),
            ppt: params.markers.contains(Markers::PPT),
            ht_sets: layers > 1 && params.ht_sets == HtSets::Multiple,
        };
        out.clear();
        self.alloc.start(params);
        let tlm_at = write::main_header(out, &header, &self.coded, true);
        let main = out.len() as u64;
        let area = |t: usize| plan.tile_rect(t as u32).area();
        // What the tiles not yet written take at the least, and their area.
        let least: Vec<(u64, u64)> = (0..tiles)
            .map(|t| self.alloc.least(&self.coded, t))
            .collect();
        let (mut fixed, mut per_layer) = least
            .iter()
            .fold((0, 0), |(f, p), &(tf, tp)| (f + tf, p + tp));
        let mut left: u64 = (0..tiles).map(area).sum();
        let last = targets.len() - 1;
        let mut ends = vec![main; targets.len()];
        let mut thresholds = vec![0; targets.len()];
        let (mut plt_bytes, mut header_bytes) = (0, 0);
        let mut psots = Vec::new();
        for t in 0..tiles {
            // What each byte target leaves the tiles from this one on: past
            // the main header, the PLM and PPM segments the tiles before
            // add to it and the bytes they took, and the end of codestream
            // marker after the last layer. The tile takes the least it can,
            // and its area's share of what that leaves past the least the
            // tiles after it can take: so a tile whose headers and empty
            // packets come to more than its area's share, as a small or an
            // edge tile's may, has them, and one that takes less than it
            // was given leaves the rest to the tiles after it.
            let share = area(t) as f64 / left as f64;
            left -= area(t);
            let before = self.alloc.main_bytes() as u64;
            let (own, own_layer) = least[t];
            let tile_targets: Vec<Target> = targets
                .iter()
                .enumerate()
                .map(|(l, target)| match *target {
                    Target::Bytes(b) => {
                        let eoc = if l == last { 2 } else { 0 };
                        let room = b.saturating_sub(ends[l] + before + eoc);
                        let layers = l as u64 + 1;
                        let spare = room.saturating_sub(fixed + layers * per_layer);
                        Target::Bytes(own + layers * own_layer + (spare as f64 * share) as u64)
                    }
                    other => other,
                })
                .collect();
            fixed -= own;
            per_layer -= own_layer;
            let budget = skip_budget(&tile_targets, params);
            self.forecast.clear();
            if budget.is_some() {
                self.forecast.resize(FORECAST_BUCKETS, 0);
            }
            let mut skip = Skip::new(&tile_targets, params, false);
            let rects = comp_rects(&self.coded.tiles[t].layout);
            self.transform(src, plan, &rects, executor)?;
            self.roi_masks(params, plan, &rects)?;
            self.code_tile(
                plan,
                t,
                &rects,
                budget,
                params.quality_cap,
                &mut skip,
                true,
                psnr,
                executor,
            )?;
            let at = out.len() as u64;
            let done = self.alloc.run_tile(&self.coded, t, &tile_targets, 0, out)?;
            if t == 0 {
                header_bytes = at + done.header_bytes;
            }
            // Each tile is allocated as though alone and written whole, so
            // a layer's end sums every tile's bytes through that layer
            // rather than marking a place in the codestream.
            for (l, e) in done.ends.iter().enumerate() {
                ends[l] += e;
                thresholds[l] = thresholds[l].max(done.thresholds[l]);
            }
            plt_bytes += done.plt_bytes;
            psots.extend_from_slice(self.alloc.written());
            // The tile is written: its codewords and hulls go.
            self.coded.data.clear();
            self.coded.hull.clear();
            self.coded.lens.clear();
        }
        write::patch_tlm(out, &tlm_at, &psots);
        let added = self.alloc.finish_main(out, main as usize)? as u64;
        out.extend_from_slice(&[0xFF, 0xD9]);
        for e in &mut ends {
            *e += added;
        }
        header_bytes += added;
        if let Some(last) = ends.last_mut() {
            *last += 2;
        }
        self.report = Report {
            targets: targets.iter().map(|t| t.bytes()).collect(),
            ends,
            thresholds,
            components: plan.comps.len() as u16,
            colour_transform: plan.mct,
            plt_bytes,
            header_bytes,
        };
        Ok(())
    }

    /// Lays out every tile as the decoder will, and every band and
    /// code-block in it with their steps and weights, and orders each
    /// tile's packets and splits them into tile-parts: as the last encode
    /// did, where it was of the same plan, layers and weights
    /// ([`Laid`]), by taking that layout as it is, its bands as they were
    /// made and its blocks as new. Gives the layouts' bytes.
    fn layout(&mut self, params: &EncodeParams, plan: &Plan, layers: u16) -> Result<u64, Error> {
        let (_, most) = self.laid_allowed(plan);
        let weights = Laid::weights(params);
        if self.laid.holds(plan, layers, most, weights) {
            let coded = &mut self.coded;
            coded.bands.clone_from(&self.laid.bands);
            coded.blocks.clear();
            coded.blocks.resize(self.laid.blocks, Block::default());
            coded.hull.clear();
            coded.data.clear();
            coded.lens.clear();
            coded.layers = layers;
            return Ok(self.laid.bytes);
        }
        // The last copy goes before the tiles are laid out within what the
        // image allows.
        self.laid.forget();
        let bytes = self.lay_out(params, plan, layers)?;
        let bands = self.coded.bands.len();
        // Kept where it fits beside the layouts, and the system gives it
        // the memory; the threads' share is weighed when they are counted.
        if bands <= LAID_BANDS
            && bytes.saturating_add(items::<Band>(bands as u64)) <= most
            && self.laid.bands.try_reserve_exact(bands).is_ok()
        {
            let laid = &mut self.laid;
            laid.bands.extend_from_slice(&self.coded.bands);
            match &mut laid.plan {
                Some(p) => p.clone_from(plan),
                None => laid.plan = Some(plan.clone()),
            }
            laid.layers = layers;
            laid.most = most;
            laid.weights = weights;
            laid.blocks = self.coded.blocks.len();
            laid.bytes = bytes;
            laid.valid = true;
        }
        Ok(bytes)
    }

    /// [`layout`](Self::layout), laid out anew.
    fn lay_out(&mut self, params: &EncodeParams, plan: &Plan, layers: u16) -> Result<u64, Error> {
        let tp = plan.tile_params(layers);
        let coded = &mut self.coded;
        // The last encode's tiles lend their storage to this one's, place
        // by place ([`TileCoded::lend`]); any past this one's go.
        coded.tiles.truncate(plan.siz.tiles() as usize);
        coded.bands.clear();
        coded.blocks.clear();
        coded.hull.clear();
        coded.data.clear();
        coded.lens.clear();
        coded.layers = layers;
        coded.samples.clear();
        // Every tile's layout is held at once: each tile-component's
        // resolutions and subbands.
        let per_tile: u64 = plan
            .comps
            .iter()
            .map(|c| 4 * u64::from(c.style.levels) + 2)
            .sum();
        let entries = per_tile.saturating_mul(plan.siz.tiles().into());
        bound("resolutions and subbands laid out", entries, HELD, plan)?;
        // Every packet is held too. Their number is each layer's of every
        // precinct, which the geometry gives before any tile is laid out.
        let precincts = (0..plan.siz.tiles()).fold(0u64, |n, t| {
            n.saturating_add(precinct_count(plan, plan.tile_rect(t), &tp))
        });
        let packets = precincts.saturating_mul(layers.into());
        bound("packets", packets, HELD, plan)?;
        // Ordering a tile's packets takes a step, for each progression
        // change, for a resolution of the tile it covers.
        let resolutions: u64 = plan
            .comps
            .iter()
            .map(|c| u64::from(c.style.levels) + 1)
            .sum();
        let steps = (tp.pocs.len() as u64)
            .saturating_mul(resolutions)
            .saturating_mul(plan.siz.tiles().into());
        bound(
            "steps of the progression changes through the tiles' resolutions",
            steps,
            ORDERED,
            plan,
        )?;
        // What the layouts take is the image's to give: each tile is laid
        // out within what the tiles before it left of the allowance, and
        // refused before any of its code-blocks or precincts is made.
        let (samples, most) = self.laid_allowed(plan);
        let coded = &mut self.coded;
        let over = |bytes: u64| {
            Error::InvalidParameter(format!(
                "{bytes} bytes of tile layouts for an image of {samples} samples: at most {most} \
                 (code-blocks or precincts too small for it)"
            ))
        };
        let mut laid = 0u64;
        let (mut blocks, mut precinct_bands, mut slots) = (0usize, 0usize, 0usize);
        for t in 0..plan.siz.tiles() {
            let rect = plan.tile_rect(t);
            let (mut layout, packets, parts) = coded
                .tiles
                .get_mut(t as usize)
                .map(TileCoded::lend)
                .unwrap_or_default();
            let limits = layout_limits(most.saturating_sub(laid));
            layout
                .layout_with(&plan.siz, &limits, rect, &tp)
                .map_err(|e| match e {
                    Error::LimitExceeded { value, .. } => over(laid.saturating_add(value)),
                    e => e,
                })?;
            // A layout keeps no more than one made anew would, which makes
            // each of its lists no longer than it holds, so that it counts
            // as one made anew does: room the last encode's left past that
            // goes. Laying out a tile of the same geometry again, as a
            // texture of the size of the last does, it holds none.
            layout.shrink_to_fit();
            plan::check_precincts(params.profile, &layout)?;
            // With the encoder's own entry for each of its code-blocks.
            laid = laid
                .saturating_add(layout.layout_bytes())
                .saturating_add(items::<Block>(layout.blocks.len() as u64));
            if laid > most {
                return Err(over(laid));
            }
            let packets = walk(&mut self.walk, &mut layout, rect, &tp, packets)?;
            let parts = tile_parts(&packets, params.tile_parts, t, parts)?;
            let first_band = coded.bands.len();
            for (c, comp) in plan.comps.iter().enumerate() {
                let tc = layout.comps[c];
                let crect = layout.resolutions[tc.res as usize + usize::from(tc.levels)].rect;
                let levels = comp.style.levels;
                let precision = plan.siz.components[c].precision;
                let colour = colour_weight(plan.mct, !comp.style.reversible, c);
                // Worked out once for each number of levels and wavelet,
                // which are all they depend on.
                let gains = Gains::of(levels, !comp.style.reversible);
                // Errors in an 8-bit range's code values, whatever the
                // precision, so that every component is weighed alike;
                // and against the component's peak, for PSNR targets.
                let norm = (8.0 - f64::from(precision)).exp2().powi(2);
                let peak2 = (f64::from(precision).exp2() - 1.0).powi(2);
                for r in 0..=levels {
                    let res = layout.resolutions[tc.res as usize + usize::from(r)];
                    let laid = &layout.bands[res.bands as usize..][..usize::from(res.band_count)];
                    for (lb, s) in laid.iter().zip(subbands(levels, r)) {
                        debug_assert_eq!(
                            lb.orient, s.orient,
                            "resolution {r}'s bands are not laid out in the order of its subbands"
                        );
                        let (level, orient) = (s.level, s.orient);
                        // The band's corner of the region its level split:
                        // the low-pass samples first on each axis.
                        let (xh, yh) = orient.offsets();
                        let low = rect_at_level(crect, u32::from(level));
                        let px = if xh == 1 { low.width() as usize } else { 0 };
                        let py = if yh == 1 { low.height() as usize } else { 0 };
                        let gain = gains.band(level, orient);
                        let base = comp.quant.step * f64::from(precision).exp2();
                        let (eps, mant, delta) = if comp.style.reversible {
                            (0, 0, 1.0)
                        } else if comp.quant.style == QuantisationStyle::Derived {
                            // The LL band's step, signalled; the others
                            // derived from it by their level (E.1.1.2).
                            let (eps0, mant0) = derived_step(base, &gains, levels, precision);
                            let eps = eps0 + level - levels;
                            (eps, mant0, step_size(eps, mant0, orient, precision))
                        } else {
                            step(base / gain.sqrt(), orient, precision)
                        };
                        let visual = visual_weight(
                            params,
                            plan.mct,
                            plan.comps.len(),
                            comp.style.reversible,
                            c,
                            level,
                            orient,
                        );
                        coded.bands.push(Band {
                            comp: c as u16,
                            orient,
                            level,
                            rect: lb.rect,
                            px,
                            py,
                            bx0: lb.bx0,
                            by0: lb.by0,
                            bw: lb.bw,
                            bh: lb.bh,
                            blocks: (blocks + lb.blocks as usize) as u32,
                            style: comp.style.block_style,
                            roi: 0,
                            eps,
                            mant,
                            mb: 0,
                            weight: delta * delta * gain * colour * visual * norm,
                            visual,
                            plain: delta * delta * gain * colour / peak2,
                        });
                    }
                }
            }
            coded.samples.push(comp_areas(&layout).sum());
            let tile_blocks = layout.blocks.len();
            let tile_precinct_bands = layout.precinct_bands.len();
            let tile_slots = usize::from(layers) * layout.precincts.len();
            let tile = TileCoded {
                layout,
                bands: first_band,
                blocks,
                precinct_bands,
                slots,
                packets,
                parts,
            };
            match coded.tiles.get_mut(t as usize) {
                Some(place) => *place = tile,
                None => coded.tiles.push(tile),
            }
            blocks += tile_blocks;
            precinct_bands += tile_precinct_bands;
            slots += tile_slots;
        }
        coded.blocks.try_reserve_exact(blocks)?;
        coded.blocks.resize(blocks, Block::default());
        Ok(laid)
    }

    /// The image's samples and the most bytes its tiles' layouts, with
    /// what the threads of an encode spread over them reserve, may come
    /// to ([`LAID`]).
    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            reason = "the tests set, on it, a switch that changes the answer"
        )
    )]
    fn laid_allowed(&self, plan: &Plan) -> (u64, u64) {
        let (samples, most) = allowed(LAID, plan);
        #[cfg(test)]
        let most = self.most_laid.unwrap_or(most);
        (samples, most)
    }

    /// Keeps what an encode counted, for the tests.
    #[cfg(test)]
    fn note_counted(&mut self, laid: u64, reserved: u64) {
        self.counted = (laid, reserved);
    }

    /// Holds what the threads of an encode spread over `executor` reserve
    /// to what the image allows, with the `laid` bytes of its tiles'
    /// layouts: for each thread past the first that codes code-blocks,
    /// the magnitudes of the largest ([`blocks::magnitudes`]), and for
    /// each past the first that transforms a component, the transform's
    /// working memory ([`samples::working_bytes`]). The threads are those
    /// the tiles are given jobs for, the most any tile is, since a thread
    /// keeps what it reserved from tile to tile. The layouts count the
    /// bands' copy of the layout kept for the next encode ([`Laid`]) as
    /// well, where it fits with the rest, and let it go where it does not.
    ///
    /// On one thread nothing is added to what the layouts count, so that
    /// an encode that was taken on one thread is taken on one thread.
    fn count_threads(
        &mut self,
        params: &EncodeParams,
        plan: &Plan,
        laid: u64,
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let mut reserved = 0u64;
        let (mut coders, mut transformers) = (1, 1);
        if executor.is_some() {
            let wide = plan.comps.iter().enumerate().any(|(c, comp)| {
                comp.kind.wide() || params.roi.as_ref().is_some_and(|r| r.takes(c as u16))
            });
            let mut largest = 0;
            let mut working = [0u64; 5];
            for tile in &self.coded.tiles {
                let (blocks, samples, most) = blocks::work(tile);
                coders = coders.max(self.crew.jobs(blocks, samples, executor));
                largest = largest.max(most);
                let rects = comp_rects(&tile.layout);
                transformers = transformers.max(self.planes.transform_jobs(plan, &rects, executor));
                samples::working_bytes(plan, &rects, &mut working);
            }
            let each: u64 = working.iter().sum();
            reserved = (coders as u64 - 1)
                .saturating_mul(blocks::magnitudes(largest, wide))
                .saturating_add((transformers as u64 - 1).saturating_mul(each));
        }
        let (samples, most) = self.laid_allowed(plan);
        // The layout kept for the next encode ([`Laid`]) counts with the
        // layouts while it is held. Where it would take them and the
        // threads past what the image allows, it goes, and the encode
        // counts what it did without it.
        let copy = self.laid.held();
        let laid = if copy > 0 && laid.saturating_add(copy).saturating_add(reserved) > most {
            self.laid.forget();
            laid
        } else {
            laid.saturating_add(copy)
        };
        #[cfg(test)]
        self.note_counted(laid, reserved);
        if reserved > 0 && laid.saturating_add(reserved) > most {
            return Err(Error::InvalidParameter(format!(
                "{laid} bytes of tile layouts and {reserved} of working memory for {} threads, \
                 for an image of {samples} samples: at most {most} together (fewer threads, or \
                 code-blocks or precincts less small)",
                coders.max(transformers)
            )));
        }
        Ok(())
    }

    /// Lays `plan` out for `params` and refuses what the parameters ask
    /// that the image does not allow, the working memory of `executor`'s
    /// threads among it: everything an encode refuses of them before it
    /// reads a sample. Gives the layers' targets.
    fn admit(
        &mut self,
        raw: u64,
        params: &EncodeParams,
        plan: &Plan,
        executor: Option<&dyn Executor>,
    ) -> Result<Vec<Target>, Error> {
        let targets = targets(raw, params, plan);
        let layers = targets.len() as u16;
        let laid = self.layout(params, plan, layers)?;
        self.count_threads(params, plan, laid, executor)?;
        // Each layer's packets are sized at least once, to be written, and
        // those of a layer with a size to meet at least three times: by
        // its search, by the fill after it and to be written. Each sizing
        // takes a step for every code-block and every packet of the layer.
        // The allocator counts the steps it takes against the same
        // allowance; this refuses, before anything is coded, what no
        // search could meet.
        let sizings: u64 = targets
            .iter()
            .map(|t| match t {
                Target::Bytes(_) => 3,
                _ => 1,
            })
            .sum();
        let per_layer: u64 = self
            .coded
            .tiles
            .iter()
            .map(|t| t.layout.precincts.len() as u64)
            .sum();
        let sized = (self.coded.blocks.len() as u64).saturating_add(per_layer);
        bound(
            "sizings of code-blocks and packets by the layers",
            sizings.saturating_mul(sized),
            SEARCHED,
            plan,
        )?;
        self.alloc.budget = allowed(SEARCHED, plan).1;
        if params.markers.contains(Markers::TLM) {
            let tile_parts = self.coded.tiles.iter().map(|t| t.parts.len()).sum();
            write::tlm_fits(tile_parts, self.coded.tiles.len())?;
        }
        plan::check_tile_parts(params, self.coded.tiles.iter().map(|t| t.parts.len()))?;
        // A region's rectangles are clipped to every tile-component it
        // applies to, each time the tile's mask is made.
        if let Some(roi) = &params.roi {
            let comps = (0..plan.comps.len())
                .filter(|&c| roi.takes(c as u16))
                .count() as u64;
            let marked = (roi.rects.len() as u64)
                .saturating_mul(comps)
                .saturating_mul(plan.siz.tiles().into());
            bound(
                "region of interest rectangles over tile-components",
                marked,
                MARKED,
                plan,
            )?;
            if u32::try_from(roi.rects.len()).is_err() {
                return Err(Error::InvalidParameter(format!(
                    "{} region of interest rectangles: fewer than 2^32",
                    roi.rects.len()
                )));
            }
        }
        Ok(targets)
    }

    /// Quantises and codes tile `t`'s code-blocks from transformed planes.
    /// `rects` holds the tile-component bounds. Keeps each block's codeword
    /// and distortion-rate hull.
    ///
    /// Coarse resolutions are coded first. Their hulls bound the last layer's
    /// threshold from below, using the slope at which the blocks already
    /// coded would fill `budget`. Adding blocks can only raise this bound.
    /// An LL block codes every pass. Other blocks stop after a bit-plane
    /// whose slope falls an octave below the bound.
    ///
    /// An HT block's sets each code it over again, and a layer takes one,
    /// so the sets above the one it will take are as wasted as the passes
    /// below. Where every layer has a size and every block of the tile is
    /// an HT one, a first sweep over the blocks estimates each set's bytes
    /// and error from the magnitudes alone ([`ht::sketch`]), which
    /// tells the threshold the last layer will come to, nearly. A block is
    /// then coded over the sets its estimates put near that threshold
    /// ([`window`]), and not at all where they put none there.
    ///
    /// For irreversible blocks, quality `cap`, an unweighted mean squared
    /// error, sets the hull's minimum slope. The cap is scaled by the band's
    /// visual weight so it compares against the weighted slopes. The blocks
    /// of an alpha ([`prepare::alpha_channel`]) have no minimum: their
    /// hulls run to their last pass, as with no cap. If `code` is false,
    /// only quantisation and bit-plane counting run.
    #[expect(
        clippy::too_many_arguments,
        reason = "an encode's inputs and running state, grouped by no other call"
    )]
    fn code_tile(
        &mut self,
        plan: &Plan,
        t: usize,
        rects: &[Rect],
        budget: Option<u64>,
        cap: Option<f64>,
        skip: &mut Skip,
        code: bool,
        psnr: bool,
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let tile = &self.coded.tiles[t];
        // The tile's bands in the order their blocks are coded, with what
        // the blocks of each share: in the list the last tile's were.
        let mut lanes = std::mem::take(&mut self.lanes);
        lanes.clear();
        let mut blocks = 0;
        let mut every_ht = true;
        for r in 0..plan.resolutions() {
            for tc in &tile.layout.comps {
                if r > tc.levels {
                    continue;
                }
                let res = tile.layout.resolutions[tc.res as usize + usize::from(r)];
                let first = tile.bands + res.bands as usize;
                for band in &self.coded.bands[first..first + usize::from(res.band_count)] {
                    every_ht &= band.style & block_style::HT != 0;
                    let count = (band.bw * band.bh) as usize;
                    if count == 0 {
                        continue;
                    }
                    let c = usize::from(band.comp);
                    let comp = &plan.comps[c];
                    let irreversible = !comp.style.reversible;
                    // The cap holds the image's plain error, so a band
                    // weighted down has its floor lowered with its slopes.
                    // Alpha has no floor: the cap is where an error in
                    // colour stops being seen, and alpha is not looked at
                    // but tested and blended by, down to its exact 0s and
                    // 255s.
                    let alpha = prepare::alpha_channel(plan.comps.len()) == Some(c);
                    let floor = cap
                        .filter(|_| irreversible && !alpha)
                        .map_or(0, |mse| alloc::visually_lossless(mse * band.visual));
                    // As roi_shifts measures the coefficients outside a
                    // region, so that its shift lifts the region's above
                    // them.
                    let m64 =
                        band_multiplier(band, comp, rects[c], plan.siz.components[c].precision);
                    lanes.push(Lane {
                        band: *band,
                        first: blocks,
                        irreversible,
                        frac: if irreversible { kernels::FRAC } else { 0 },
                        floor,
                        m64,
                    });
                    blocks += count;
                }
            }
        }
        // The bytes the tile may take of the last layer's, for the sweep
        // that estimates: its share by samples where the size is the
        // image's.
        let share = if skip.image {
            let all: u64 = self.coded.samples.iter().sum();
            self.coded.samples[t] as f64 / all.max(1) as f64
        } else {
            1.0
        };
        let sweeps = match skip.size {
            Some(_) if code && skip.sets && every_ht => 0..2,
            _ => 1..2,
        };
        let estimated = sweeps.start == 0;
        // Only the sweep that estimates fills the estimate, and nothing
        // reads one it did not: an estimate of nothing comes to no
        // threshold.
        self.estimate.clear();
        if estimated {
            self.estimate.resize(FORECAST_BUCKETS, 0);
        }
        self.sketches.clear();
        self.sketch_at.clear();
        // The sweep that estimates, which reads no estimate.
        let estimating = Sweep {
            level: self.level,
            mode: Mode::Sketch,
            plan,
            planes: &self.planes,
            rects,
            tile,
            lanes: &lanes,
            blocks,
            roi: &self.coded.roi,
            roi_masks: &self.roi_masks,
            wide: lanes.iter().any(|l| {
                let c = usize::from(l.band.comp);
                plan.comps[c].kind.wide() || self.coded.roi[c] > 0
            }),
            psnr,
            keeps_all: self.keeps_all,
            keeps_last: self.keeps_last,
            layers: self.coded.layers,
            near: skip.near,
            sets: skip.sets,
            fits: skip.fits,
            trust: skip.trust,
            estimated,
            sketches: &[],
            sketch_at: &[],
        };
        for sweep in sweeps {
            if sweep == 0 {
                let mut sink = Sink::Sketch {
                    estimate: &mut self.estimate,
                    sketches: &mut self.sketches,
                    sketch_at: &mut self.sketch_at,
                };
                self.crew.run(&estimating, &mut sink, executor)?;
                continue;
            }
            if let Some(size) = skip.size
                && skip.near == 0
            {
                skip.near = if estimated {
                    lower_bound(&self.estimate, (size as f64 * share) as u64)
                } else {
                    0
                };
                // No threshold is expected: every set of every block is
                // estimated to fit the size.
                skip.fits = estimated && skip.may_fit && skip.near == 0;
                if estimated && skip.trust {
                    skip.expected = skip.near;
                }
                self.sketch_at.push(self.sketches.len() as u32);
            }
            let sweep = Sweep {
                mode: if code { Mode::Code } else { Mode::Count },
                near: skip.near,
                fits: skip.fits,
                trust: skip.trust,
                sketches: &self.sketches,
                sketch_at: &self.sketch_at,
                ..estimating
            };
            let mut sink = if code {
                Sink::Code {
                    blocks: &mut self.coded.blocks,
                    data: &mut self.coded.data,
                    hull: &mut self.coded.hull,
                    lens: &mut self.coded.lens,
                    forecast: &mut self.forecast,
                    budget,
                    bound: skip.bound,
                    since: skip.since,
                }
            } else {
                Sink::Count(&mut self.coded.blocks)
            };
            self.crew.run(&sweep, &mut sink, executor)?;
            if code {
                (skip.bound, skip.since) = sink.bound();
            }
        }
        self.lanes = lanes;
        // The next tile's blocks tell their own.
        if skip.size.is_some() {
            skip.near = 0;
        }
        Ok(())
    }

    /// The fewest guard bits that give every band enough magnitude
    /// bit-planes for its code-blocks, and each band's Mb. Components whose
    /// quantisation would be written alike share it, so a reversible
    /// band's exponent is the most bit-planes its code-blocks have in any
    /// of them, and their guard bits the most any of their bands needs,
    /// with at least the minimum their parameters ask for.
    fn set_guard_bits(&mut self, plan: &Plan) -> Result<(), Error> {
        let Self { coded, guards, .. } = self;
        let Guards {
            group,
            at,
            most,
            guard,
        } = guards;
        let n = plan.comps.len();
        let bands = |c: usize| 3 * usize::from(plan.comps[c].style.levels) + 1;
        // Each component's group: the first component it would share a
        // quantisation marker segment with.
        group.clear();
        group.extend((0..n).map(|c| (0..c).find(|&d| same_quantisation(plan, c, d)).unwrap_or(c)));
        // The most bit-planes of each band of each group, a component's
        // from `at[c]` in `most`.
        at.clear();
        most.clear();
        for c in 0..n {
            at.push(most.len());
            most.resize(most.len() + bands(c), 0);
        }
        for t in 0..coded.tiles.len() {
            for (c, &g) in group.iter().enumerate() {
                let (_, laid) = coded.comp_bands(t, c);
                for (k, band) in laid.iter().enumerate() {
                    let first = band.blocks as usize;
                    let planes = coded.blocks[first..first + (band.bw * band.bh) as usize]
                        .iter()
                        .map(|b| b.depth)
                        .max()
                        .unwrap_or(0);
                    let m = &mut most[at[g] + k];
                    *m = (*m).max(planes);
                }
            }
        }
        guard.clear();
        guard.extend((0..n).map(|c| plan.comps[c].quant.guard_bits));
        // A reversible band's exponent holds at most 31: past it, the guard
        // bits take the rest.
        for (c, &g) in group.iter().enumerate() {
            if g == c && plan.comps[c].style.reversible {
                let most = most[at[g]..at[g] + bands(g)]
                    .iter()
                    .copied()
                    .max()
                    .unwrap_or(0);
                guard[g] = guard[g].max((most + 1).saturating_sub(31));
            }
        }
        for t in 0..coded.tiles.len() {
            for (c, &g) in group.iter().enumerate() {
                let (start, len) = {
                    let (s, b) = coded.comp_bands(t, c);
                    (s, b.len())
                };
                for (k, band) in coded.bands[start..start + len].iter_mut().enumerate() {
                    let planes = most[at[g] + k];
                    if plan.comps[c].style.reversible {
                        // Mb = G + eps - 1 holds the planes, whatever the
                        // guard bits.
                        band.eps = (planes + 1).saturating_sub(guard[g]);
                    } else {
                        guard[g] = guard[g].max((planes + 1).saturating_sub(band.eps));
                    }
                }
            }
        }
        for t in 0..coded.tiles.len() {
            for (c, &g) in group.iter().enumerate() {
                let (start, len) = {
                    let (s, b) = coded.comp_bands(t, c);
                    (s, b.len())
                };
                for band in &mut coded.bands[start..start + len] {
                    band.mb = guard[g] + band.eps - 1;
                }
            }
        }
        coded.guard_bits.clear();
        coded.guard_bits.extend(group.iter().map(|&g| guard[g]));
        if let Some(c) = (0..n).find(|&c| coded.guard_bits[c] > 7) {
            return Err(Error::InvalidParameter(format!(
                "component {c}'s code-blocks need {} guard bits, past the 7 QCD carries: more \
                 magnitude bit-planes than Part 1 describes (its coefficients, or its \
                 quantisation step, too fine)",
                coded.guard_bits[c]
            )));
        }
        Ok(())
    }
}

impl Working {
    /// Finds the ROI shift for each component across all tiles. See T.800 H.2.2.
    /// The shift is one more than the maximum background bit-plane count.
    /// It is zero for components outside the ROI, components with no ROI
    /// coefficients, or components whose background coefficients are all zero.
    ///
    /// H.1 permits a shift equal to the background bit-plane count. OpenJPEG
    /// 2.5 compares doubled decoded magnitudes against 2^s, which can mistake
    /// top-plane background coefficients for ROI coefficients. The extra
    /// bit-plane avoids that ambiguity. Finding the shifts requires a pass
    /// over every tile after transformation and quantisation.
    fn roi_shifts(
        &mut self,
        src: Source<'_>,
        params: &EncodeParams,
        plan: &Plan,
        executor: Option<&dyn Executor>,
    ) -> Result<(), Error> {
        let n = plan.comps.len();
        self.coded.roi.clear();
        self.coded.roi.resize(n, 0);
        if params.roi.is_none() {
            return Ok(());
        }
        let mut most = vec![0u32; n];
        let mut held = vec![false; n];
        for t in 0..self.coded.tiles.len() {
            let rects = comp_rects(&self.coded.tiles[t].layout);
            self.transform(src, plan, &rects, executor)?;
            self.roi_masks(params, plan, &rects)?;
            for (h, mask) in held.iter_mut().zip(&self.roi_masks) {
                *h |= mask.contains(&true);
            }
            let tile = &self.coded.tiles[t];
            let first = tile.bands;
            let count = tile.layout.bands.len();
            for bi in first..first + count {
                let band = self.coded.bands[bi];
                let c = usize::from(band.comp);
                if self.roi_masks[c].is_empty() {
                    continue;
                }
                let comp = &plan.comps[c];
                let irreversible = !comp.style.reversible;
                let frac = if irreversible { kernels::FRAC } else { 0 };
                let crect = rects[c];
                let w = crect.width() as usize;
                let m64 = band_multiplier(&band, comp, crect, plan.siz.components[c].precision);
                for k in 0..(band.bw * band.bh) as usize {
                    let index = band.blocks as usize + k;
                    let rect =
                        self.coded.tiles[t].layout.blocks[index - self.coded.tiles[t].blocks].rect;
                    let x0 = band.px + (rect.x0 - band.rect.x0) as usize;
                    let y0 = band.py + (rect.y0 - band.rect.y0) as usize;
                    let (cw, ch) = (rect.width() as usize, rect.height() as usize);
                    let wide = &mut self.crew.first().wide;
                    wide.resize(cw * ch, 0);
                    let mut or = 0;
                    for y in 0..ch {
                        let at = (y0 + y) * w + x0;
                        let out = &mut wide[y * cw..(y + 1) * cw];
                        self.planes.quantise_wide(comp.kind, c, at, out, m64);
                        for (v, &inside) in out.iter().zip(&self.roi_masks[c][at..at + cw]) {
                            if !inside {
                                or |= v & !kernels::NEG_64;
                            }
                        }
                    }
                    // The OR of the background's magnitudes has their
                    // highest plane: its bit length, less the fraction bits
                    // irreversible magnitudes carry, is the bit-plane count.
                    most[c] = most[c].max((64 - or.leading_zeros()).saturating_sub(frac));
                }
            }
        }
        let name = match params.profile {
            Profile::Unrestricted => None,
            Profile::Zero => Some("Profile 0"),
            Profile::One => Some("Profile 1"),
        };
        // An HTJ2K codestream holds SPrgn to 37 whatever its profile (T.814
        // A.5), whichever of its components' code-blocks are HT ones.
        let ht = plan.siz.rsiz & crate::codestream::RSIZ_HT != 0;
        for (c, m) in most.into_iter().enumerate() {
            let m = if held[c] && m > 0 { m + 1 } else { 0 };
            match name {
                Some(name) if m > 37 => {
                    return Err(Error::InvalidParameter(format!(
                        "{name}: component {c}'s region of interest shift of {m}, past 37 \
                         (T.800 Table A.45)"
                    )));
                }
                None if ht && m > 37 => {
                    return Err(Error::InvalidParameter(format!(
                        "component {c}'s region of interest shift of {m} in an HTJ2K codestream, \
                         past 37 (T.814 A.5)"
                    )));
                }
                None if m > 255 => {
                    return Err(Error::InvalidParameter(format!(
                        "component {c}'s region of interest shift of {m}, past the 255 RGN carries"
                    )));
                }
                _ => {}
            }
            self.coded.roi[c] = m as u8;
        }
        let roi = self.coded.roi.clone();
        for band in &mut self.coded.bands {
            band.roi = roi[usize::from(band.comp)];
        }
        Ok(())
    }

    /// The current tile's region of interest masks, `rects` its
    /// tile-components: one for each component the region applies to,
    /// empty for the rest.
    fn roi_masks(
        &mut self,
        params: &EncodeParams,
        plan: &Plan,
        rects: &[Rect],
    ) -> Result<(), Error> {
        let n = plan.comps.len();
        self.roi_masks.resize_with(n, Vec::new);
        for (c, comp) in plan.comps.iter().enumerate() {
            self.roi_masks[c].clear();
            let Some(roi) = params.roi.as_ref().filter(|r| r.takes(c as u16)) else {
                continue;
            };
            let sep = &plan.siz.components[c];
            let origin = (plan.siz.x0, plan.siz.y0);
            let mask = &mut self.roi_masks[c];
            roi.mark(
                rects[c],
                (u32::from(sep.dx), u32::from(sep.dy)),
                origin,
                mask,
                &mut self.roi_counts,
            )?;
            roi::spread(mask, rects[c], comp.style.levels, comp.style.reversible);
        }
        Ok(())
    }
}

/// The multiplier that takes `band`'s samples, as the transform left them
/// in tile-component `crect`, to quantised magnitudes with their fraction
/// bits. Both the coding of a tile and the measure of a region of
/// interest's shift quantise with it, so that the shift is measured on
/// the magnitudes coded.
fn band_multiplier(band: &Band, comp: &plan::CompPlan, crect: Rect, precision: u8) -> f64 {
    if comp.style.reversible {
        return 1.0;
    }
    // On the stack: every band of every tile asks, and a component has at
    // most 32 levels (T.800 Table A.15), as its parameters hold it to.
    let mut regions = [Rect::default(); 33];
    let levels = usize::from(comp.style.levels);
    for (j, r) in regions[..=levels].iter_mut().enumerate() {
        *r = rect_at_level(crect, j as u32);
    }
    let (xh, yh) = band.orient.offsets();
    let scale = band_scale(&regions[..=levels], band.level, xh == 1, yh == 1);
    let delta = step_size(band.eps, band.mant, band.orient, precision);
    scale / delta * f64::from(1u32 << kernels::FRAC)
}

/// Whether components `c` and `d` are quantised alike: the same
/// decomposition levels, wavelet, precision and quantisation parameters,
/// so that one marker segment's steps serve both.
fn same_quantisation(plan: &Plan, c: usize, d: usize) -> bool {
    let (a, b) = (&plan.comps[c], &plan.comps[d]);
    let (pa, pb) = (&plan.siz.components[c], &plan.siz.components[d]);
    a.style.levels == b.style.levels
        && a.style.reversible == b.style.reversible
        && a.quant == b.quant
        && pa.precision == pb.precision
}

/// Walks tile `layout`'s packets in the order its parameters give, into
/// `packets`, whatever it held before; refusing progression changes that
/// leave any packet out.
fn walk(
    walk: &mut Walk,
    layout: &mut Tile,
    rect: Rect,
    tp: &TileParams,
    mut packets: Vec<Packet>,
) -> Result<Vec<Packet>, Error> {
    let count = usize::from(tp.layers) * layout.precincts.len();
    packets.clear();
    // Held as a list made for them alone would be.
    if packets.capacity() > count {
        packets.shrink_to(count);
    }
    packets.try_reserve_exact(count)?;
    let mut order =
        crate::tier2::Order::new(rect, tp.layers, tp.progression, &tp.pocs, usize::MAX, walk);
    let _ = order.visit(layout, |_, p| {
        packets.push(p);
        ControlFlow::Continue(())
    });
    let left = layout
        .precincts
        .iter()
        .filter(|p| p.visited != tp.layers)
        .count();
    for p in &mut layout.precincts {
        p.visited = 0;
    }
    if left > 0 {
        return Err(Error::InvalidParameter(format!(
            "progression changes that leave out packets of {left} precincts: together they must \
             give every packet"
        )));
    }
    Ok(packets)
}

/// Where the pass skipping stands: the bound on the last layer's
/// threshold, and the blocks coded since it was last raised.
#[derive(Debug, Default)]
struct Skip {
    bound: u16,
    since: u32,
    /// The threshold the last layer is expected to come to, where one is:
    /// what slope targets give it, or a tile's estimate. 0 for none.
    near: u16,
    /// Whether an HT block's sets above the one the last layer will take
    /// may be left uncoded: where no layer before it takes another.
    sets: bool,
    /// The largest size a layer may come to, where every layer has one:
    /// what the estimate of a tile's HT blocks is measured against,
    /// however small. And whether it is the image's rather than the
    /// tile's own.
    size: Option<u64>,
    image: bool,
    /// Whether a tile whose every HT set is estimated to fit the size may
    /// be coded as though the size took every pass, each block as the
    /// one set a layer of every pass takes: where the encode can then see
    /// whether the size did, and code the blocks again if not.
    may_fit: bool,
    /// Whether the tile was coded so.
    fits: bool,
    /// Whether an HT block is coded as the one set its estimate chooses
    /// at the threshold expected, rather than as each set near it
    /// ([`window`]): where the threshold is the one slope targets give,
    /// or where the encode can see how far from the expected one the
    /// allocation's comes, and code the blocks again if far.
    trust: bool,
    /// The threshold a tile's estimate came to, where its blocks were
    /// coded on that trust: what the allocation's is held against. 0 for
    /// none.
    expected: u16,
}

impl Skip {
    /// The skipping `targets` allow from the start, their sizes the
    /// image's where `image` says so.
    fn new(targets: &[Target], params: &EncodeParams, image: bool) -> Self {
        let bound = slope_bound(targets, params);
        let sets = params.skip_passes && (targets.len() == 1 || params.ht_sets == HtSets::Single);
        Self {
            bound,
            since: 0,
            // The least slope of the targets is the last layer's own.
            near: if sets { bound } else { 0 },
            sets,
            size: largest_size(targets),
            image,
            may_fit: false,
            fits: false,
            // The threshold slopes give is the one the allocation comes to.
            trust: sets && bound > 0,
            expected: 0,
        }
    }

    /// Whether the last layer's `threshold`, as the allocation came to it,
    /// is what the tile's blocks were coded for: none, where each was coded
    /// as the one set a layer of every pass takes, and otherwise no further
    /// above the expected one than [`TRUST_DRIFT`], where each was coded as
    /// one set on trust.
    fn held(&self, threshold: u16) -> bool {
        if self.fits {
            // A layer that takes every pass has a threshold of none.
            threshold == 0
        } else {
            self.expected == 0 || threshold <= self.expected.saturating_add(TRUST_DRIFT)
        }
    }
}

/// The bound on the last layer's threshold slope targets give it from
/// the start: no pass below it is taken; 0 for none.
fn slope_bound(targets: &[Target], params: &EncodeParams) -> u16 {
    // A layer never takes back what one before it took, so every pass any
    // layer's target asks for is coded: the least slope of them all, and
    // none where a layer's target is not a slope.
    let slopes = targets.iter().map(|t| match *t {
        Target::Slope(s) => Some(s),
        _ => None,
    });
    match slopes.collect::<Option<Vec<u16>>>() {
        Some(s) if params.skip_passes => s.into_iter().min().unwrap_or(0),
        _ => 0,
    }
}

/// The budget that bounds what any layer of `targets` can take, past which
/// passes are not coded: the largest of them, where every one is a size of
/// at least [`MIN_SKIP_BUDGET`]. A layer never takes back what one before
/// it took, so a later layer smaller than an earlier one bounds nothing,
/// and a layer of every pass, a PSNR or a slope may take more than any size.
fn skip_budget(targets: &[Target], params: &EncodeParams) -> Option<u64> {
    largest_size(targets).filter(|&b| params.skip_passes && b >= MIN_SKIP_BUDGET)
}

/// The largest of `targets`' sizes, where every one is a size; none where
/// one is not, or there are none.
fn largest_size(targets: &[Target]) -> Option<u64> {
    targets
        .iter()
        .try_fold(None, |most: Option<u64>, t| {
            Some(most.max(Some(t.bytes()?)))
        })
        .flatten()
}

/// What an encode may ask that grows with its parameters rather than its
/// image, which bounds the encoder's memory and time by the image: so many
/// for each of the image's samples, and so many more, that a small image
/// takes any ordinary parameters.
#[derive(Clone, Copy)]
struct Allowance {
    per_sample: u64,
    base: u64,
}

/// Packets held and resolutions and subbands laid out, some tens of bytes
/// each.
const HELD: Allowance = Allowance {
    per_sample: 4,
    base: 1 << 20,
};

/// Steps of the layers' allocation, each sizing a code-block's passes or a
/// packet for one layer, about a tenth of a microsecond: every sizing a
/// search for a layer's threshold makes, every trial of the fill after
/// it, and the sizing that writes each layer.
const SEARCHED: Allowance = Allowance {
    per_sample: 16,
    base: 1 << 24,
};

/// Steps of ordering the tiles' packets, a few nanoseconds each: for every
/// progression change, one for each resolution of each tile.
const ORDERED: Allowance = Allowance {
    per_sample: 16,
    base: 1 << 24,
};

/// Bytes of every tile's layout, held at once: its code-blocks, precincts,
/// precinct bands and tag trees as the decoder lays them out, and the
/// encoder's own entry for each code-block. And with them, where an encode
/// is spread over threads, what each thread past the first reserves
/// ([`Working::count_threads`]): so the allowance holds what an encode
/// keeps beside its samples on any number of threads, and an encode on
/// one thread counts what it always did.
const LAID: Allowance = Allowance {
    per_sample: 16,
    base: 1 << 26,
};

/// A region of interest's rectangles clipped to a tile-component, a few
/// nanoseconds each, for every tile-component the region applies to.
const MARKED: Allowance = Allowance {
    per_sample: 16,
    base: 1 << 24,
};

/// The image's samples, counted on each component's grid, and the most
/// units `allowance` gives it.
fn allowed(allowance: Allowance, plan: &Plan) -> (u64, u64) {
    let siz = &plan.siz;
    let image = Rect {
        x0: siz.x0,
        y0: siz.y0,
        x1: siz.x1,
        y1: siz.y1,
    };
    let samples: u64 = siz
        .components
        .iter()
        .map(|c| component_rect(image, c.dx.into(), c.dy.into()).area())
        .sum();
    let most = samples
        .saturating_mul(allowance.per_sample)
        .saturating_add(allowance.base);
    (samples, most)
}

/// Refuses parameters that ask `units` of `what` for an image that allows
/// fewer under `allowance`, its samples counted on each component's grid.
fn bound(what: &str, units: u64, allowance: Allowance, plan: &Plan) -> Result<(), Error> {
    let (samples, most) = allowed(allowance, plan);
    if units > most {
        return Err(Error::InvalidParameter(format!(
            "{units} {what} for an image of {samples} samples: at most {most}"
        )));
    }
    Ok(())
}

/// Limits under which the encoder lays one of its own tiles out: `bytes`
/// of layout, what the image's allowance has left for it, which bounds
/// its code-blocks and precincts too.
fn layout_limits(bytes: u64) -> Limits {
    Limits::default()
        .max_code_blocks(u64::MAX)
        .max_layout_bytes(bytes)
}

/// The precincts of tile `rect` under `tp`, every resolution's of every
/// tile-component: what laying the tile out makes, counted from its
/// geometry alone.
fn precinct_count(plan: &Plan, rect: Rect, tp: &TileParams) -> u64 {
    let mut n = 0u64;
    for (comp, cp) in plan.siz.components.iter().zip(tp.comps.iter()) {
        let crect = component_rect(rect, comp.dx.into(), comp.dy.into());
        let levels = cp.style.levels;
        for r in 0..=levels {
            let rr = rect_at_level(crect, u32::from(levels - r));
            let (ppx, ppy) = cp.style.precinct(r.into());
            let (pw, ph) = precinct_counts(rr, ppx, ppy);
            n = n.saturating_add(u64::from(pw) * u64::from(ph));
        }
    }
    n
}

/// Each tile-component's area, on its own grid, of a laid out tile.
fn comp_rects(layout: &Tile) -> Rects {
    let mut rects = layout
        .comps
        .iter()
        .map(|tc| layout.resolutions[tc.res as usize + usize::from(tc.levels)].rect);
    if layout.comps.len() <= INLINE_RECTS {
        let mut few = [Rect::default(); INLINE_RECTS];
        for (r, rect) in few.iter_mut().zip(&mut rects) {
            *r = rect;
        }
        Rects::Few(few, layout.comps.len())
    } else {
        Rects::Many(rects.collect())
    }
}

/// The components whose areas [`comp_rects`] gives without a list of
/// their own: an interleaved image's four at most.
const INLINE_RECTS: usize = 4;

/// Each tile-component's area ([`comp_rects`]): a tile of up to
/// [`INLINE_RECTS`] components holds them itself, and is made each tile
/// with no call to the allocator, which a small texture's encode made a
/// tile.
enum Rects {
    Few([Rect; INLINE_RECTS], usize),
    Many(Vec<Rect>),
}

impl std::ops::Deref for Rects {
    type Target = [Rect];

    fn deref(&self) -> &[Rect] {
        match self {
            Rects::Few(few, n) => &few[..*n],
            Rects::Many(many) => many,
        }
    }
}

/// The samples of each tile-component of a laid out tile, as
/// [`comp_rects`] has their areas.
fn comp_areas(layout: &Tile) -> impl Iterator<Item = u64> + '_ {
    layout.comps.iter().map(|tc| {
        layout.resolutions[tc.res as usize + usize::from(tc.levels)]
            .rect
            .area()
    })
}

/// Where tile `t`'s tile-parts start among its `packets`: a new one
/// wherever the packet order moves to another resolution, layer or
/// component, as `mode` asks; refusing more than 255. Into `parts`, whatever
/// it held before: at most 255 of them, a kilobyte.
fn tile_parts(
    packets: &[Packet],
    mode: TileParts,
    t: u32,
    mut parts: Vec<u32>,
) -> Result<Vec<u32>, Error> {
    parts.clear();
    parts.push(0);
    for (i, w) in packets.windows(2).enumerate() {
        let new = match mode {
            TileParts::One => false,
            TileParts::Resolutions => w[0].res != w[1].res,
            TileParts::Layers => w[0].layer != w[1].layer,
            TileParts::Components => w[0].comp != w[1].comp,
        };
        if new {
            parts.push(i as u32 + 1);
        }
    }
    if parts.len() > 255 {
        return Err(Error::InvalidParameter(format!(
            "{} tile-parts in tile {t}: at most 255 (T.800 A.4.2)",
            parts.len()
        )));
    }
    Ok(parts)
}

fn check(image: &ImageRef<'_>) -> Result<(), Error> {
    if image.width == 0 || image.height == 0 {
        return Err(Error::InvalidRequest("an image of no samples"));
    }
    if image.width > MAX_SIDE || image.height > MAX_SIDE {
        return Err(Error::InvalidRequest(
            "an image more than 32768 samples per side",
        ));
    }
    if image.channels == 0 || image.channels > 16 {
        return Err(Error::InvalidRequest(
            "an image of no or more than 16 channels",
        ));
    }
    let row = image.width as usize * usize::from(image.channels);
    if image.stride < row {
        return Err(Error::InvalidRequest("a stride shorter than a row"));
    }
    let need = image
        .stride
        .checked_mul(image.height as usize - 1)
        .and_then(|n| n.checked_add(row))
        .ok_or(Error::InvalidRequest("a stride past any buffer"))?;
    if image.samples.len() < need {
        return Err(Error::InvalidRequest("a buffer too short for the image"));
    }
    Ok(())
}

/// Resizes `image` to `width` by `height`, exactly as an encode asked to resize
/// does.
///
/// Use it when you want the resized pixels themselves. To resize while
/// encoding, use
/// [`EncodeParamsBuilder::resize`](crate::encode::EncodeParamsBuilder::resize).
/// The result has packed rows, with the image's channels.
///
/// What is averaged depends on `content`: colour in linear light, normal maps
/// with their vectors renormalised, and data as it is. Shrinking averages the
/// pixels that each new one covers. Growing interpolates linearly.
///
/// **Transparent pixels count.** Colour is averaged without regard to alpha, so
/// the colour under transparent pixels bleeds into the visible ones beside
/// them.
///
/// **Palettes are different.** Where a JP2 file's palette looks up a component
/// ([`Jp2::palette`](crate::jp2::Jp2::palette)), an encode copies the nearest
/// pixel instead, since an average of two indices would be another colour. This
/// function does not do that.
///
/// # Examples
///
/// ```
/// let pixels = [0u8, 0, 0, 255, 255, 255];
/// let image = pnj2k::ImageRef::new(&pixels, 2, 1, 6, 3);
/// let half = pnj2k::encode::resize(&image, 1, 1, pnj2k::encode::Content::Colour)?;
/// // Half the light, in sRGB.
/// assert_eq!(half, [188, 188, 188]);
/// # Ok::<(), pnj2k::Error>(())
/// ```
///
/// # Errors
///
/// - [`Error::InvalidRequest`] for:
///   - an image that `Encoder::encode` refuses;
///   - a size of no samples, or of more than 32,768 a side;
///   - a size of more pixels than 64 times the image's and 2048 by 2048
///     together;
///   - a working buffer larger than the address space can hold.
/// - [`Error::OutOfMemory`] where the system refuses the memory: for the packed
///   image, a float for each of its samples, the samples it makes, the image
///   resized along one axis, and the result.
pub fn resize(
    image: &ImageRef<'_>,
    width: u32,
    height: u32,
    content: Content,
) -> Result<Vec<u8>, Error> {
    check(image)?;
    check_resize((image.width, image.height), (width, height), image.channels)?;
    let (w, h) = (image.width as usize, image.height as usize);
    let n = usize::from(image.channels);
    let mut packed = Vec::new();
    packed.try_reserve_exact(w * h * n)?;
    for y in 0..h {
        packed.extend_from_slice(&image.samples[y * image.stride..y * image.stride + w * n]);
    }
    let mut out = Vec::new();
    prepare::resample(
        &packed,
        (image.width, image.height),
        image.channels,
        (width, height),
        content,
        &mut out,
    )?;
    Ok(out)
}

/// The most pixels a resize may make for each pixel of the image, beside
/// [`RESIZE_BASE`]: its working memory, a few floats a sample of what it
/// makes, then comes from the image.
const RESIZE_PER_PIXEL: u64 = 64;

/// The pixels any image may be resized to: 2048 by 2048.
const RESIZE_BASE: u64 = 1 << 22;

/// Refuses a resize of an image of `from` pixels to `to`: a side of none or
/// more than 32,768, or more pixels than the image allows.
pub(crate) fn check_resize(from: (u32, u32), to: (u32, u32), channels: u8) -> Result<(), Error> {
    let (tw, th) = to;
    if tw == 0 || th == 0 || tw > MAX_SIDE || th > MAX_SIDE {
        return Err(Error::InvalidRequest("a size to resize to out of range"));
    }
    let pixels = u64::from(from.0) * u64::from(from.1);
    let most = pixels
        .saturating_mul(RESIZE_PER_PIXEL)
        .saturating_add(RESIZE_BASE);
    if u64::from(tw) * u64::from(th) > most {
        return Err(Error::InvalidRequest(
            "a size to resize to of more pixels than the image allows",
        ));
    }
    let source_bytes = pixels * u64::from(channels) * size_of::<f32>() as u64;
    let output_bytes =
        u64::from(tw) * u64::from(th) * u64::from(channels) * size_of::<f32>() as u64;
    if source_bytes.max(output_bytes) > isize::MAX as u64 {
        return Err(Error::InvalidRequest(
            "a resize working buffer past the address space",
        ));
    }
    Ok(())
}

/// The quantisation step nearest `delta` that QCD can carry for a band of
/// orientation `orient` of a component of `precision` bits: its exponent,
/// mantissa and value (E.1.1.1). A `delta` finer or coarser than any it
/// carries, 0, infinity and NaN among them, takes the finest or the
/// coarsest.
fn step(delta: f64, orient: Orient, precision: u8) -> (u8, u16, f64) {
    let rb = i32::from(precision) + gain_bits(orient);
    // `max` before `min`, so that NaN takes the finest.
    let delta = delta
        .max(step_size(31, 0, orient, precision))
        .min(step_size(0, 2047, orient, precision));
    let mut e = delta.log2().floor() as i32;
    let mut mant = ((delta / f64::from(e).exp2() - 1.0) * 2048.0).round() as i32;
    if mant >= 2048 {
        mant = 0;
        e += 1;
    }
    let eps = (rb - e).clamp(0, 31) as u8;
    (
        eps,
        mant as u16,
        step_size(eps, mant as u16, orient, precision),
    )
}

/// Returns the LL exponent and mantissa for scalar-derived quantisation
/// of a `precision`-bit component with `levels` and `gains`. The LL step
/// starts at `base` divided by the square root of its gain. It is reduced
/// if needed to keep the finest band's derived exponent non-negative,
/// since that exponent is `levels - 1` below the LL exponent.
fn derived_step(base: f64, gains: &Gains, levels: u8, precision: u8) -> (u8, u16) {
    let (eps, mant, _) = step(
        base / gains.band(levels, Orient::Ll).sqrt(),
        Orient::Ll,
        precision,
    );
    let least = levels.saturating_sub(1);
    if eps >= least {
        (eps, mant)
    } else {
        (least, 0)
    }
}

/// The step a decoder takes from QCD's exponent and mantissa.
fn step_size(eps: u8, mant: u16, orient: Orient, precision: u8) -> f64 {
    let rb = i32::from(precision) + gain_bits(orient);
    f64::from(rb - i32::from(eps)).exp2() * (1.0 + f64::from(mant) / 2048.0)
}

/// log2 of a band's nominal gain (E.1.1.1): one for each direction it is
/// high-pass in.
fn gain_bits(orient: Orient) -> i32 {
    let (x, y) = orient.offsets();
    (x + y) as i32
}

/// The squared error weight of component `c` from the inverse colour
/// transform: 1 for a component outside it.
fn colour_weight(mct: bool, irreversible: bool, c: usize) -> f64 {
    if !mct || c >= 3 {
        1.0
    } else if irreversible {
        ICT_ENERGY[c]
    } else {
        RCT_ENERGY[c]
    }
}

/// Returns component `c`'s visual squared-error weight for a band.
/// [`Weighting::Distance`] squares Annex J's contrast-sensitivity weights.
/// It uses Table J.25 for colour-transform components and Table J.24 for
/// greyscale. [`Weighting::Chroma`] uses [`CHROMA_WEIGHTS`] for chroma and
/// 1 for luminance. Either is applied at the parameters' strength
/// ([`at_strength`]). Explicit `EncodeParamsBuilder::chroma_weights`
/// replace either weighting, as they are: chroma bands take them and every
/// other band takes 1.
///
/// Data, normal maps, reversible components and LL bands have weight 1.
/// No table weighs alpha, since its edges remain visible at every
/// distance: an image's alpha ([`prepare::alpha_channel`]) has the
/// parameters' alpha weight in every band, LL too, and any other component
/// past the colours has 1. So have the colours of an image of `n`
/// components, three or more, that the colour transform does not join:
/// they are neither luminance nor chroma, and Annex J has no table for
/// them.
fn visual_weight(
    params: &EncodeParams,
    mct: bool,
    n: usize,
    reversible: bool,
    c: usize,
    level: u8,
    orient: Orient,
) -> f64 {
    // Alpha follows three colours, or grey: by the image's components, not
    // by whether the colour transform joins them.
    let colours = if n >= 3 { 3 } else { 1 };
    let alpha = c >= colours;
    let untransformed = colours == 3 && !mct;
    if reversible || params.content != Content::Colour {
        return 1.0;
    }
    if prepare::alpha_channel(n) == Some(c) {
        return params.alpha_weight;
    }
    if orient == Orient::Ll || alpha || untransformed {
        return 1.0;
    }
    let chroma = mct && (c == 1 || c == 2);
    if let Some(w) = params.chroma_weights {
        return if chroma {
            w[usize::from(level.clamp(1, 5)) - 1]
        } else {
            1.0
        };
    }
    let strength = params.weighting_strength;
    match params.weighting {
        Weighting::Chroma if chroma => {
            at_strength(CHROMA_WEIGHTS[usize::from(level.clamp(1, 5)) - 1], strength)
        }
        Weighting::Off | Weighting::Chroma => 1.0,
        Weighting::Distance(ppd) => {
            let table = if mct {
                &weights::COLOUR[c]
            } else {
                &weights::ONE_COMPONENT
            };
            let a = table.weight(level, orient, f64::from(ppd));
            at_strength(a * a, strength)
        }
    }
}

/// A squared-error `weight` at `strength`, the power it is raised to: the
/// weight itself at 1, its square root at a half, and 1 at 0. The two
/// strengths a preset has are exact, so that its codestreams do not turn
/// on a platform's `pow`.
#[expect(
    clippy::float_cmp,
    reason = "the strengths a preset has are those two values, exactly"
)]
fn at_strength(weight: f64, strength: f64) -> f64 {
    if strength == 1.0 {
        weight
    } else if strength == 0.5 {
        weight.sqrt()
    } else {
        weight.powf(strength)
    }
}

/// Squared-error weights for chroma bands at decomposition levels 1 to 5,
/// used by [`Weighting::Chroma`]. Selected on a sample of Second Life
/// textures by comparing PSNR, SSIM and SSIMULACRA 2 with an OpenJPEG-based
/// viewer's uploads, at every layer, full size and three discards.
/// Weighting only the finest level scored worse. The selected weights
/// allocate more bytes to luminance at every level.
const CHROMA_WEIGHTS: [f64; 5] = [0.15, 0.3, 0.3, 0.3, 0.3];

/// Each layer's target. Under [`Layers::SecondLife`]: 600 and 2000 bytes,
/// then four times more up to the rate's share of the raw image, which is
/// the last lossy layer; then, when lossless, one more of every pass. When
/// the share is under 2000 bytes the lossy layers are 600 bytes and the
/// share, and when it is under 600 the only lossy layer is 600 bytes, above
/// the share. No byte target is above `u32::MAX`. The raw image is the one
/// handed in, at the size coded: an opaque alpha dropped leaves its share
/// to the colour.
fn targets(raw: u64, params: &EncodeParams, plan: &Plan) -> Vec<Target> {
    let rate = match &params.layers {
        Layers::Targets(t) => {
            return t
                .iter()
                .map(|l| match *l {
                    Layer::Bytes(b) => Target::Bytes(b),
                    Layer::Slope(slope) => Target::Slope(log_slope(slope)),
                    Layer::Psnr(db) => Target::Psnr(db),
                    _ => Target::All,
                })
                .collect();
        }
        Layers::SecondLife { rate } => *rate,
    };
    // A target holds at most u32::MAX bytes.
    let max = (raw as f64 * rate).min(f64::from(u32::MAX)) as u64;
    let mut t = vec![FIRST_LAYER];
    let mut b = SECOND_LAYER;
    while b < max {
        t.push(b);
        let next = b.saturating_mul(4);
        if next == b {
            break;
        }
        b = next;
    }
    if t.last().is_some_and(|&l| l < max) {
        t.push(max);
    }
    let mut out: Vec<Target> = t
        .into_iter()
        .map(|v| Target::Bytes(v.min(u64::from(u32::MAX))))
        .collect();
    if plan.comps.iter().any(|c| c.style.reversible) {
        out.push(Target::All);
    }
    out
}

/// The first two layers' sizes, the previews Second Life's viewers fetch
/// first.
const FIRST_LAYER: u64 = 600;
const SECOND_LAYER: u64 = 2000;

/// The most samples of a lossless normal map that is coded with the RCT
/// both on and off whatever the estimates say: 64x64, one code-block per
/// band, where coding twice costs little and the headers outweigh what the
/// estimate counts.
const RCT_BOTH_SAMPLES: u64 = 64 * 64;

/// How far apart, as a fraction of the smaller, the estimates of a
/// lossless normal map's bits with the RCT on and off must be for the
/// smaller to be coded alone. On a sample of Second Life textures, the
/// estimates chose the larger file only where they lay within 2.3% of each
/// other.
const RCT_MARGIN: f64 = 0.05;

/// Buckets of the histogram of hull bytes by slope.
const FORECAST_BUCKETS: usize = 1 << 12;

/// The smallest budget, the largest layer's size ([`skip_budget`]), that
/// bounds which passes are coded.
const MIN_SKIP_BUDGET: u64 = 1 << 16;

/// A lower bound on the last layer's threshold, from the bytes of the hull
/// segments coded so far by slope: the lowest slope of the highest bucket
/// whose bytes, with those of the buckets above it, exceed `budget`. Any
/// threshold below it takes every one of those segments and overfills the
/// layer; headers only add to a layer's size and more blocks only add
/// segments, so the last layer's threshold is never below it. 0 while the
/// segments coded so far fit.
fn lower_bound(forecast: &[u64], budget: u64) -> u16 {
    let mut total = 0u64;
    for (bucket, &bytes) in forecast.iter().enumerate().rev() {
        total += bytes;
        if total > budget {
            // The bucket's own lowest slope: its segments lie at or above
            // it, the threshold may lie anywhere within it.
            return (bucket << 16 >> FORECAST_BUCKETS.trailing_zeros()) as u16;
        }
    }
    0
}

/// How far above the threshold expected the slope of the set a block's
/// estimate chooses must lie for it to be the one coded on trust
/// ([`window`]), in 256ths of an octave: three eighths of one. An
/// estimate's slopes run a fifth to a half of an octave above those of
/// the sets as coded, so a set chosen by less is one the allocation would
/// mostly stop before. And how far below the threshold the set after it
/// may lie for the one coded to be coded with its refinement passes,
/// which take the block towards that set: one further below is one no
/// layer is expected to go towards.
const TRUST_MARGIN: u16 = 96;

/// How far above the threshold expected the allocation's may come before
/// blocks coded on trust are coded again ([`Skip::held`]): an octave.
/// Where the estimate holds it comes within half of one either way; where
/// the sets chosen take more than the size, each block has no shorter one
/// to fall back to, and the threshold rises by several until whole blocks
/// go.
const TRUST_DRIFT: u16 = 256;

/// The HT sets of a block to code, of those its estimated hull gives as
/// `points`, the passes up to each and its slope, where the last layer's
/// threshold is expected to be `near`: the first and the last of them.
/// `None` where no set is worth coding.
///
/// On `trust`, they are one set: the last whose slope lies above the
/// threshold, which is the one a layer at that threshold takes, or the
/// one before it where it lies above by less than [`TRUST_MARGIN`]. With
/// its refinement passes a set takes the block as far as the next would,
/// in a few more bytes, so the one before a doubtful choice loses less
/// than the choice does where it was wrong. A block with none above the
/// threshold is coded as its first, where that lies within an octave and
/// a half. The set is coded with its refinement passes where it is the
/// one before a doubtful choice, where the next set's slope lies within
/// the margin below the threshold, or where the points end with it, as
/// they do where a quality cap cuts them; otherwise as its cleanup pass
/// alone, the passes after it being a third and more of a block's coding
/// and the allocation having little use for them.
///
/// Otherwise the first is the last set whose slope lies two octaves above
/// the threshold: the threshold would have to be four times what is
/// expected for a layer to stop before it. The last is the last whose
/// slope lies no more than an octave and a half below: with its
/// refinement passes, it takes the block as far as a threshold near a
/// third of the expected one would. A block whose every set lies below
/// that is left uncoded.
fn window(
    points: impl DoubleEndedIterator<Item = (u8, u16)> + Clone,
    near: u16,
    trust: bool,
) -> Option<ht::Sets> {
    let set = |passes: u8| (u32::from(passes) - 1) / 3;
    let above = near.saturating_add(2 * 256);
    let below = near.saturating_sub(256 + 128);
    if trust {
        // The first set below the threshold: the one after the choice.
        let next = points.clone().find(|&(_, slope)| slope < near);
        let mut taken = points.clone().rev().skip_while(|&(_, slope)| slope < near);
        let ((passes, _), doubtful) = match (taken.next(), taken.next()) {
            (Some(chosen), Some(before)) if chosen.1 - near < TRUST_MARGIN => (before, true),
            (Some(chosen), _) => (chosen, false),
            (None, _) => {
                let first = points.clone().next();
                (first.filter(|&(_, slope)| slope >= below)?, false)
            }
        };
        // A set with none after it may have had one that a quality cap
        // cut, however near below.
        let towards = next.is_none_or(|(_, slope)| near - slope <= TRUST_MARGIN);
        return Some(ht::Sets {
            first: set(passes),
            last: set(passes),
            refined: doubtful || towards,
        });
    }
    let last = points.clone().rev().find(|&(_, slope)| slope >= below)?;
    let first = points.rev().find(|&(_, slope)| slope > above);
    Some(ht::Sets {
        first: first.map_or(0, |(passes, _)| set(passes)),
        last: set(last.0),
        refined: true,
    })
}

/// The slope a 16-bit log stands for.
pub(crate) fn slope_of(log: u16) -> f64 {
    ((f64::from(log) - 32768.0) / 256.0).exp2()
}

/// A slope in squared error per byte as a 16-bit log: 256 steps per
/// octave, 32768 at one, 65535 for passes that remove error in no bytes,
/// and 1 for a slope of zero or less.
pub(crate) fn log_slope(slope: f64) -> u16 {
    if slope.is_infinite() {
        u16::MAX
    } else if slope <= 0.0 {
        1
    } else {
        (slope.log2() * 256.0 + 32768.0).round().clamp(1.0, 65534.0) as u16
    }
}

/// The points [`hull_points`] works with on the stack: those of a block of
/// up to 63 passes, 22 bit-planes, which 8-bit samples come nowhere near.
const HULL_ON_STACK: usize = 64;

/// Builds a code-block's distortion-rate hull from its coded passes.
/// See Taubman and Marcellin, section 8.2. Appends points with strictly
/// decreasing slopes above `floor` to `out`. The first weight scales the
/// slopes; the second scales the recorded distortion reduction.
///
/// A reversible block's last pass always ends a point, so threshold zero
/// includes every pass. Trailing passes that add neither error reduction
/// nor bytes extend the last point. Trailing passes that add bytes get
/// their own point at the lowest slope. An irreversible block's hull ends
/// at the last pass that removes error: those after it remove none or add
/// it, so no threshold takes them, zero included.
///
/// Each segment of the hull, from one point to the next, sums the error
/// its own passes remove, and its slope is that sum over its bytes. A
/// difference of the error removed to each end would lose a low plane's
/// gain in a block of many planes: the gains fall by four a plane, and
/// past 2^53 of the first a pass's gain no longer moves an `f64` total.
fn hull_points(
    passes: &[PassOut],
    lens: &[u32],
    (weight, plain): (f64, f64),
    reversible: bool,
    floor: u16,
    out: &mut Vec<Point>,
) {
    let start = out.len();
    // (passes, bytes, distortion its segment removes) of the points so
    // far, the origin first: the first `n` of `pts`. A point is kept for
    // at most each pass and the origin, and every code-block asks, so a
    // block of as many passes as most have keeps them on the stack.
    let mut stack = [(0u8, 0u32, 0.0f64); HULL_ON_STACK];
    let mut heap = Vec::new();
    let pts: &mut [(u8, u32, f64)] = if passes.len() < HULL_ON_STACK {
        &mut stack
    } else {
        heap.resize(passes.len() + 1, (0, 0, 0.0));
        &mut heap
    };
    let mut n = 1;
    // The slope of the segment that ends at `b` and starts `bytes` from
    // the block's start. Only error removed in no bytes is infinitely
    // steep; no error removed in no bytes is flat.
    let slope = |bytes: u32, b: (u8, u32, f64)| {
        if b.1 != bytes {
            b.2 / f64::from(b.1 - bytes)
        } else if b.2 > 0.0 {
            f64::INFINITY
        } else {
            0.0
        }
    };
    // The error the passes since the last point remove.
    let mut d = 0.0;
    for (k, (p, &len)) in passes.iter().zip(lens).enumerate() {
        d += p.gain * weight;
        if d <= 0.0 {
            continue;
        }
        let mut new = (k as u8 + 1, len, d);
        d = 0.0;
        while n >= 2 {
            let (a, b) = (pts[n - 2], pts[n - 1]);
            if slope(b.1, new) >= slope(a.1, b) {
                // The point is under the hull: its segment joins the new
                // point's.
                new.2 += b.2;
                n -= 1;
            } else {
                break;
            }
        }
        pts[n] = new;
        n += 1;
    }
    let total = passes.len() as u8;
    // The last pass ended no point, so there is room for one more.
    if reversible && total > 0 && pts[n - 1].0 != total {
        let len = lens.last().copied().unwrap_or(0);
        if n > 1 && pts[n - 1].1 == len {
            pts[n - 1].0 = total;
        } else {
            pts[n] = (total, len, d);
            n += 1;
        }
    }
    let pts = &pts[..n];
    // Slopes as 16-bit logs; a point whose log does not fall below the
    // last kept one's replaces it. What the passes to each point remove
    // sums the segments to it.
    let mut removed = 0.0;
    for i in 1..pts.len() {
        let s = log_slope(slope(pts[i - 1].1, pts[i]));
        if s <= floor {
            break;
        }
        while out.len() > start && out.last().is_some_and(|q: &Point| q.slope <= s) {
            out.pop();
        }
        removed += pts[i].2;
        out.push(Point {
            passes: pts[i].0,
            len: pts[i].1,
            slope: s,
            removed: (removed / weight * plain) as f32,
        });
    }
}

#[cfg(test)]
mod tests;
