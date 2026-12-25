//! A tile's coding parameters (T.800 A.6), resolved per component, and its
//! geometry (T.800 Annex B): tile-components, resolutions, subbands,
//! precincts and code-blocks.
//!
//! The geometry lives in flat arrays, each item naming where its children
//! start in the next, so that a decoder keeps one [`Tile`] and lays each
//! tile out in it again without allocating once the arrays have grown.

use std::collections::HashMap;
use std::sync::Arc;

use crate::codestream::{Codestream, CodingStyle, CompList, Poc, Progression, Quant, Rect, Siz};
use crate::tier2::{TagTrees, Walk};
use crate::{Error, Limits, Warning, limits};

/// Resolved tile coding parameters. T.800 gives precedence to tile COC
/// over tile COD, main COC and main COD, in that order. QCC and QCD follow
/// the same order. Tile RGN and POC override their main-header versions.
/// See A.6.1 to A.6.6. `codestream::params` resolves these parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TileParams {
    /// The progression order where no POC gives one.
    pub(crate) progression: Progression,
    /// Quality layers.
    pub(crate) layers: u16,
    /// Whether the colour transform joins the first three components.
    pub(crate) mct: bool,
    /// Whether SOP marker segments may begin packets.
    pub(crate) sop: bool,
    /// Whether an EPH marker ends every packet header.
    pub(crate) eph: bool,
    /// The progression volumes, in order; none where the progression order
    /// holds throughout.
    pub(crate) pocs: Arc<[Poc]>,
    /// Each component's parameters.
    pub(crate) comps: CompList,
}

/// What a decode does with a tile's colour transform, which joins its first
/// three components ([`TileParams::colour_transform`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColourTransform {
    /// The tile has none, or a decode needs none of the components it joins.
    Absent,
    /// It is applied. T.800 G.2 and G.3 have the three share their bit
    /// depth, which the transform needs not: `one_depth` says whether they
    /// do.
    Applied { one_depth: bool },
    /// It is not applied: the image has fewer than three components, or the
    /// three differ in their wavelets or in their separation on the
    /// reference grid.
    Skipped,
}

impl ColourTransform {
    /// What a decode of tile `tile` warns of it.
    pub(crate) fn warning(self, tile: u32) -> Option<Warning> {
        match self {
            Self::Absent | Self::Applied { one_depth: true } => None,
            Self::Applied { one_depth: false } => Some(Warning::ColourTransformDepth { tile }),
            Self::Skipped => Some(Warning::ColourTransformSkipped { tile }),
        }
    }
}

impl TileParams {
    /// What a decode of the tile's first three components does with its
    /// colour transform, of an image as `siz` has it. The three must share
    /// their wavelet and, as T.800 G.2 and G.3 require, their separation on
    /// the reference grid (XRsiz and YRsiz). Components of one separation
    /// have the same samples in every tile, region and resolution, so that
    /// one rectangle lays out all three. Components of others may happen to
    /// have them too, where a tile or the image is a sample or so across,
    /// and the transform is not applied there either.
    ///
    /// A decode and a transcode both go by this, so that a transcode's
    /// output says the transform that a decode of its input applies.
    pub(crate) fn colour_transform(&self, siz: &Siz) -> ColourTransform {
        if !self.mct {
            return ColourTransform::Absent;
        }
        if self.comps.len() < 3 {
            return ColourTransform::Skipped;
        }
        let reversible = |c: usize| self.comps[c].style.reversible;
        let separation = |c: usize| (siz.components[c].dx, siz.components[c].dy);
        let depth = |c: usize| siz.components[c].precision;
        if (1..3).all(|c| reversible(c) == reversible(0) && separation(c) == separation(0)) {
            ColourTransform::Applied {
                one_depth: (1..3).all(|c| depth(c) == depth(0)),
            }
        } else {
            ColourTransform::Skipped
        }
    }

    /// The bytes a copy keeps ([`CompList::kept_bytes`]), with the
    /// progression volumes it shares.
    pub(crate) fn kept_bytes(&self) -> u64 {
        let pocs = 2 * size_of::<usize>() + self.pocs.len() * size_of::<Poc>();
        self.comps.kept_bytes().saturating_add(pocs as u64)
    }

    /// A copy, unless the system refuses the room for it
    /// ([`CompList::try_clone`]).
    pub(crate) fn try_clone(&self) -> Result<Self, std::collections::TryReserveError> {
        Ok(Self {
            progression: self.progression,
            layers: self.layers,
            mct: self.mct,
            sop: self.sop,
            eph: self.eph,
            pocs: Arc::clone(&self.pocs),
            comps: self.comps.try_clone()?,
        })
    }
}

/// One tile-component's coding parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompParams {
    pub(crate) style: CodingStyle,
    pub(crate) quant: Arc<Quant>,
    /// The ROI maxshift (T.800 Annex H), 0 for none.
    pub(crate) roi_shift: u8,
}

/// Subband orientation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Orient {
    #[default]
    Ll,
    Hl,
    Lh,
    Hh,
}

impl Orient {
    /// Horizontal and vertical high-pass flags (xob, yob).
    pub(crate) fn offsets(self) -> (u32, u32) {
        match self {
            Orient::Ll => (0, 0),
            Orient::Hl => (1, 0),
            Orient::Lh => (0, 1),
            Orient::Hh => (1, 1),
        }
    }

    /// log2 of the subband's nominal gain (T.800 E.1.1.1).
    fn gain_bits(self) -> i32 {
        match self {
            Orient::Ll => 0,
            Orient::Hl | Orient::Lh => 1,
            Orient::Hh => 2,
        }
    }
}

/// A subband of a tile-component, as [`subbands`] gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Subband {
    pub(crate) orient: Orient,
    /// Its place in the order of T.800 F.3.1, 0 the lowest LL: its step's
    /// index in QCD or QCC.
    pub(crate) index: usize,
    /// Its decomposition level, nb (T.800 B.5).
    pub(crate) level: u8,
}

/// The subbands of resolution `r` of a tile-component of `levels`
/// decomposition levels: LL at resolution 0, and HL, LH and HH above it,
/// each split from the level below (T.800 B.5), in the order of F.3.1.
pub(crate) fn subbands(levels: u8, r: u8) -> impl ExactSizeIterator<Item = Subband> {
    let orients: &[Orient] = if r == 0 {
        &[Orient::Ll]
    } else {
        &[Orient::Hl, Orient::Lh, Orient::Hh]
    };
    let (first, level) = if r == 0 {
        (0, levels)
    } else {
        (1 + 3 * (usize::from(r) - 1), levels - r + 1)
    };
    orients.iter().enumerate().map(move |(b, &orient)| Subband {
        orient,
        index: first + b,
        level,
    })
}

/// A tile's geometry and Tier-2 state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tile {
    /// The magnitude bound B the codestream laid out last declares of its
    /// HT cleanup magnitudes ([`Codestream::magnitude_bound`]), which a
    /// strict decode holds its code-blocks to ([`magnitude_bits`]).
    pub(crate) magnitude_bound: Option<u8>,
    pub(crate) comps: Vec<TileComp>,
    pub(crate) resolutions: Vec<Res>,
    pub(crate) bands: Vec<Band>,
    pub(crate) precincts: Vec<Precinct>,
    pub(crate) precinct_bands: Vec<PrecinctBand>,
    pub(crate) blocks: Vec<CodeBlock>,
    pub(crate) contributions: Vec<Contribution>,
    pub(crate) tags: TagTrees,
    /// The precincts whose later packet headers cannot be read, one bit
    /// per precinct: a packet of each was damaged or passed over, so the
    /// state those headers are coded against is not known. Empty until
    /// one is marked.
    pub(crate) broken: Vec<u64>,
    /// The first resolution of each kind of tile-component that samples
    /// none of the tile, by what lays it out, which every one alike shares.
    empty: HashMap<EmptyComp, u32>,
    /// What the code-blocks, precincts and tag trees were made for.
    made: Made,
    /// Which layout the tile-components, resolutions and subbands are: a
    /// number no other layout of any tile has had, kept where a layout is
    /// taken again whole ([`Tile::again_for`]) or of the same geometry
    /// ([`Tile::made_again`]), so that what is worked out from them may be
    /// kept with it ([`Tile::generation`]).
    generation: u64,
    /// Which laying out of them it is, renewed but where the layout is
    /// taken again whole or its subbands' quantisation comes out as it was:
    /// their quantisation may differ from the last's of the same generation
    /// ([`Tile::bands_laid`]).
    bands_laid: u64,
}

/// A layout's [`generation`](Tile::generation) no other has had.
fn new_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// What a decoder's layout made its tile's code-blocks, precincts and tag
/// trees for: the tile-components, resolutions and subbands, and the
/// limits they were checked under. A layout that comes to the same, as the
/// textures a viewer streams do texture after texture, takes them again,
/// each reset as it was made, rather than making them anew ([`Tile::lay`]).
#[derive(Clone, Debug, Default)]
struct Made {
    /// Whether the code-blocks, precincts and tag trees are those made for
    /// the rest.
    valid: bool,
    comps: Vec<TileComp>,
    resolutions: Vec<Res>,
    bands: Vec<Band>,
    limits: Option<Limits>,
    /// The tile, its image's components and its coding parameters the
    /// tile-components, resolutions and subbands the layout holds were laid
    /// for, where they are those the code-blocks, precincts and tag trees
    /// were made for: laid for them again, the layout comes to all it holds,
    /// and takes it again before working anything out ([`Tile::again_for`]).
    rect: Rect,
    components: Vec<crate::Component>,
    params: Option<TileParams>,
}

/// What laying a tile out again comes to beside the layout a tile holds
/// ([`Tile::again_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Again {
    /// All the layout holds, laid for the same tile, components, parameters
    /// and limits.
    Whole,
    /// Its tile-components, resolutions and subbands but for their
    /// quantisation.
    Geometry,
    /// Another layout, or the tile holds none it notes what it was laid
    /// for.
    Not,
}

/// Whether tile parameters `q` and `p` lay a tile out alike, but for its
/// subbands' quantisation: each tile-component's levels, code-block size
/// and precincts are the same ([`Tile::again_for`]).
fn same_geometry(q: &TileParams, p: &TileParams) -> bool {
    let shape = |s: &CodingStyle| (s.levels, s.xcb, s.ycb, s.precincts);
    q.comps.len() == p.comps.len()
        && q.comps
            .iter()
            .zip(p.comps.iter())
            .all(|(a, b)| shape(&a.style) == shape(&b.style))
}

/// What lays out a tile-component that samples none of the tile: its area
/// as `(x0, y0, x1, y1)`, its precision and its coding parameters' place.
type EmptyComp = ((u32, u32, u32, u32), u8, usize);

/// A tile-component: one component's part of the tile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TileComp {
    /// Its decomposition levels, NL.
    pub(crate) levels: u8,
    /// Its component's sample separation on the reference grid, XRsiz and
    /// YRsiz.
    pub(crate) dx: u32,
    pub(crate) dy: u32,
    /// Its first resolution in [`Tile::resolutions`]; it has `levels + 1`.
    pub(crate) res: u32,
}

/// A resolution of a tile-component (T.800 B.5, B.6).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Res {
    /// Its area on its own grid, NL - r levels below the tile-component.
    pub(crate) rect: Rect,
    /// Its precincts' size exponents, PPx and PPy.
    pub(crate) ppx: u8,
    pub(crate) ppy: u8,
    /// Precincts across and down.
    pub(crate) pw: u32,
    pub(crate) ph: u32,
    /// Its first subband in [`Tile::bands`], and how many it has: one for
    /// the lowest resolution, three for the others.
    pub(crate) bands: u32,
    pub(crate) band_count: u8,
    /// Its first precinct in [`Tile::precincts`]; it has `pw * ph`.
    pub(crate) precincts: u32,
}

/// A subband of a resolution (T.800 B.5), and its code-block grid (B.7).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Band {
    pub(crate) orient: Orient,
    /// Its area on its own grid.
    pub(crate) rect: Rect,
    /// Code-block size exponents, after the precinct's limit.
    pub(crate) xcb: u8,
    pub(crate) ycb: u8,
    /// Magnitude bit-planes, Mb (T.800 E.1.1.1).
    pub(crate) mb: i32,
    /// What T.814 8.7.3 adds to an HTJ2K codestream's magnitude bound B for
    /// the HT cleanup magnitudes of the subband, where B is 31 or less
    /// ([`magnitude_bits`]): under the irreversible wavelet its
    /// decomposition level less one, and under the reversible nothing.
    pub(crate) magb: i8,
    /// The quantisation step, for the irreversible path.
    pub(crate) step: f64,
    /// The code-block grid's first column and row, and its size.
    pub(crate) bx0: u32,
    pub(crate) by0: u32,
    pub(crate) bw: u32,
    pub(crate) bh: u32,
    /// Its first code-block in [`Tile::blocks`], row after row.
    pub(crate) blocks: u32,
}

/// A precinct (T.800 B.6): its subbands' code-blocks, and how far its
/// packets have been read.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Precinct {
    /// Its first entry in [`Tile::precinct_bands`], one for each of its
    /// resolution's subbands.
    pub(crate) bands: u32,
    /// Layers, from the first, whose packet was read whole.
    pub(crate) complete: u16,
    /// Layers, from the first, whose packet the walk has reached and will
    /// not give again.
    pub(crate) visited: u16,
}

/// The code-blocks of one subband that a precinct holds, by absolute
/// column and row in the subband's code-block grid.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PrecinctBand {
    pub(crate) bx0: u32,
    pub(crate) by0: u32,
    pub(crate) bx1: u32,
    pub(crate) by1: u32,
    /// Its tag trees (T.800 B.10.2) in [`Tile::tags`]: each code-block's
    /// first layer, and its zero bit-planes.
    pub(crate) inclusion: u32,
    pub(crate) zero_planes: u32,
}

/// No contribution: the end of a code-block's list.
pub(crate) const NONE: u32 = u32::MAX;

/// What a code-block's first codeword segment of bytes says of it, in a
/// tile-component whose code-blocks are HT ones or may be (T.814 A.4).
///
/// An HT code-block's passes before its first HT cleanup pass are
/// placeholders, which hold no bytes (T.814 B.1), so until a segment holds
/// some there is nothing to tell. In a tile-component of both kinds of
/// code-block the same segment tells which this one is, as far as a packet
/// header can: T.814 A.4 has an HT code-block's first length begin with a
/// 0, in more than three bits, and asks nothing of the lengths of T.800's
/// code-blocks, which may be written so too. Its NOTE leaves the rest to
/// the bytes: what fails as an HT code-block may be one of T.800's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Kind {
    /// No segment of it has held bytes. Of T.800's code-blocks alone,
    /// every code-block stays so.
    #[default]
    Unknown,
    /// It ended with an HT cleanup pass: an HT code-block.
    Ht,
    /// It was one of T.800's passes, in a tile-component of both kinds.
    Part1,
    /// Its lengths are an HT code-block's, in a tile-component of both
    /// kinds, and every packet's so far read the same as T.800's passes in
    /// one segment: the same bits, passes and bytes. Its first bytes end
    /// as an HT cleanup segment does, or it was told for one of T.800's as
    /// they were read. It is read on and decoded as an HT code-block, and
    /// as one of T.800's where its bytes do not decode as one.
    Either,
}

impl Kind {
    /// Whether a code-block's segments lie as an HT code-block's do
    /// (T.814 B.2).
    pub(crate) fn lies_as_ht(self) -> bool {
        matches!(self, Self::Ht | Self::Either)
    }
}

/// The flags T.800's code-blocks are decoded under in a tile-component of
/// code-block style `style` that holds both kinds (T.814 Table A.4).
pub(crate) fn part1_style(style: u8) -> u8 {
    use crate::codestream::block_style::{HT, MIXED};
    style & !(HT | MIXED)
}

impl CodeBlock {
    /// The code-block style its bytes are decoded under, of its
    /// tile-component's `style`: where that allows both kinds of
    /// code-block (T.814 Table A.4), the flags of its own kind. One no
    /// segment of bytes has told the kind of holds none, as an HT
    /// code-block of placeholder passes does; one that may be of
    /// [either](Kind::Either) kind is an HT code-block first.
    pub(crate) fn style(&self, style: u8) -> u8 {
        use crate::codestream::block_style::{HT, MIXED, VCAUSAL};
        if style & MIXED == 0 {
            style
        } else if self.kind == Kind::Part1 {
            part1_style(style)
        } else {
            style & (HT | VCAUSAL)
        }
    }

    /// Whether it is as a layout makes it: of its place alone.
    fn as_made(&self) -> bool {
        *self
            == Self {
                rect: self.rect,
                ..Self::default()
            }
    }
}

/// A code-block: its area in its subband, its Tier-2 state and the
/// contributions packets have given it.
///
/// While it is open and its resolution kept, `passes` equals `signalled`
/// between packets: every pass a header gives it, its contributions hold,
/// so that the codeword segments its headers count from `signalled` begin
/// where its contributions do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CodeBlock {
    pub(crate) rect: Rect,
    /// Whether a packet has included it.
    pub(crate) included: bool,
    /// Its length bits, Lblock (T.800 B.10.7.1), which has no bound there:
    /// a header that raises it past 65,535 is read as damage.
    pub(crate) lblock: u16,
    /// Its missing most significant bit-planes (T.800 B.10.5), from the
    /// packet that first included it: up to Mb and a region-of-interest
    /// shift together, 37 and 255 at most (Table A.26, Annex H).
    pub(crate) zero_planes: u16,
    /// Whether it takes no further contribution: one was missing, or came
    /// from a layer not kept, or it holds every pass its bit-planes allow.
    pub(crate) closed: bool,
    /// Coding passes its packet headers have given it.
    pub(crate) signalled: u32,
    /// Coding passes its contributions hold (0 where its resolution is not
    /// kept).
    pub(crate) passes: u32,
    /// Passes in its last codeword segment, as T.800's passes lie in them:
    /// an HT code-block's segments are told from its passes' places
    /// instead (T.814 B.2), and it counts none here once it is known for
    /// one.
    pub(crate) segment_passes: u32,
    /// Which coder its bytes are for, where its tile-component's style
    /// leaves that to them.
    pub(crate) kind: Kind,
    /// The passes its packet headers have given its first HT set, from
    /// its first HT cleanup pass on, up to 255: 0 before that pass has
    /// come. An HT set holds three (T.814 B.1), so that one more gives it a
    /// second set, which a codestream of the SINGLEHT set holds none of
    /// (8.3).
    pub(crate) set_passes: u8,
    /// Its first and last contributions in [`Tile::contributions`].
    pub(crate) first: u32,
    pub(crate) last: u32,
}

impl Default for CodeBlock {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            included: false,
            lblock: 3,
            zero_planes: 0,
            closed: false,
            signalled: 0,
            passes: 0,
            segment_passes: 0,
            kind: Kind::Unknown,
            set_passes: 0,
            first: NONE,
            last: NONE,
        }
    }
}

/// Coding passes a packet gives a code-block and the bytes that hold them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Contribution {
    /// Where its bytes start in the data, and how many there are.
    pub(crate) start: usize,
    pub(crate) len: u32,
    /// The coding passes they hold.
    pub(crate) passes: u16,
    /// The quality layer whose packet gave it.
    pub(crate) layer: u16,
    /// Whether it begins a codeword segment.
    pub(crate) new_segment: bool,
    /// The code-block's next contribution, or [`NONE`].
    pub(crate) next: u32,
    /// Whether the end of the data, or of its tile under T.800 B.11, cut
    /// its bytes short: they are those the data holds, and its passes the
    /// ones its packet header counts, of which a decode takes those the
    /// bytes decide alone ([`crate::tier1::Decoder::decode`]).
    pub(crate) cut: bool,
}

impl Contribution {
    /// Its bytes in the data. Tier-2 makes a contribution only of bytes
    /// the data holds, so the end does not wrap.
    pub(crate) fn range(&self) -> std::ops::Range<usize> {
        self.start..self.start + self.len as usize
    }
}

fn ceil_div_pow2(v: u64, e: u32) -> u64 {
    if e >= 64 {
        u64::from(v != 0)
    } else {
        (v + (1u64 << e) - 1) >> e
    }
}

/// `r` `e` levels down (T.800 B.5): each edge `ceil(v / 2^e)`.
pub(crate) fn rect_at_level(r: Rect, e: u32) -> Rect {
    Rect {
        x0: ceil_div_pow2(r.x0.into(), e) as u32,
        y0: ceil_div_pow2(r.y0.into(), e) as u32,
        x1: ceil_div_pow2(r.x1.into(), e) as u32,
        y1: ceil_div_pow2(r.y1.into(), e) as u32,
    }
}

/// A subband's area (T.800 B.5): `ceil((tc - 2^(nb-1) * ob) / 2^nb)`.
pub(crate) fn band_rect(tc: Rect, nb: u32, orient: Orient) -> Rect {
    let (xob, yob) = orient.offsets();
    let edge = |v: u32, ob: u32| -> u32 {
        if nb == 0 {
            return v;
        }
        let d = 1i64 << nb;
        let off = i64::from(ob) << (nb - 1);
        // Floored division by 2^nb is an arithmetic shift, which takes a
        // cycle where a division takes tens: a layout takes four for each
        // subband.
        ((i64::from(v) - off + d - 1) >> nb).max(0) as u32
    };
    Rect {
        x0: edge(tc.x0, xob),
        y0: edge(tc.y0, yob),
        x1: edge(tc.x1, xob),
        y1: edge(tc.y1, yob),
    }
}

/// 2 to the power `k`, as `f64::exp2` gives it: exactly, built from its
/// bits where it is a normal number, which a library's `exp2` takes a call
/// and a few tens of cycles to come to, for each subband of each layout.
pub(crate) fn pow2(k: i32) -> f64 {
    if (-1022..=1023).contains(&k) {
        f64::from_bits(((k + 1023) as u64) << 52)
    } else {
        f64::from(k).exp2()
    }
}

/// The magnitude bit-planes Mb (T.800 E-2) and the quantisation step
/// (E-3) of subband `index` of orientation `orient` at level `level` of a
/// tile-component of parameters `cp`, whose samples are of `precision`
/// bits.
fn quantised(
    cp: &CompParams,
    precision: i32,
    index: usize,
    level: u8,
    orient: Orient,
) -> Result<(i32, f64), Error> {
    let levels = cp.style.levels;
    let (eps, mant) = cp.quant.step(index, level, levels).ok_or(Error::Invalid {
        what: "quantisation for fewer subbands than the tile-component has",
        offset: 0,
    })?;
    let mb = cp.quant.mb(eps);
    let rb = precision + orient.gain_bits();
    let step = pow2(rb - eps) * (1.0 + f64::from(mant) / 2048.0);
    Ok((mb, step))
}

/// What T.814 8.7.3 adds to the magnitude bound B for a subband at
/// decomposition level `level` of a tile-component of parameters `cp`
/// ([`Band::magb`]).
fn magb(cp: &CompParams, level: u8) -> i8 {
    if cp.style.reversible {
        0
    } else {
        level as i8 - 1
    }
}

/// The most bits an HT cleanup magnitude of a subband may have, in a
/// codestream that declares the magnitude bound `b` (T.814 A.3.7): it lies
/// below 2^`b` where `b` passes 31 or the subband is of the reversible
/// wavelet, and otherwise below 2^min(31, `b` + nb - 1), nb the subband's
/// decomposition level, of which the subband keeps what it adds
/// ([`Band::magb`]).
pub(crate) fn magnitude_bits(b: u8, band: &Band) -> u32 {
    if b > 31 {
        u32::from(b)
    } else {
        (i32::from(b) + i32::from(band.magb)).clamp(0, 31) as u32
    }
}

/// The precincts across and down a resolution of area `rr` whose
/// precincts are 2^`ppx` by 2^`ppy` (T.800 B.6): none where it is empty.
pub(crate) fn precinct_counts(rr: Rect, ppx: u8, ppy: u8) -> (u32, u32) {
    if rr.is_empty() {
        return (0, 0);
    }
    let count = |lo: u32, hi: u32, e: u8| {
        (ceil_div_pow2(hi.into(), e.into()) - (u64::from(lo) >> e)) as u32
    };
    (count(rr.x0, rr.x1, ppx), count(rr.y0, rr.y1, ppy))
}

/// The bytes a table of `n` empty tile-components takes: each entry and
/// its control byte.
fn empty_bytes(n: u64) -> u64 {
    items::<(EmptyComp, u32)>(n).saturating_add(n)
}

/// The bytes `n` items of `T` take.
pub(crate) fn items<T>(n: u64) -> u64 {
    n.saturating_mul(size_of::<T>() as u64)
}

/// The extra storage needed for `len` items beside what `v` already holds.
fn growth<T>(v: &Vec<T>, len: u64) -> u64 {
    items::<T>(len.saturating_sub(v.capacity() as u64))
}

/// The code-blocks of subband `band` that precinct `(i, j)` of resolution
/// `res` holds, as columns and rows `(x0, y0, x1, y1)` of the subband's
/// code-block grid, ends exclusive: none where the precinct does not reach
/// the subband. `r` is the resolution's index within its component, of
/// which only whether it is 0 matters (T.800 B.6: the lowest resolution's
/// precincts are its LL band's; the others' are halved in their bands).
fn precinct_band(res: &Res, band: &Band, r: usize, i: u32, j: u32) -> (u32, u32, u32, u32) {
    let cell_x0 = (u64::from(res.rect.x0 >> res.ppx) + u64::from(i)) << res.ppx;
    let cell_y0 = (u64::from(res.rect.y0 >> res.ppy) + u64::from(j)) << res.ppy;
    let (shift, cw, ch) = if r == 0 {
        (0, 1u64 << res.ppx, 1u64 << res.ppy)
    } else {
        (1, 1u64 << (res.ppx - 1), 1u64 << (res.ppy - 1))
    };
    let x0 = (cell_x0 >> shift).max(band.rect.x0.into());
    let y0 = (cell_y0 >> shift).max(band.rect.y0.into());
    let x1 = ((cell_x0 >> shift) + cw).min(band.rect.x1.into());
    let y1 = ((cell_y0 >> shift) + ch).min(band.rect.y1.into());
    if x0 >= x1 || y0 >= y1 {
        return (0, 0, 0, 0);
    }
    (
        (x0 >> band.xcb) as u32,
        (y0 >> band.ycb) as u32,
        ceil_div_pow2(x1, band.xcb.into()) as u32,
        ceil_div_pow2(y1, band.ycb.into()) as u32,
    )
}

/// A tile-component's area on its own grid.
pub(crate) fn component_rect(tile: Rect, dx: u32, dy: u32) -> Rect {
    // Most components are not subsampled: no division, which takes tens of
    // cycles, and a decode comes to each component's area many times.
    if (dx, dy) == (1, 1) {
        return tile;
    }
    Rect {
        x0: tile.x0.div_ceil(dx),
        y0: tile.y0.div_ceil(dy),
        x1: tile.x1.div_ceil(dx),
        y1: tile.y1.div_ceil(dy),
    }
}

/// What lays a tile-component out: its component's sample separations
/// and precision, and its coding parameters, by address.
type TemplateKey = (u32, u32, u8, usize);

/// What lays out tile-component `c` of the image `siz`, whose parameters
/// are `cp`.
fn key_of(siz: &Siz, c: usize, cp: &CompParams) -> TemplateKey {
    let comp = siz.components[c];
    (
        comp.dx.into(),
        comp.dy.into(),
        comp.precision,
        std::ptr::from_ref(cp).addr(),
    )
}

/// A tile-component a layout made anew lays out in full, for a later one
/// of the same [`TemplateKey`] to copy ([`Tile::lay`]): one of the same
/// sample separations under the same parameters lies on the same grid,
/// and one of the same precision too comes to the same subbands' bit-planes
/// and steps, so that each of its resolutions, subbands, code-blocks,
/// precincts, precinct-bands and tag trees is the template's but for where
/// it names its children.
#[derive(Clone, Copy, Default)]
struct Template {
    comp: usize,
    key: TemplateKey,
    /// Its first resolution and subband.
    res: u32,
    bands: u32,
    /// The precincts, precinct-bands and code-blocks it counts, and the
    /// levels and nodes of its tag trees.
    precincts: u64,
    precinct_bands: u64,
    blocks: u64,
    tree_levels: u64,
    tree_nodes: u64,
    /// Its first code-block, precinct, precinct-band and tag tree, once
    /// made.
    first_block: u32,
    first_precinct: u32,
    first_pb: u32,
    first_tree: u32,
}

/// The templates a layout keeps: as many kinds of tile-component as an
/// image of colour, opacity and another plane may have.
const TEMPLATES: usize = 4;

#[cfg(test)]
thread_local! {
    /// Whether layouts on this thread lay every tile-component out in
    /// full, for tests that compare the copies of templates with it.
    static IN_FULL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The tile-components layouts on this thread have laid out as copies
    /// of a template, for those tests to show copies were made.
    static COPIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Whether a layout lays every tile-component out in full, copying none
/// ([`Template`]): in tests that ask for it.
fn in_full() -> bool {
    #[cfg(test)]
    return IN_FULL.get();
    #[cfg(not(test))]
    false
}

/// The tile-components a layout made anew lays out in full for others to
/// copy, at most [`TEMPLATES`] of them, the first of each key.
#[derive(Default)]
struct Templates([Option<Template>; TEMPLATES]);

/// How a layout lays out a tile-component that has resolutions of its own.
enum Role {
    /// In full, for no other to copy.
    Alone,
    /// In full, as the template in this slot, for others to copy.
    Template(usize),
    /// As a copy of this template.
    Copy(Template),
}

impl Templates {
    /// The template of key `key`, where there is one.
    fn like(&self, key: TemplateKey) -> Option<Template> {
        self.0.iter().flatten().find(|t| t.key == key).copied()
    }

    /// Keeps `t`, where there is room.
    fn add(&mut self, t: Template) {
        if let Some(slot) = self.0.iter_mut().find(|s| s.is_none()) {
            *slot = Some(t);
        }
    }

    /// Changes the template in slot `k`.
    fn set(&mut self, k: usize, f: impl FnOnce(&mut Template)) {
        if let Some(t) = &mut self.0[k] {
            f(t);
        }
    }

    /// How tile-component `c` of the image `siz`, under parameters `p`, is
    /// laid out, as its subbands were: a copy of the template of its key,
    /// that template, or alone.
    fn role(&self, siz: &Siz, p: &TileParams, c: usize) -> Role {
        if self.0[0].is_none() {
            return Role::Alone;
        }
        let key = key_of(siz, c, &p.comps[c]);
        for (k, t) in self.0.iter().enumerate() {
            match t {
                Some(t) if t.key == key && t.comp == c => return Role::Template(k),
                Some(t) if t.key == key => return Role::Copy(*t),
                _ => {}
            }
        }
        Role::Alone
    }
}

impl Tile {
    /// Lays out tile `rect`'s code-blocks and precincts, refusing more of
    /// either than the limits allow, or a layout of more bytes than they
    /// allow, before any is made. Resolutions and subbands are made first,
    /// within the byte limit but unbounded by the counts. Tile-components
    /// that sample none of the tile share their resolutions and subbands
    /// with any others alike. Memory for it that the system refuses is
    /// [`Error::OutOfMemory`].
    pub(crate) fn layout(
        &mut self,
        cs: &Codestream,
        rect: Rect,
        p: &TileParams,
    ) -> Result<(), Error> {
        self.magnitude_bound = cs.magnitude_bound;
        self.lay(&cs.siz, &cs.limits, rect, p, true)
    }

    /// As [`layout`](Self::layout), in no more than `bytes` bytes where
    /// that is less than the codestream's limits allow: a tile decoded
    /// beside others, each with a share of the limit.
    pub(crate) fn layout_within(
        &mut self,
        cs: &Codestream,
        rect: Rect,
        p: &TileParams,
        bytes: u64,
    ) -> Result<(), Error> {
        let limits = cs
            .limits
            .max_layout_bytes(bytes.min(cs.limits.max_layout_bytes));
        self.magnitude_bound = cs.magnitude_bound;
        self.lay(&cs.siz, &limits, rect, p, true)
    }

    /// As [`layout`](Self::layout), for the image `siz` describes under
    /// `limits`: what an encoder lays out before it has a codestream. Each
    /// tile-component has resolutions and subbands of its own, which the
    /// encoder fills.
    pub(crate) fn layout_with(
        &mut self,
        siz: &Siz,
        limits: &Limits,
        rect: Rect,
        p: &TileParams,
    ) -> Result<(), Error> {
        self.lay(siz, limits, rect, p, false)
    }

    /// Lays the tile out, empty tile-components alike sharing theirs where
    /// `share` says so.
    fn lay(
        &mut self,
        siz: &Siz,
        limits: &Limits,
        rect: Rect,
        p: &TileParams,
        share: bool,
    ) -> Result<(), Error> {
        let again = if share {
            self.again_for(siz, limits, rect, p)
        } else {
            Again::Not
        };
        if again == Again::Whole {
            self.contributions.clear();
            self.broken.clear();
            self.reset_made();
            return Ok(());
        }
        // Laid anew, its subbands are another laying out's, whatever their
        // quantisation comes to, unless they are kept as they were.
        let laid = std::mem::replace(&mut self.bands_laid, new_generation());
        // The code-blocks, precincts and tag trees stay until it is known
        // whether this layout takes them again.
        self.made.params = None;
        // Of the geometry it was last laid for, the tile-components,
        // resolutions and subbands are kept, and the subbands' quantisation
        // alone laid anew ([`restep`](Self::restep)): where none samples
        // none of the tile, so that none shares another's, as they share by
        // their parameters' place.
        let mut kept = again == Again::Geometry && self.empty.is_empty();
        if !kept {
            self.comps.clear();
            self.resolutions.clear();
            self.bands.clear();
        }
        self.contributions.clear();
        self.broken.clear();
        self.empty.clear();
        let limit = limits.max_layout_bytes;
        let check = |bytes: u64| limits::check("layout bytes in a tile", bytes, limit);
        // Empty tile-components have no precincts or code-blocks. Those
        // with matching geometry and parameters share one resolution and
        // subband layout. This keeps layout work proportional to the number
        // of empty components instead of their combined level count.
        let empty_key = |c: usize, cp: &CompParams| {
            let comp = siz.components[c];
            let crect = component_rect(rect, comp.dx.into(), comp.dy.into());
            let area = (crect.x0, crect.y0, crect.x1, crect.y1);
            (share && crect.is_empty())
                .then(|| (area, comp.precision, std::ptr::from_ref(cp) as usize))
        };
        // Code-blocks and precincts are numbered in 32 bits, whatever a
        // limit raised past them allows.
        let most = limits.max_code_blocks.min(u64::from(u32::MAX));
        let (mut resolutions, mut bands) = (0u64, 0u64);
        for (c, cp) in p.comps.iter().enumerate() {
            if let Some(key) = empty_key(c, cp) {
                if self.empty.contains_key(&key) {
                    continue;
                }
                self.empty.insert(key, resolutions as u32);
            }
            let levels = u64::from(cp.style.levels);
            resolutions += levels + 1;
            bands += 3 * levels + 1;
        }
        // With the lists a walk over the tile's packets keeps for each
        // resolution, which the limit counts beside the tile's own storage.
        let walk = Walk::bytes_for(resolutions);
        // A decoder's layout keeps a copy of them too ([`Made`]).
        let copies = if share { 2 } else { 1 };
        // And of the image's components and the tile's parameters, with
        // what they keep of the codestream, which tell whether a later
        // layout takes it all again ([`Made::params`]).
        let inputs = if share {
            items::<crate::Component>(siz.components.len() as u64).saturating_add(p.kept_bytes())
        } else {
            0
        };
        let headers = items::<TileComp>(p.comps.len() as u64)
            .saturating_add(items::<Res>(resolutions))
            .saturating_add(items::<Band>(bands))
            .saturating_mul(copies)
            .saturating_add(walk)
            .saturating_add(inputs);
        check(headers.saturating_add(empty_bytes(self.empty.len() as u64)))?;
        // What a decoder's copies of the layout and of its inputs grow by,
        // made once the layout is ([`Made`]).
        let made = |tile: &Self| {
            if share {
                growth(&tile.made.comps, p.comps.len() as u64)
                    .saturating_add(growth(&tile.made.resolutions, resolutions))
                    .saturating_add(growth(&tile.made.bands, bands))
                    .saturating_add(growth(&tile.made.components, siz.components.len() as u64))
                    .saturating_add(p.kept_bytes())
            } else {
                0
            }
        };
        let extra = |tile: &Self| {
            walk.saturating_add(growth(&tile.comps, p.comps.len() as u64))
                .saturating_add(growth(&tile.resolutions, resolutions))
                .saturating_add(growth(&tile.bands, bands))
                .saturating_add(made(tile))
        };
        // What is kept to be taken again goes first where it leaves no
        // room for the new layout's headers.
        if self.layout_bytes().saturating_add(extra(self)) > limit {
            if kept {
                kept = false;
                self.comps.clear();
                self.resolutions.clear();
                self.bands.clear();
            }
            self.unmake();
        }
        self.make_room(limit, extra)?;
        let mut bytes = headers.saturating_add(empty_bytes(self.empty.capacity() as u64));
        if kept {
            // Every count passed its limit as the code-blocks, precincts and
            // tag trees were made, under the same limits; the bytes, which
            // count the parameters' copy too, are checked again.
            let (blocks, precincts, precinct_bands, stepped) = self.restep(siz, p)?;
            if !stepped {
                // Every subband's bit-planes and step are as they were: what
                // was worked out from them is kept with them.
                self.bands_laid = laid;
            }
            bytes = bytes
                .saturating_add(items::<CodeBlock>(blocks))
                .saturating_add(items::<Precinct>(precincts))
                .saturating_add(items::<PrecinctBand>(precinct_bands));
            check(bytes)?;
            debug_assert!(
                self.made_for(limits),
                "a layout kept is not of the geometry made"
            );
            self.reset_made();
            self.laid_for(siz, rect, p);
            return Ok(());
        }
        self.comps.try_reserve_exact(p.comps.len())?;
        self.resolutions.try_reserve_exact(resolutions as usize)?;
        self.bands.try_reserve_exact(bands as usize)?;
        let mut blocks = 0u64;
        let mut precincts = 0u64;
        let mut precinct_bands = 0u64;
        // The tile-components laid out in full for others like them to copy.
        let mut templates = Templates::default();
        for (c, cp) in p.comps.iter().enumerate() {
            let comp = siz.components[c];
            let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
            let crect = component_rect(rect, dx, dy);
            let levels = cp.style.levels;
            let precision = i32::from(comp.precision);
            let laid = self.resolutions.len() as u32;
            let res = empty_key(c, cp).map_or(laid, |key| self.empty[&key]);
            self.comps.push(TileComp {
                levels,
                dx,
                dy,
                res,
            });
            if res != laid {
                continue;
            }
            // One that samples the tile, laid out as an earlier one is, is
            // a copy of it: where every count stays within its limit, as
            // each would as it grew, its resolutions and subbands are the
            // template's, each naming its own first subband. Otherwise it
            // is laid out in full, which fails where it should.
            let key = (share && !crect.is_empty() && !in_full()).then(|| key_of(siz, c, cp));
            let found = key.and_then(|key| templates.like(key));
            if let Some(t) = found
                && precincts + t.precincts <= most
                && blocks + t.blocks <= most
            {
                #[cfg(test)]
                COPIES.set(COPIES.get() + 1);
                let first = self.bands.len() as u32;
                for i in 0..=usize::from(levels) {
                    let mut res = self.resolutions[t.res as usize + i];
                    res.bands = res.bands - t.bands + first;
                    self.resolutions.push(res);
                }
                let from = t.bands as usize;
                self.bands
                    .extend_from_within(from..from + 1 + 3 * usize::from(levels));
                precincts += t.precincts;
                precinct_bands += t.precinct_bands;
                blocks += t.blocks;
                continue;
            }
            let first_band = self.bands.len() as u32;
            let before = (precincts, precinct_bands, blocks);
            for r in 0..=levels {
                let rr = rect_at_level(crect, u32::from(levels - r));
                let (ppx, ppy) = cp.style.precinct(r.into());
                let (pw, ph) = precinct_counts(rr, ppx, ppy);
                precincts += u64::from(pw) * u64::from(ph);
                limits::check("precincts in a tile", precincts, most)?;
                let subbands = subbands(levels, r);
                precinct_bands += u64::from(pw) * u64::from(ph) * subbands.len() as u64;
                let (xcb, ycb) = cp.style.block_size(r);
                self.resolutions.push(Res {
                    rect: rr,
                    ppx,
                    ppy,
                    pw,
                    ph,
                    bands: self.bands.len() as u32,
                    band_count: subbands.len() as u8,
                    precincts: 0,
                });
                for Subband {
                    orient,
                    index,
                    level,
                } in subbands
                {
                    let band = band_rect(crect, level.into(), orient);
                    let (mb, step) = quantised(cp, precision, index, level, orient)?;
                    let (bx0, by0, bw, bh) = if band.is_empty() {
                        (0, 0, 0, 0)
                    } else {
                        let bx0 = band.x0 >> xcb;
                        let by0 = band.y0 >> ycb;
                        let bw = ceil_div_pow2(band.x1.into(), xcb.into()) as u32 - bx0;
                        let bh = ceil_div_pow2(band.y1.into(), ycb.into()) as u32 - by0;
                        (bx0, by0, bw, bh)
                    };
                    blocks += u64::from(bw) * u64::from(bh);
                    limits::check("code-blocks in a tile", blocks, most)?;
                    self.bands.push(Band {
                        orient,
                        rect: band,
                        xcb,
                        ycb,
                        mb,
                        magb: magb(cp, level),
                        step,
                        bx0,
                        by0,
                        bw,
                        bh,
                        blocks: 0,
                    });
                }
            }
            if let (Some(key), None) = (key, found) {
                templates.add(Template {
                    comp: c,
                    key,
                    res: laid,
                    bands: first_band,
                    precincts: precincts - before.0,
                    precinct_bands: precinct_bands - before.1,
                    blocks: blocks - before.2,
                    ..Template::default()
                });
            }
        }
        bytes = bytes
            .saturating_add(items::<CodeBlock>(blocks))
            .saturating_add(items::<Precinct>(precincts))
            .saturating_add(items::<PrecinctBand>(precinct_bands));
        check(bytes)?;
        // Of the same geometry under the same limits, every check after
        // this passed when they were made, and the code-blocks, precincts
        // and tag trees come out as they did: their state is reset.
        if share && self.made_for(limits) {
            self.made_again();
            self.laid_for(siz, rect, p);
            return Ok(());
        }
        // Made anew, its code-blocks are another layout's, whatever they
        // come to.
        self.generation = new_generation();
        self.unmake();
        // Each precinct-band's two tag trees, sized as they will be made,
        // resolution by resolution; a copy's are its template's.
        let (mut levels, mut nodes) = (0u64, 0u64);
        let trees = |levels, nodes| TagTrees::bytes_for(2 * precinct_bands, levels, nodes);
        let mut next = 0;
        for c in 0..self.comps.len() {
            let tc = self.comps[c];
            if tc.res < next {
                continue;
            }
            next = tc.res + u32::from(tc.levels) + 1;
            let role = templates.role(siz, p, c);
            if let Role::Copy(t) = role {
                let (l, n) = (levels + t.tree_levels, nodes + t.tree_nodes);
                // Every count on the way was less.
                if check(bytes.saturating_add(trees(l, n))).is_ok() {
                    (levels, nodes) = (l, n);
                    continue;
                }
            }
            let before = (levels, nodes);
            for res in &self.resolutions[tc.res as usize..next as usize] {
                let r = usize::from(res.band_count > 1);
                for j in 0..res.ph {
                    for i in 0..res.pw {
                        for band in self.res_bands(res) {
                            let (bx0, by0, bx1, by1) = precinct_band(res, band, r, i, j);
                            let (l, n) = TagTrees::size(bx1 - bx0, by1 - by0);
                            levels += 2 * l;
                            nodes += 2 * n;
                        }
                    }
                }
                check(bytes.saturating_add(trees(levels, nodes)))?;
            }
            if let Role::Template(k) = role {
                let (l, n) = (levels - before.0, nodes - before.1);
                templates.set(k, |t| (t.tree_levels, t.tree_nodes) = (l, n));
            }
        }
        // Make the code-blocks and precincts only once every count has
        // passed its limit. Each old array can be larger than the new
        // layout needs, so their capacities must also fit together, with
        // the copies made after them.
        self.make_room(limit, |tile| {
            walk.saturating_add(growth(&tile.blocks, blocks))
                .saturating_add(growth(&tile.precincts, precincts))
                .saturating_add(growth(&tile.precinct_bands, precinct_bands))
                .saturating_add(tile.tags.growth(2 * precinct_bands, levels, nodes))
                .saturating_add(made(tile))
        })?;
        // A count past the address space is memory no system has.
        let room = |n: u64| usize::try_from(n).map_err(|_| Error::OutOfMemory);
        self.blocks.try_reserve_exact(room(blocks)?)?;
        self.precincts.try_reserve_exact(room(precincts)?)?;
        self.precinct_bands
            .try_reserve_exact(room(precinct_bands)?)?;
        self.tags.reserve(
            room(precinct_bands.saturating_mul(2))?,
            room(levels)?,
            room(nodes)?,
        )?;
        // Each tile-component's subbands' code-blocks, in the subbands'
        // order: a copy's are its template's.
        let mut next = 0;
        for c in 0..self.comps.len() {
            let tc = self.comps[c];
            if tc.res < next {
                continue;
            }
            next = tc.res + u32::from(tc.levels) + 1;
            let first = self.resolutions[tc.res as usize].bands as usize;
            let count = 1 + 3 * usize::from(tc.levels);
            let role = templates.role(siz, p, c);
            if let Role::Copy(t) = role {
                let made = self.blocks.len() as u32;
                let from = t.first_block as usize;
                self.blocks
                    .extend_from_within(from..from + t.blocks as usize);
                for i in 0..count {
                    let blocks = self.bands[t.bands as usize + i].blocks;
                    self.bands[first + i].blocks = blocks - t.first_block + made;
                }
                continue;
            }
            if let Role::Template(k) = role {
                let made = self.blocks.len() as u32;
                templates.set(k, |t| t.first_block = made);
            }
            for band in &mut self.bands[first..first + count] {
                band.blocks = self.blocks.len() as u32;
                let (rect, xcb, ycb) = (band.rect, band.xcb, band.ycb);
                for j in 0..band.bh {
                    let by = band.by0 + j;
                    let y0 = (by << ycb).max(rect.y0);
                    let y1 = ((u64::from(by) + 1) << ycb).min(rect.y1.into()) as u32;
                    // A row at a time, of a length known, with no test of
                    // the room for each: a layout of a large texture makes
                    // thousands.
                    let row = (band.bx0..band.bx0 + band.bw).map(|bx| CodeBlock {
                        rect: Rect {
                            x0: (bx << xcb).max(rect.x0),
                            y0,
                            x1: ((u64::from(bx) + 1) << xcb).min(rect.x1.into()) as u32,
                            y1,
                        },
                        ..CodeBlock::default()
                    });
                    self.blocks.extend(row);
                }
            }
        }
        // Each resolution once: those a tile-component shares with an
        // earlier one lie before the next to lay.
        // A copy's precincts, precinct-bands and tag trees are its
        // template's, each naming its own.
        let mut next = 0;
        for c in 0..self.comps.len() {
            let tc = self.comps[c];
            if tc.res < next {
                continue;
            }
            next = tc.res + u32::from(tc.levels) + 1;
            let role = templates.role(siz, p, c);
            if let Role::Copy(t) = role {
                self.copy_precincts(&t, tc);
                continue;
            }
            if let Role::Template(k) = role {
                let made = (
                    self.precincts.len() as u32,
                    self.precinct_bands.len() as u32,
                    self.tags.count(),
                );
                templates.set(k, |t| (t.first_precinct, t.first_pb, t.first_tree) = made);
            }
            for r in 0..=usize::from(tc.levels) {
                let ri = tc.res as usize + r;
                self.resolutions[ri].precincts = self.precincts.len() as u32;
                let res = self.resolutions[ri];
                for j in 0..res.ph {
                    for i in 0..res.pw {
                        self.precinct(&res, r, i, j);
                    }
                }
            }
        }
        if share {
            self.made_now(limits);
            self.laid_for(siz, rect, p);
        }
        Ok(())
    }

    /// What laying out tile `rect` of the image `siz`, its coding parameters
    /// `p`, under `limits` comes to beside the layout the tile holds, laid
    /// for the tile, components and parameters it notes ([`Made::params`]):
    /// all of it, which is then taken again, its code-blocks, precincts and
    /// tag trees reset as they were made, and nothing worked out anew; or
    /// its tile-components, resolutions and subbands, so that it takes its
    /// code-blocks, precincts and tag trees again
    /// ([`made_again`](Self::made_again)), where the parameters differ in
    /// nothing but what leaves each tile-component's levels, code-block
    /// size and precincts as they are, such as their quantisation, as one
    /// texture's do from another's of its kind.
    fn again_for(&self, siz: &Siz, limits: &Limits, rect: Rect, p: &TileParams) -> Again {
        match self.laid_for_as(siz, limits, rect) {
            Some(q) if q == p => Again::Whole,
            Some(q) if same_geometry(q, p) => Again::Geometry,
            _ => Again::Not,
        }
    }

    /// Whether laying out tile `rect` of the image `siz`, its coding
    /// parameters `p`, under `limits` would lay out this layout's
    /// tile-components, resolutions and subbands, whatever their
    /// quantisation ([`again_for`](Self::again_for)).
    pub(crate) fn lays_out_as(
        &self,
        siz: &Siz,
        limits: &Limits,
        rect: Rect,
        p: &TileParams,
    ) -> bool {
        self.laid_for_as(siz, limits, rect)
            .is_some_and(|q| same_geometry(q, p))
    }

    /// The parameters the layout was laid for ([`Made::params`]), where it
    /// was laid for tile `rect` of an image of the components `siz`
    /// describes, under `limits`, as its code-blocks, precincts and tag
    /// trees were made.
    fn laid_for_as(&self, siz: &Siz, limits: &Limits, rect: Rect) -> Option<&TileParams> {
        let made = &self.made;
        // The cheap tests first: a decoder that meets textures of other
        // sizes or depths turns them away before the parameters.
        let same = made.valid
            && made.rect == rect
            && made.components[..] == siz.components[..]
            && made.limits.as_ref() == Some(limits);
        made.params.as_ref().filter(|_| same)
    }

    /// Lays out the subbands' quantisation anew from the parameters `p` of
    /// a tile of the image `siz`, the tile-components, resolutions and
    /// subbands being those of their geometry ([`Again::Geometry`]), as a
    /// layout made anew comes to it: each subband's bit-planes and step,
    /// failing where [`lay`](Self::lay) fails for a step the parameters do
    /// not give. Gives the code-blocks, precincts and precinct-bands the
    /// layout counts, and whether any subband's bit-planes or step changed.
    fn restep(&mut self, siz: &Siz, p: &TileParams) -> Result<(u64, u64, u64, bool), Error> {
        let (mut blocks, mut precincts, mut precinct_bands) = (0u64, 0u64, 0u64);
        let mut stepped = false;
        // The last tile-component whose steps were worked out, by what
        // they are worked out from, and its first subband: one after it of
        // the same precision, parameters and levels comes to the same,
        // subband by subband.
        let mut like: Option<((i32, usize, u8), usize)> = None;
        for (c, cp) in p.comps.iter().enumerate() {
            let precision = i32::from(siz.components[c].precision);
            let tc = self.comps[c];
            let key = (precision, std::ptr::from_ref(cp).addr(), tc.levels);
            let first = self.resolutions[tc.res as usize].bands as usize;
            let from = like.filter(|&(k, _)| k == key).map(|(_, from)| from);
            for r in 0..=tc.levels {
                let res = self.resolutions[tc.res as usize + usize::from(r)];
                let count = u64::from(res.pw) * u64::from(res.ph);
                precincts += count;
                precinct_bands += count * u64::from(res.band_count);
                for (k, s) in subbands(tc.levels, r).enumerate() {
                    let at = res.bands as usize + k;
                    let (mb, step) = match from {
                        Some(from) => {
                            let band = &self.bands[from + at - first];
                            (band.mb, band.step)
                        }
                        None => quantised(cp, precision, s.index, s.level, s.orient)?,
                    };
                    let magb = magb(cp, s.level);
                    let band = &mut self.bands[at];
                    blocks += u64::from(band.bw) * u64::from(band.bh);
                    stepped |=
                        band.mb != mb || band.step.to_bits() != step.to_bits() || band.magb != magb;
                    (band.mb, band.step, band.magb) = (mb, step, magb);
                }
            }
            if from.is_none() {
                like = Some((key, first));
            }
        }
        Ok((blocks, precincts, precinct_bands, stepped))
    }

    /// Whether the layout can be taken again whole: it was laid for a tile,
    /// components and parameters it notes ([`laid_for`](Self::laid_for)).
    pub(crate) fn can_lay_again(&self) -> bool {
        self.made.valid && self.made.params.is_some()
    }

    /// Which laying out of the tile-components, resolutions and subbands the
    /// layout holds: the same number where it was taken again whole, or of
    /// its geometry with every subband's bit-planes and step as they were,
    /// and where they were laid out anew one no layout of any tile has had.
    pub(crate) fn bands_laid(&self) -> u64 {
        self.bands_laid
    }

    /// Which layout the tile-components, resolutions and subbands are: the
    /// same number where a layout was taken again, whole or with its
    /// subbands' quantisation alone laid anew
    /// ([`made_again`](Self::made_again)), and where its code-blocks are
    /// made anew one no layout of any tile has had.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Notes the tile, components and parameters the layout was just laid
    /// for, where its code-blocks, precincts and tag trees are those made
    /// for it ([`again_for`](Self::again_for)). Where the system refuses
    /// the room for the components or the parameters, the layout is not
    /// taken again whole.
    fn laid_for(&mut self, siz: &Siz, rect: Rect, p: &TileParams) {
        let made = &mut self.made;
        if !made.valid {
            return;
        }
        made.components.clear();
        if made
            .components
            .try_reserve_exact(siz.components.len())
            .is_err()
        {
            return;
        }
        made.components.extend_from_slice(&siz.components);
        made.rect = rect;
        made.params = p.try_clone().ok();
    }

    /// Whether the code-blocks, precincts and tag trees were made for the
    /// tile-components, resolutions and subbands just laid, of which the
    /// quantisation may differ, under `limits`.
    fn made_for(&self, limits: &Limits) -> bool {
        let made = &self.made;
        let same_res = |a: &Res, b: &Res| {
            (a.rect, a.ppx, a.ppy, a.pw, a.ph, a.bands, a.band_count)
                == (b.rect, b.ppx, b.ppy, b.pw, b.ph, b.bands, b.band_count)
        };
        let same_band = |a: &Band, b: &Band| {
            (a.orient, a.rect, a.xcb, a.ycb, a.bx0, a.by0, a.bw, a.bh)
                == (b.orient, b.rect, b.xcb, b.ycb, b.bx0, b.by0, b.bw, b.bh)
        };
        made.valid
            && made.limits.as_ref() == Some(limits)
            && made.comps == self.comps
            && made.resolutions.len() == self.resolutions.len()
            && made.bands.len() == self.bands.len()
            && self
                .resolutions
                .iter()
                .zip(&made.resolutions)
                .all(|(a, b)| same_res(a, b))
            && self
                .bands
                .iter()
                .zip(&made.bands)
                .all(|(a, b)| same_band(a, b))
    }

    /// Takes the code-blocks, precincts and tag trees made for this layout
    /// again ([`made_for`](Self::made_for)), each as it was made.
    fn made_again(&mut self) {
        for (res, made) in self.resolutions.iter_mut().zip(&self.made.resolutions) {
            res.precincts = made.precincts;
        }
        for (band, made) in self.bands.iter_mut().zip(&self.made.bands) {
            band.blocks = made.blocks;
        }
        self.reset_made();
    }

    /// Resets the code-blocks, precincts and tag trees as they were made.
    ///
    /// Of the code-blocks, only those a packet has included: Tier-2
    /// changes a code-block only as a packet includes it, and then its
    /// contributions and its closing, and puts back no more than it
    /// changed, so one never included is as it was made. A large
    /// texture's prefix includes few of its thousands, and reading a flag
    /// takes less than writing a block.
    fn reset_made(&mut self) {
        for cb in &mut self.blocks {
            if cb.included {
                *cb = CodeBlock {
                    rect: cb.rect,
                    ..CodeBlock::default()
                };
            }
        }
        debug_assert!(
            self.blocks.iter().all(CodeBlock::as_made),
            "a code-block never included has changed"
        );
        for p in &mut self.precincts {
            p.complete = 0;
            p.visited = 0;
        }
        self.tags.reset();
    }

    /// Lets the code-blocks, precincts and tag trees go, and what they were
    /// made for, keeping their storage.
    fn unmake(&mut self) {
        self.made.valid = false;
        self.made.params = None;
        self.made.components.clear();
        self.made.comps.clear();
        self.made.resolutions.clear();
        self.made.bands.clear();
        self.precincts.clear();
        self.precinct_bands.clear();
        self.blocks.clear();
        self.tags.clear();
    }

    /// Notes what the code-blocks, precincts and tag trees were just made
    /// for, under `limits`.
    ///
    /// The copies take no more than they hold, as the limits counted them:
    /// where the system refuses that, the layout is not taken again.
    fn made_now(&mut self, limits: &Limits) {
        let made = &mut self.made;
        made.comps.clear();
        made.resolutions.clear();
        made.bands.clear();
        let room = made.comps.try_reserve_exact(self.comps.len()).is_ok()
            && made
                .resolutions
                .try_reserve_exact(self.resolutions.len())
                .is_ok()
            && made.bands.try_reserve_exact(self.bands.len()).is_ok();
        if !room {
            return;
        }
        made.comps.extend_from_slice(&self.comps);
        made.resolutions.extend_from_slice(&self.resolutions);
        made.bands.extend_from_slice(&self.bands);
        made.limits = Some(*limits);
        made.valid = true;
    }

    /// Makes the precincts, precinct-bands and tag trees of tile-component
    /// `tc`, a copy of template `t`, as copies of the template's, each
    /// naming its own.
    fn copy_precincts(&mut self, t: &Template, tc: TileComp) {
        let made = self.precincts.len() as u32;
        let made_pb = self.precinct_bands.len() as u32;
        let made_tree = self.tags.count();
        let (from, from_res) = (t.first_precinct, t.res as usize);
        for r in 0..=usize::from(tc.levels) {
            let precincts = self.resolutions[from_res + r].precincts;
            self.resolutions[tc.res as usize + r].precincts = precincts - from + made;
        }
        let precincts = from as usize..from as usize + t.precincts as usize;
        self.precincts.extend_from_within(precincts);
        for p in &mut self.precincts[made as usize..] {
            p.bands = p.bands - t.first_pb + made_pb;
        }
        let bands = t.first_pb as usize..t.first_pb as usize + t.precinct_bands as usize;
        self.precinct_bands.extend_from_within(bands);
        for pb in &mut self.precinct_bands[made_pb as usize..] {
            pb.inclusion = pb.inclusion - t.first_tree + made_tree;
            pb.zero_planes = pb.zero_planes - t.first_tree + made_tree;
        }
        let trees = 2 * t.precinct_bands as u32;
        self.tags.copy(t.first_tree..t.first_tree + trees);
    }

    fn precinct(&mut self, res: &Res, r: usize, i: u32, j: u32) {
        self.precincts.push(Precinct {
            bands: self.precinct_bands.len() as u32,
            complete: 0,
            visited: 0,
        });
        for b in 0..usize::from(res.band_count) {
            let band = self.bands[res.bands as usize + b];
            let (bx0, by0, bx1, by1) = precinct_band(res, &band, r, i, j);
            let inclusion = self.tags.add(bx1 - bx0, by1 - by0);
            let zero_planes = self.tags.add(bx1 - bx0, by1 - by0);
            self.precinct_bands.push(PrecinctBand {
                bx0,
                by0,
                bx1,
                by1,
                inclusion,
                zero_planes,
            });
        }
    }

    /// Checks the retained layout and `extra` bytes needed for its next
    /// allocations. Discards unused capacity only where keeping it would
    /// exceed the limit, preserving the layout already built.
    fn make_room(&mut self, limit: u64, extra: impl Fn(&Self) -> u64) -> Result<(), Error> {
        let mut bytes = self.layout_bytes().saturating_add(extra(self));
        if bytes > limit {
            self.shrink_to_fit();
            bytes = self.layout_bytes().saturating_add(extra(self));
        }
        limits::check("layout bytes in a tile", bytes, limit)
    }

    /// Releases unused capacity without changing the layout or packet state.
    pub(crate) fn shrink_to_fit(&mut self) {
        self.comps.shrink_to_fit();
        self.resolutions.shrink_to_fit();
        self.bands.shrink_to_fit();
        self.precincts.shrink_to_fit();
        self.precinct_bands.shrink_to_fit();
        self.blocks.shrink_to_fit();
        self.contributions.shrink_to_fit();
        self.broken.shrink_to_fit();
        self.tags.shrink_to_fit();
        self.empty.shrink_to_fit();
        self.made.comps.shrink_to_fit();
        self.made.resolutions.shrink_to_fit();
        self.made.bands.shrink_to_fit();
        self.made.components.shrink_to_fit();
    }

    /// The bytes the layout holds, including its contributions.
    pub(crate) fn layout_bytes(&self) -> u64 {
        fn held<T>(v: &Vec<T>) -> u64 {
            items::<T>(v.capacity() as u64)
        }
        held(&self.comps)
            + held(&self.resolutions)
            + held(&self.bands)
            + held(&self.precincts)
            + held(&self.precinct_bands)
            + held(&self.blocks)
            + held(&self.contributions)
            + held(&self.made.comps)
            + held(&self.made.resolutions)
            + held(&self.made.bands)
            + held(&self.made.components)
            + self.made.params.as_ref().map_or(0, TileParams::kept_bytes)
            + held(&self.broken)
            + self.tags.bytes()
            + empty_bytes(self.empty.capacity() as u64)
    }

    /// Whether precinct `p`'s later packet headers cannot be read.
    pub(crate) fn is_broken(&self, p: u32) -> bool {
        let (word, bit) = (p as usize / 64, p % 64);
        self.broken.get(word).is_some_and(|w| w >> bit & 1 != 0)
    }

    /// Marks precinct `p` as one whose later packet headers cannot be
    /// read, or clears the mark.
    pub(crate) fn set_broken(&mut self, p: u32, broken: bool) {
        let (word, bit) = (p as usize / 64, p % 64);
        if self.broken.len() <= word {
            if !broken {
                return;
            }
            self.broken.resize(self.precincts.len().div_ceil(64), 0);
        }
        if broken {
            self.broken[word] |= 1 << bit;
        } else {
            self.broken[word] &= !(1 << bit);
        }
    }

    /// Component `c`'s resolutions.
    pub(crate) fn comp_resolutions(&self, c: usize) -> &[Res] {
        let tc = &self.comps[c];
        let start = tc.res as usize;
        &self.resolutions[start..=(start + usize::from(tc.levels))]
    }

    /// A resolution's subbands.
    pub(crate) fn res_bands(&self, res: &Res) -> &[Band] {
        let start = res.bands as usize;
        &self.bands[start..start + usize::from(res.band_count)]
    }

    /// A resolution's precincts.
    pub(crate) fn res_precincts(&self, res: &Res) -> &[Precinct] {
        let start = res.precincts as usize;
        &self.precincts[start..start + (res.pw * res.ph) as usize]
    }

    /// A subband's code-blocks, row after row.
    pub(crate) fn band_blocks(&self, band: &Band) -> &[CodeBlock] {
        let start = band.blocks as usize;
        &self.blocks[start..start + (band.bw * band.bh) as usize]
    }

    /// A code-block's contributions, in order.
    pub(crate) fn block_contributions<'t>(
        &'t self,
        cb: &CodeBlock,
    ) -> impl Iterator<Item = &'t Contribution> + 't {
        let mut next = cb.first;
        std::iter::from_fn(move || {
            let c = self.contributions.get(next as usize)?;
            next = c.next;
            Some(c)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Capacity an earlier layout left is kept only where it fits the
    /// limit beside the packet walk the limit also counts, so a layout at
    /// its least limit keeps no more than a fresh one.
    #[test]
    fn kept_capacity_fits_beside_the_walk() {
        use crate::{EncodeParams, Encoder, ImageRef, Mode};

        let pixels = [128u8; 64 * 64];
        let bytes = Encoder::new(
            EncodeParams::builder()
                .reversible(true)
                .levels(2)
                .build()
                .unwrap(),
        )
        .encode(&ImageRef::new(&pixels, 64, 64, 64, 1))
        .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let (p, rect) = (cs.tile_params(0), cs.siz.tile_rect(0));
        let lay = |tile: &mut Tile, limit: u64| {
            let limits = Limits::default().max_layout_bytes(limit);
            tile.lay(&cs.siz, &limits, rect, p, true)
        };
        // The least limit a fresh layout takes.
        let (mut low, mut high) = (0u64, 1 << 30);
        while low < high {
            let mid = low + (high - low) / 2;
            if lay(&mut Tile::default(), mid).is_ok() {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        let limit = low;
        let mut fresh = Tile::default();
        lay(&mut fresh, limit).unwrap();
        let walk = Walk::bytes_for(fresh.resolutions.len() as u64);
        assert!(walk > 0);
        // Every amount of spare code-block capacity up to past the walk's.
        let most = walk as usize / size_of::<CodeBlock>() + 2;
        for spare in 1..=most {
            let mut tile = Tile::default();
            lay(&mut tile, u64::MAX).unwrap();
            tile.blocks.reserve_exact(spare);
            lay(&mut tile, limit).unwrap();
            assert!(
                tile.layout_bytes() + walk <= limit,
                "{spare} spare blocks: {} laid out and {walk} walked under {limit}",
                tile.layout_bytes()
            );
        }
    }

    /// A codestream of one tile `size` samples square, of `components`
    /// 8-bit components alike, of `levels` decomposition levels and
    /// code-blocks of `block` + 2 bits a side.
    fn square(size: u32, components: usize, levels: u8, block: u8) -> Codestream {
        let comps = vec![(7, 1, 1); components];
        let cod = [0, 0, 0, 1, 0, levels, block, block, 0, 1];
        let mut qcd = vec![0x40];
        qcd.extend((0..=3 * usize::from(levels)).map(|i| ((8 + i % 3) as u8) << 3));
        parsed_with(
            [size, size, 0, 0, size, size, 0, 0],
            &comps,
            &cod,
            &qcd,
            &[],
        )
    }

    /// Lays `cs`'s tile out into `tile`, as a decoder does, in no more
    /// than `limit` bytes.
    fn lay_under(tile: &mut Tile, cs: &Codestream, limit: u64) -> Result<(), Error> {
        let limits = Limits::default().max_layout_bytes(limit);
        tile.lay(
            &cs.siz,
            &limits,
            cs.siz.tile_rect(0),
            cs.tile_params(0),
            true,
        )
    }

    /// The least limit under which a layout `fits`.
    fn least_limit(fits: impl Fn(u64) -> bool) -> u64 {
        let (mut low, mut high) = (0u64, 1 << 30);
        while low < high {
            let mid = low + (high - low) / 2;
            if fits(mid) {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        low
    }

    /// A tile that held the layout of an image of many components lays
    /// out one of fewer under the least limit a fresh tile takes: the
    /// components the earlier layout was made for go with it.
    #[test]
    fn a_layout_of_fewer_components_fits_where_a_fresh_one_does() {
        let (many, one) = (square(64, 4096, 2, 2), square(64, 1, 2, 2));
        let limit = least_limit(|limit| lay_under(&mut Tile::default(), &one, limit).is_ok());
        let mut tile = Tile::default();
        lay_under(&mut tile, &many, 1 << 40).unwrap();
        assert_eq!(tile.made.components.len(), 4096);
        lay_under(&mut tile, &one, limit).unwrap();
        assert_eq!(tile.made.components.len(), 1);
    }

    /// The parameters a decoder's layout keeps, to tell whether a later
    /// layout takes it again, count what they keep of the codestream, which
    /// may be gone: the main header's list a tile's refers to, and each
    /// quantisation once, however many components take it.
    #[test]
    fn kept_parameters_count_what_they_keep_of_the_codestream() {
        let levels = 3u8;
        let steps = |shift: usize| {
            (0..=3 * usize::from(levels)).map(move |i| ((8 + (i + shift) % 3) as u8) << 3)
        };
        let qcd: Vec<u8> = std::iter::once(0x40).chain(steps(0)).collect();
        let cod = [0, 0, 0, 1, 0, levels, 2, 2, 0, 1];
        let comps = vec![(7, 1, 1); 16];
        let sizes = [32, 32, 0, 0, 32, 32, 0, 0];
        // Components 1 to 15 quantised each by a QCC of its own, or each of
        // a level fewer by a COC and quantised as the rest.
        let qccs: Vec<(u16, Vec<u8>)> = (1..16u8)
            .map(|c| (0xFF5D, [c, 0x40].into_iter().chain(steps(1)).collect()))
            .collect();
        let cocs: Vec<(u16, Vec<u8>)> = (1..16u8)
            .map(|c| (0xFF53, vec![c, 0, levels - 1, 2, 2, 0, 1]))
            .collect();
        let own = parsed_with_segments(sizes, &comps, &cod, &qcd, &qccs);
        let alike = parsed_with_segments(sizes, &comps, &cod, &qcd, &cocs);
        let quant = ((3 * usize::from(levels) + 1) * size_of::<(u8, u16)>()) as u64;
        let named = (15 * size_of::<(u16, CompParams)>()) as u64;
        let (own_bytes, alike_bytes) = (
            own.tile_params(0).kept_bytes(),
            alike.tile_params(0).kept_bytes(),
        );
        // Each component's list entry, and the steps of sixteen
        // quantisations against those of one, with a few words for the
        // structures that hold them.
        assert!(own_bytes >= named + 16 * quant, "{own_bytes}");
        assert!(alike_bytes >= named + quant, "{alike_bytes}");
        assert!(alike_bytes < named + 2 * quant + 256, "{alike_bytes}");
        // The layout counts them while it keeps them.
        for cs in [&own, &alike] {
            let mut tile = Tile::default();
            lay_under(&mut tile, cs, 1 << 30).unwrap();
            let held = tile.layout_bytes();
            let kept = tile.made.params.take().expect("kept").kept_bytes();
            assert_eq!(held - tile.layout_bytes(), kept);
        }
    }

    /// A layout made anew in a tile that keeps spare storage, as a decode's
    /// contributions leave it, holds no more than the limit beside the
    /// walk under any limit it passes: the copies a decoder's layout makes
    /// of itself count with the code-blocks and precincts made before them.
    #[test]
    fn a_layout_made_anew_fits_the_limit_with_its_copies() {
        let (small, large) = (square(8, 1, 0, 4), square(64, 3, 4, 0));
        for spare in [256, 1024] {
            let kept = || {
                let mut tile = Tile::default();
                lay_under(&mut tile, &small, 1 << 40).unwrap();
                tile.contributions.reserve_exact(spare);
                tile
            };
            let least = least_limit(|limit| lay_under(&mut kept(), &large, limit).is_ok());
            let room = items::<Contribution>(spare as u64);
            for limit in (least..least + room + 16_384).step_by(32) {
                let mut tile = kept();
                if lay_under(&mut tile, &large, limit).is_ok() {
                    let walk = Walk::bytes_for(tile.resolutions.len() as u64);
                    assert!(
                        tile.layout_bytes() + walk <= limit,
                        "{spare} spare: {} laid out and {walk} walked under {limit}",
                        tile.layout_bytes()
                    );
                }
            }
        }
    }

    /// A decoder's layout of the geometry and limits its code-blocks,
    /// precincts and tag trees were made for takes them again, each as a
    /// fresh layout makes it whatever a read of packets left in them; of
    /// other geometry or limits it makes them anew.
    #[test]
    fn a_layout_taken_again_is_as_a_fresh_one() {
        use crate::{EncodeParams, Encoder, ImageRef, Mode};

        let encode = |w: u32, h: u32, reversible: bool| {
            let pixels: Vec<u8> = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .build()
                .unwrap();
            Encoder::new(params)
                .encode(&ImageRef::new(&pixels, w, h, (w * 3) as usize, 3))
                .unwrap()
        };
        // Two tiles of other sizes, and one of the first's size quantised
        // otherwise, whose subbands' steps differ.
        let (a, b, q) = (
            encode(96, 80, false),
            encode(80, 96, false),
            encode(96, 80, true),
        );
        let a = Codestream::parse(&a, Mode::Strict).unwrap();
        let b = Codestream::parse(&b, Mode::Strict).unwrap();
        let q = Codestream::parse(&q, Mode::Strict).unwrap();
        let lay = |tile: &mut Tile, cs: &Codestream, limits: &Limits| {
            tile.lay(
                &cs.siz,
                limits,
                cs.siz.tile_rect(0),
                cs.tile_params(0),
                true,
            )
            .unwrap();
        };
        let state = |t: &Tile| {
            format!(
                "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                t.comps,
                t.resolutions,
                t.bands,
                t.blocks,
                t.precincts,
                t.precinct_bands,
                t.tags,
                t.contributions,
                t.broken
            )
        };
        // What a read of the tile's packets leaves in its layout.
        let read = |t: &mut Tile| {
            for cb in &mut t.blocks {
                (cb.included, cb.lblock, cb.zero_planes, cb.closed) = (true, 9, 4, true);
                (cb.signalled, cb.passes, cb.segment_passes) = (5, 7, 2);
                (cb.kind, cb.first, cb.last) = (Kind::Ht, 3, 4);
            }
            for p in &mut t.precincts {
                (p.complete, p.visited) = (2, 3);
            }
            t.tags.restore(0, (5, 1));
            t.contributions.push(Contribution::default());
            t.set_broken(0, true);
        };
        let limits = Limits::default();
        for (first, then) in [(&a, &a), (&b, &a), (&a, &b), (&a, &q), (&q, &a)] {
            let mut fresh = Tile::default();
            lay(&mut fresh, then, &limits);
            let mut tile = Tile::default();
            lay(&mut tile, first, &limits);
            read(&mut tile);
            lay(&mut tile, then, &limits);
            assert!(tile.made.valid);
            assert_eq!(state(&tile), state(&fresh));
        }
        // Taken again, not made anew: a code-block's area, which a layout
        // taken again keeps, stays as it was left.
        let mut tile = Tile::default();
        lay(&mut tile, &a, &limits);
        tile.blocks[0].rect.x1 += 1;
        lay(&mut tile, &a, &limits);
        assert_ne!(tile.blocks[0].rect, {
            let mut fresh = Tile::default();
            lay(&mut fresh, &a, &limits);
            fresh.blocks[0].rect
        });
        // Under other limits, made anew.
        lay(&mut tile, &a, &limits.max_layout_bytes(1 << 30));
        let mut fresh = Tile::default();
        lay(&mut fresh, &a, &limits);
        assert_eq!(state(&tile), state(&fresh));
    }

    #[test]
    fn subbands_follow_b5() {
        let tc = Rect {
            x0: 3,
            y0: 0,
            x1: 10,
            y1: 7,
        };
        // One level: LL takes the even columns, HL the odd.
        assert_eq!(
            band_rect(tc, 1, Orient::Ll),
            Rect {
                x0: 2,
                y0: 0,
                x1: 5,
                y1: 4
            }
        );
        assert_eq!(
            band_rect(tc, 1, Orient::Hl),
            Rect {
                x0: 1,
                y0: 0,
                x1: 5,
                y1: 4
            }
        );
        assert_eq!(
            band_rect(tc, 1, Orient::Lh),
            Rect {
                x0: 2,
                y0: 0,
                x1: 5,
                y1: 3
            }
        );
        assert_eq!(band_rect(tc, 0, Orient::Ll), tc);
        // A one-sample tile-component at 8 lies in LL at three levels.
        let one = Rect {
            x0: 8,
            y0: 8,
            x1: 9,
            y1: 9,
        };
        assert!(band_rect(one, 3, Orient::Hh).is_empty());
        assert!(!band_rect(one, 3, Orient::Ll).is_empty());
        // At 4, the third level's split puts the sample in the high band.
        let four = Rect {
            x0: 4,
            y0: 4,
            x1: 5,
            y1: 5,
        };
        assert!(band_rect(four, 3, Orient::Ll).is_empty());
        assert!(!band_rect(four, 3, Orient::Hh).is_empty());
    }

    /// Two to a whole power is what `f64::exp2` gives, bit for bit, over
    /// every exponent a subband's step can have and far past them.
    #[test]
    fn powers_of_two_are_exp2s() {
        for k in -1100..=1100 {
            assert_eq!(pow2(k).to_bits(), f64::from(k).exp2().to_bits(), "2^{k}");
        }
    }

    /// A subband's area is the floored division of T.800 B.5 where its
    /// edges lie before the origin too.
    #[test]
    fn subband_edges_divide_as_floors() {
        for v in [0u32, 1, 2, 3, 5, 31, 32, 33, 1000, u32::MAX] {
            for nb in 0..=32u32 {
                for orient in [Orient::Ll, Orient::Hl, Orient::Lh, Orient::Hh] {
                    let tc = rect(v, v, v, v);
                    let (xob, _) = orient.offsets();
                    let want = if nb == 0 {
                        v
                    } else {
                        let d = 1i64 << nb;
                        let off = i64::from(xob) << (nb - 1);
                        (i64::from(v) - off + d - 1).div_euclid(d).max(0) as u32
                    };
                    assert_eq!(band_rect(tc, nb, orient).x0, want, "{v} at {nb} {orient:?}");
                }
            }
        }
    }

    #[test]
    fn rects_at_coarser_levels_round_up() {
        let r = Rect {
            x0: 1,
            y0: 2,
            x1: 9,
            y1: 17,
        };
        assert_eq!(
            rect_at_level(r, 2),
            Rect {
                x0: 1,
                y0: 1,
                x1: 3,
                y1: 5
            }
        );
        assert_eq!(ceil_div_pow2(5, 64), 1);
        assert_eq!(ceil_div_pow2(0, 70), 0);
    }

    fn segment(b: &mut Vec<u8>, code: u16, body: &[u8]) {
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        b.extend_from_slice(body);
    }

    /// A codestream of SIZ's eight sizes from Xsiz to YTOsiz, 8-bit
    /// components subsampled as `comps` gives XRsiz and YRsiz, COD and QCD
    /// bodies, and one tile-part of no packets.
    fn parsed(sizes: [u32; 8], comps: &[(u8, u8)], cod: &[u8], qcd: &[u8]) -> Codestream {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = vec![0, 0];
        for v in sizes {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&(comps.len() as u16).to_be_bytes());
        for &(dx, dy) in comps {
            siz.extend_from_slice(&[7, dx, dy]);
        }
        segment(&mut b, 0xFF51, &siz);
        segment(&mut b, 0xFF52, cod);
        segment(&mut b, 0xFF5C, qcd);
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        Codestream::parse(&b, crate::Mode::Lenient).unwrap()
    }

    /// Tile `t` of `cs`, laid out.
    fn laid(cs: &Codestream, t: u32) -> Tile {
        let mut tile = Tile::default();
        tile.layout(cs, cs.siz.tile_rect(t), cs.tile_params(t))
            .unwrap();
        tile
    }

    fn rect(x0: u32, y0: u32, x1: u32, y1: u32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    /// The code-blocks precinct `k` of `res` holds, subband by subband,
    /// each in raster order.
    fn held(tile: &Tile, res: &Res, k: usize) -> Vec<Vec<Rect>> {
        let precinct = tile.res_precincts(res)[k];
        let bands = tile.res_bands(res).iter().enumerate();
        bands
            .map(|(b, band)| {
                let pb = tile.precinct_bands[precinct.bands as usize + b];
                let mut blocks = Vec::new();
                for by in pb.by0..pb.by1 {
                    for bx in pb.bx0..pb.bx1 {
                        let i = (by - band.by0) * band.bw + (bx - band.bx0);
                        blocks.push(tile.band_blocks(band)[i as usize].rect);
                    }
                }
                blocks
            })
            .collect()
    }

    /// Tile 4 of a 3 by 4 grid offset from an offset image (T.800 B-5 to
    /// B-10), its component subsampled 2 by 3 (B-12): the resolutions of
    /// B-14, the subbands of B-15, the precincts of B-16 and the
    /// code-blocks of B-17 and B-18, a precinct of the middle resolution
    /// holding none.
    #[test]
    fn an_offset_subsampled_tile_follows_b5_to_b18() {
        // Two levels, 4 by 4 code-blocks, precincts 1, 2 and 4 samples wide
        // and high from the lowest resolution up.
        let cod = [1, 0, 0, 1, 0, 2, 0, 0, 0, 1, 0x00, 0x11, 0x22];
        let mut qcd = vec![0x40];
        qcd.extend([8u8, 9, 9, 10, 9, 9, 10].map(|exponent| exponent << 3));
        let cs = parsed([40, 34, 3, 5, 16, 8, 1, 2], &[(2, 3)], &cod, &qcd);
        assert_eq!((cs.siz.tiles_x, cs.siz.tiles_y), (3, 4));
        assert_eq!(cs.siz.tile_rect(4), rect(17, 10, 33, 18));
        let tile = laid(&cs, 4);
        let res = tile.comp_resolutions(0);
        let shape = |r: usize| (res[r].rect, res[r].pw, res[r].ph);
        assert_eq!(shape(0), (rect(3, 1, 5, 2), 2, 1));
        assert_eq!(shape(1), (rect(5, 2, 9, 3), 3, 1));
        assert_eq!(shape(2), (rect(9, 4, 17, 6), 3, 1));
        let bands = |r: usize| -> Vec<(Orient, Rect, u8, u8)> {
            let bands = tile.res_bands(&res[r]).iter();
            bands.map(|b| (b.orient, b.rect, b.xcb, b.ycb)).collect()
        };
        assert_eq!(bands(0), [(Orient::Ll, rect(3, 1, 5, 2), 0, 0)]);
        assert_eq!(
            bands(1),
            [
                (Orient::Hl, rect(2, 1, 4, 2), 0, 0),
                (Orient::Lh, rect(3, 1, 5, 1), 0, 0),
                (Orient::Hh, rect(2, 1, 4, 1), 0, 0),
            ]
        );
        assert_eq!(
            bands(2),
            [
                (Orient::Hl, rect(4, 2, 8, 3), 1, 1),
                (Orient::Lh, rect(5, 2, 9, 3), 1, 1),
                (Orient::Hh, rect(4, 2, 8, 3), 1, 1),
            ]
        );
        assert_eq!(held(&tile, &res[0], 0), [[rect(3, 1, 4, 2)]]);
        assert_eq!(held(&tile, &res[0], 1), [[rect(4, 1, 5, 2)]]);
        assert_eq!(
            held(&tile, &res[1], 0),
            [vec![rect(2, 1, 3, 2)], vec![], vec![]]
        );
        assert_eq!(
            held(&tile, &res[1], 1),
            [vec![rect(3, 1, 4, 2)], vec![], vec![]]
        );
        assert_eq!(held(&tile, &res[1], 2), [vec![], vec![], vec![]]);
        assert_eq!(
            held(&tile, &res[2], 0),
            [[rect(4, 2, 6, 3)], [rect(5, 2, 6, 3)], [rect(4, 2, 6, 3)]]
        );
        assert_eq!(
            held(&tile, &res[2], 1),
            [[rect(6, 2, 8, 3)], [rect(6, 2, 8, 3)], [rect(6, 2, 8, 3)]]
        );
        assert_eq!(
            held(&tile, &res[2], 2),
            [vec![], vec![rect(8, 2, 9, 3)], vec![]]
        );
        assert_eq!(tile.blocks.len(), 2 + 2 + 2 + 3 + 2);
        assert_eq!(tile.precincts.len(), 2 + 3 + 3);
    }

    /// Code-blocks of nominal width and height 64 under precincts of 64:
    /// whole at the lowest resolution, but 32 above it, where a precinct
    /// spans half as far in each subband (T.800 B-17, B-18).
    #[test]
    fn code_blocks_halve_under_precincts_above_the_lowest_resolution() {
        let cod = [1, 0, 0, 1, 0, 1, 4, 4, 0, 1, 0x66, 0x66];
        let qcd = [0x40, 8 << 3, 9 << 3, 9 << 3, 10 << 3];
        let cs = parsed([128, 128, 0, 0, 128, 128, 0, 0], &[(1, 1)], &cod, &qcd);
        let tile = laid(&cs, 0);
        let res = tile.comp_resolutions(0);
        let shape = |r: usize| (res[r].rect, res[r].pw, res[r].ph);
        assert_eq!(shape(0), (rect(0, 0, 64, 64), 1, 1));
        assert_eq!(held(&tile, &res[0], 0), [[rect(0, 0, 64, 64)]]);
        assert_eq!(shape(1), (rect(0, 0, 128, 128), 2, 2));
        for band in tile.res_bands(&res[1]) {
            assert_eq!(band.rect, rect(0, 0, 64, 64));
            assert_eq!((band.xcb, band.ycb), (5, 5));
        }
        for (k, x, y) in [(0, 0, 0), (1, 32, 0), (2, 0, 32), (3, 32, 32)] {
            let block = [rect(x, y, x + 32, y + 32)];
            assert_eq!(held(&tile, &res[1], k), [block; 3], "precinct {k}");
        }
    }

    /// The subbands of resolution `r` of component 0: orientation, step
    /// size and Mb.
    fn steps(tile: &Tile, r: usize) -> Vec<(Orient, f64, i32)> {
        let bands = tile.res_bands(&tile.comp_resolutions(0)[r]).iter();
        bands.map(|b| (b.orient, b.step, b.mb)).collect()
    }

    /// Expounded quantisation of 8-bit samples with two guard bits: each
    /// subband's own exponent and mantissa give its step (T.800 E-3) from
    /// its nominal range (E-4, Table E.1), and its exponent Mb (E-2).
    #[test]
    fn expounded_steps_follow_e3() {
        let cod = [0, 0, 0, 1, 0, 1, 4, 4, 0, 0];
        let pairs = [(8u16, 0u16), (9, 0x400), (9, 0), (9, 0x200)];
        let mut qcd = vec![0x42];
        for (exponent, mantissa) in pairs {
            qcd.extend_from_slice(&(exponent << 11 | mantissa).to_be_bytes());
        }
        let cs = parsed([16, 16, 0, 0, 16, 16, 0, 0], &[(1, 1)], &cod, &qcd);
        let tile = laid(&cs, 0);
        assert_eq!(steps(&tile, 0), [(Orient::Ll, 1.0, 9)]);
        assert_eq!(
            steps(&tile, 1),
            [
                (Orient::Hl, 1.5, 10),
                (Orient::Lh, 1.0, 10),
                (Orient::Hh, 2.5, 10),
            ]
        );
    }

    /// Derived quantisation: the lowest subband's exponent 10 and mantissa
    /// 16, each other subband's exponent less by the levels it lies above
    /// the lowest (T.800 E-5), here two levels of 8-bit samples.
    #[test]
    fn derived_steps_follow_e5() {
        let cod = [0, 0, 0, 1, 0, 2, 4, 4, 0, 0];
        let qcd = [0x41, 10 << 3, 0x10];
        let cs = parsed([16, 16, 0, 0, 16, 16, 0, 0], &[(1, 1)], &cod, &qcd);
        let tile = laid(&cs, 0);
        assert_eq!(steps(&tile, 0), [(Orient::Ll, 0.251_953_125, 11)]);
        assert_eq!(
            steps(&tile, 1),
            [
                (Orient::Hl, 0.503_906_25, 11),
                (Orient::Lh, 0.503_906_25, 11),
                (Orient::Hh, 1.007_812_5, 11),
            ]
        );
        assert_eq!(
            steps(&tile, 2),
            [
                (Orient::Hl, 1.007_812_5, 10),
                (Orient::Lh, 1.007_812_5, 10),
                (Orient::Hh, 2.015_625, 10),
            ]
        );
    }

    /// A layout laid again for parameters of its geometry keeps its
    /// code-blocks, and its subbands' laying out where their bit-planes and
    /// steps come out as they were, so that what was worked out from them
    /// is kept; where they differ, they are laid out anew, as a fresh
    /// layout lays them.
    #[test]
    fn subbands_laid_again_alike_keep_their_laying_out() {
        let cod = |layers: u8| [0, 0, 0, layers, 0, 1, 4, 4, 0, 1];
        let qcd = [0x40, 8 << 3, 9 << 3, 9 << 3, 10 << 3];
        let other = [0x40, 8 << 3, 9 << 3, 10 << 3, 10 << 3];
        let sizes = [16, 16, 0, 0, 16, 16, 0, 0];
        let one = parsed(sizes, &[(1, 1)], &cod(1), &qcd);
        let two = parsed(sizes, &[(1, 1)], &cod(2), &qcd);
        let stepped = parsed(sizes, &[(1, 1)], &cod(2), &other);
        let lay = |tile: &mut Tile, cs: &Codestream| {
            tile.layout(cs, cs.siz.tile_rect(0), cs.tile_params(0))
                .unwrap();
        };
        let mut tile = Tile::default();
        lay(&mut tile, &one);
        let (generation, bands) = (tile.generation(), tile.bands_laid());
        lay(&mut tile, &two);
        assert_eq!((tile.generation(), tile.bands_laid()), (generation, bands));
        lay(&mut tile, &stepped);
        assert_eq!(tile.generation(), generation);
        assert_ne!(tile.bands_laid(), bands);
        assert_eq!(steps(&tile, 1), steps(&laid(&stepped, 0), 1));
    }

    /// What T.814 8.7.3 adds to an HTJ2K codestream's magnitude bound B for
    /// each subband: under the irreversible wavelet its decomposition level
    /// less one, under the reversible nothing, as a layout laid again of the
    /// same geometry under the other wavelet keeps it too; and the bits a
    /// magnitude may have under each bound.
    #[test]
    fn subbands_keep_what_the_magnitude_bound_adds() {
        let cod = |wavelet: u8| [0, 0, 0, 1, 0, 2, 4, 4, 0, wavelet];
        let mut irreversible = vec![0x42];
        for _ in 0..7 {
            irreversible.extend_from_slice(&[8 << 3, 0]);
        }
        let reversible = [0x40, 8 << 3, 8 << 3, 8 << 3, 8 << 3, 8 << 3, 8 << 3, 8 << 3];
        let sizes = [16, 16, 0, 0, 16, 16, 0, 0];
        let irr = parsed(sizes, &[(1, 1)], &cod(0), &irreversible);
        let rev = parsed(sizes, &[(1, 1)], &cod(1), &reversible);
        let magb = |t: &Tile| t.bands.iter().map(|b| b.magb).collect::<Vec<_>>();
        // LL and the first resolution's at level 2, the next's at level 1.
        assert_eq!(magb(&laid(&irr, 0)), [1, 1, 1, 1, 0, 0, 0]);
        assert_eq!(magb(&laid(&rev, 0)), [0; 7]);
        let mut tile = Tile::default();
        for cs in [&rev, &irr, &rev, &irr] {
            tile.layout(cs, cs.siz.tile_rect(0), cs.tile_params(0))
                .unwrap();
            assert_eq!(magb(&tile), magb(&laid(cs, 0)));
            assert_eq!(tile.magnitude_bound, None);
        }
        let band = |magb| Band {
            magb,
            ..Band::default()
        };
        for (b, magb, bits) in [
            (8, 0, 8),
            (31, 0, 31),
            (11, 1, 12),
            (11, 3, 14),
            (30, 4, 31),
            (8, -1, 7),
            (35, 3, 35),
            (74, 5, 74),
        ] {
            assert_eq!(magnitude_bits(b, &band(magb)), bits, "B {b}, {magb}");
        }
    }

    /// With no quantisation, Mb is each subband's exponent and the guard
    /// bits, one here, less one (T.800 E-2).
    #[test]
    fn reversible_bit_planes_follow_e2() {
        let cod = [0, 0, 0, 1, 0, 1, 4, 4, 0, 1];
        let qcd = [0x20, 8 << 3, 9 << 3, 11 << 3, 10 << 3];
        let cs = parsed([16, 16, 0, 0, 16, 16, 0, 0], &[(1, 1)], &cod, &qcd);
        let tile = laid(&cs, 0);
        let mb = |r: usize| -> Vec<i32> { steps(&tile, r).iter().map(|s| s.2).collect() };
        assert_eq!(mb(0), [8]);
        assert_eq!(mb(1), [9, 11, 10]);
    }

    /// A codestream of SIZ's eight sizes, components of the precisions
    /// and subsampling `comps` gives as Ssiz, XRsiz and YRsiz, the COD and
    /// QCD bodies, and COC bodies for the components they name; with one
    /// tile-part of no packets.
    fn parsed_with(
        sizes: [u32; 8],
        comps: &[(u8, u8, u8)],
        cod: &[u8],
        qcd: &[u8],
        cocs: &[Vec<u8>],
    ) -> Codestream {
        let cocs: Vec<(u16, Vec<u8>)> = cocs.iter().map(|c| (0xFF53, c.clone())).collect();
        parsed_with_segments(sizes, comps, cod, qcd, &cocs)
    }

    /// As [`parsed_with`], with the main header's other marker segments
    /// `segments`, each a marker and its body.
    fn parsed_with_segments(
        sizes: [u32; 8],
        comps: &[(u8, u8, u8)],
        cod: &[u8],
        qcd: &[u8],
        segments: &[(u16, Vec<u8>)],
    ) -> Codestream {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = vec![0, 0];
        for v in sizes {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&(comps.len() as u16).to_be_bytes());
        for &(ssiz, dx, dy) in comps {
            siz.extend_from_slice(&[ssiz, dx, dy]);
        }
        segment(&mut b, 0xFF51, &siz);
        segment(&mut b, 0xFF52, cod);
        segment(&mut b, 0xFF5C, qcd);
        for (marker, body) in segments {
            segment(&mut b, *marker, body);
        }
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
        b.extend_from_slice(&[0xFF, 0xD9]);
        Codestream::parse(&b, crate::Mode::Lenient).unwrap()
    }

    /// The arrays a layout holds, as text.
    fn arrays(t: &Tile) -> String {
        format!(
            "{:?} {:?} {:?} {:?} {:?} {:?} {:?}",
            t.comps, t.resolutions, t.bands, t.blocks, t.precincts, t.precinct_bands, t.tags
        )
    }

    /// A layout made anew lays out each tile-component like an earlier one,
    /// of the same sample separations, precision and parameters, as a copy
    /// of it ([`Template`]), and comes to what laying every one out in full
    /// comes to: the same arrays and bytes, or the same error where a limit
    /// stops it, laid into a fresh tile or one that held another layout.
    /// Over the cases some tile-components are copies, and none is where
    /// every one is laid out in full.
    #[test]
    fn copies_of_tile_components_lay_out_as_in_full() {
        let copied = std::cell::Cell::new(0u64);
        proptest::proptest!(proptest::prelude::ProptestConfig::with_cases(1024), |(
            origin in (0u32..24, 0u32..24),
            size in (1u32..90, 1u32..90),
            tile in (1u32..70, 1u32..70),
            tile_origin in (0u32..24, 0u32..24),
            comps in proptest::collection::vec((0u8..2, 1u8..3, 1u8..3), 1..7),
            levels in 0u8..5,
            block in (0u8..4, 0u8..4),
            precincts in proptest::option::of(proptest::collection::vec((1u8..8, 1u8..8), 6)),
            own in proptest::option::of((0usize..6, 0u8..4)),
            limits in (0u64..4, 0u64..4),
            t in 0u32..4,
            first in 0usize..4,
        )| {
            let (x0, y0) = origin;
            let (tx0, ty0) = (tile_origin.0.min(x0), tile_origin.1.min(y0));
            // A tile reaches past the image's origin.
            let (tw, th) = (tile.0.max(x0 - tx0 + 1), tile.1.max(y0 - ty0 + 1));
            let sizes = [x0 + size.0, y0 + size.1, x0, y0, tw, th, tx0, ty0];
            let comps: Vec<_> = comps.iter().map(|&(p, dx, dy)| ([7, 9, 11][usize::from(p)], dx, dy)).collect();
            let style = |levels: u8| {
                let mut s = vec![levels, block.0, block.1, 0, 1];
                if let Some(pp) = &precincts {
                    s.extend(pp[..=usize::from(levels)].iter().map(|&(x, y)| x | y << 4));
                }
                s
            };
            let scod = u8::from(precincts.is_some());
            let mut cod = vec![scod, 0, 0, 1, 0];
            cod.extend(style(levels));
            let mut qcd = vec![0x40];
            qcd.extend((0..=3 * usize::from(levels)).map(|i| ((8 + i % 3) as u8) << 3));
            // A component of its own parameters, where there is one.
            let cocs: Vec<Vec<u8>> = own
                .filter(|&(c, _)| c < comps.len())
                .map(|(c, l)| {
                    let mut coc = vec![c as u8, scod];
                    coc.extend(style(l.min(levels)));
                    vec![coc]
                })
                .unwrap_or_default();
            let cs = parsed_with(sizes, &comps, &cod, &qcd, &cocs);
            let t = t % cs.siz.tiles();
            let rect = cs.siz.tile_rect(t);
            let p = cs.tile_params(t);
            let limits = Limits::default()
                .max_code_blocks([1, 7, 40, 1 << 24][limits.0 as usize])
                .max_layout_bytes([600, 4000, 20000, 1 << 28][limits.1 as usize]);
            // Another layout to lay out into, under the same limits: none, a
            // smaller one, a larger, or one of the same geometry quantised
            // otherwise, whose subbands are stepped anew.
            let requantised: Vec<u8> = qcd.iter().enumerate().map(|(i, &b)| if i == 0 { b } else { b + 8 }).collect();
            let other = [
                None,
                Some(([8, 8, 0, 0, 8, 8, 0, 0], qcd.clone())),
                Some(([300, 200, 0, 0, 300, 200, 0, 0], qcd.clone())),
                Some((sizes, requantised)),
            ][first].clone();
            // What it comes to, and the copies its last layout made.
            let lay = |in_full: bool, before: bool| {
                IN_FULL.set(in_full);
                let mut tile = Tile::default();
                if let (Some((sizes, qcd)), true) = (&other, before) {
                    let cs = parsed_with(*sizes, &comps, &cod, qcd, &cocs);
                    let t = t % cs.siz.tiles();
                    let _ = tile.lay(&cs.siz, &limits, cs.siz.tile_rect(t), cs.tile_params(t), true);
                }
                let copies = COPIES.get();
                let laid = tile.lay(&cs.siz, &limits, rect, p, true);
                IN_FULL.set(false);
                let laid = (format!("{laid:?}"), arrays(&tile), tile.layout_bytes());
                (laid, COPIES.get() - copies)
            };
            let (copies, made) = lay(false, true);
            let (full, none) = lay(true, true);
            proptest::prop_assert_eq!(&copies, &full);
            proptest::prop_assert_eq!(none, 0);
            copied.set(copied.get() + made);
            // Laid out where another was, it is as a fresh layout is.
            let (fresh, _) = lay(true, false);
            if fresh.0 == "Ok(())" {
                proptest::prop_assert_eq!(&copies.0, &fresh.0);
                proptest::prop_assert_eq!(&copies.1, &fresh.1);
            }
        });
        assert!(copied.get() > 0, "no tile-component was laid out as a copy");
    }
}
