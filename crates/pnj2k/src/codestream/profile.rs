//! Checks Profile 0 and Profile 1 restrictions after parsing. See SIZ's
//! Rsiz field in T.800 A.10 and Table A.45. And the restrictions T.814
//! Annex A places on an HTJ2K codestream that a parse can see, its CAP
//! marker segment's declarations among them.
//!
//! Each broken restriction produces one warning named after its table row.
//! Checks use the original header segments and, when needed, tile geometry.
//! Profile 1's LL-resolution check visits every tile. Profile 0's precinct
//! check needs only tile 0.
//!
//! Profile 0 permits origin-aligned 128x128 tiles or one tile covering the
//! image, subsampling by 1, 2 or 4, and main-header coding parameters. These
//! restrictions align each tile's resolutions to the same powers of two,
//! so no tile has more precincts than tile 0. Separate warnings cover any
//! violation of those assumptions.

use super::params::{CodingParams, CompList};
use super::segments::{CodingStyle, block_style};
use super::{Siz, Tile};
use crate::error::Warnings;
use crate::tile::{CompParams, TileParams, component_rect, precinct_counts, rect_at_level};
use crate::{Error, Warning};

/// What the checks read of a parse.
pub(super) struct Parsed<'a> {
    pub(super) siz: &'a Siz,
    /// The main header's coding parameters, as its segments give them.
    pub(super) main: &'a CodingParams,
    /// The coding parameters of a tile whose tile-part headers change none.
    pub(super) main_params: &'a TileParams,
    pub(super) tiles: &'a [Option<Box<Tile>>],
    /// Whether the main header holds PPM marker segments.
    pub(super) ppm: bool,
    /// Whether the tile-parts with TPsot 0 came before any other, those
    /// of tiles 0, 1, 2 and on in turn.
    pub(super) parts_in_order: bool,
}

impl Parsed<'_> {
    /// The coding parameters the main header and each tile's first
    /// tile-part header give, as their segments give them.
    fn headers(&self) -> impl Iterator<Item = &CodingParams> + '_ {
        std::iter::once(self.main).chain(self.tiles.iter().flatten().map(|t| &t.params))
    }

    /// Every coding style a COD or COC segment gives.
    fn styles(&self) -> impl Iterator<Item = &CodingStyle> + '_ {
        self.headers().flat_map(|h| {
            let cod = h.cod.as_ref().map(|c| &c.style);
            cod.into_iter().chain(h.coc.iter().map(|(_, s)| s))
        })
    }

    /// Whether `f` takes the coding style of any tile-component, as T.800's
    /// precedence gives it (A.6.1, A.6.2).
    ///
    /// It looks at each set of parameters the parse holds, not at each
    /// tile-component, of which there may be a billion: those of a tile
    /// whose headers change them, and the main header's that a tile takes.
    /// A tile takes the main header's for every component where its
    /// headers change none, and otherwise for those its own list leaves to
    /// the main header's.
    fn any_tile_style(&self, f: impl Fn(&CodingStyle) -> bool) -> bool {
        let takes = |p: &CompParams| f(&p.style);
        let lists = || {
            let own = self.tiles.iter().flatten().filter_map(|t| t.own.as_ref());
            own.map(|p| &p.comps)
        };
        let gives_rest = |l: &CompList| l.named().len() < l.len() && l.others().is_ok_and(takes);
        if lists().any(|l| l.named().iter().any(|(_, p)| takes(p)) || gives_rest(l)) {
            return true;
        }
        let main = match self.main_params.comps.others() {
            Err(main) => main,
            Ok(_) => &self.main_params.comps,
        };
        // The components no tile takes from the main header's list: those
        // every list that leaves some to it names, and none where a tile
        // has no list of its own.
        let whole = |t: &Option<Box<Tile>>| t.as_deref().is_none_or(|t| t.own.is_none());
        let kept: Vec<u16> = if self.tiles.iter().any(whole) {
            Vec::new()
        } else {
            let mut leaving = lists().filter(|l| l.others().is_err());
            let Some(first) = leaving.next() else {
                return false;
            };
            let mut kept: Vec<u16> = first.named().iter().map(|&(c, _)| c).collect();
            for l in leaving {
                kept.retain(|c| l.named().binary_search_by_key(c, |&(n, _)| n).is_ok());
            }
            kept
        };
        let is_kept = |c: &u16| kept.binary_search(c).is_ok();
        let named = main.named();
        let both = named.iter().filter(|(c, _)| is_kept(c)).count();
        // Whether a component that neither keeps nor names takes the rest.
        let rest_taken = kept.len() + named.len() - both < main.len();
        named.iter().any(|(c, p)| !is_kept(c) && takes(p))
            || rest_taken && main.others().is_ok_and(takes)
    }

    /// Tile `t`'s coding parameters.
    fn tile_params(&self, t: usize) -> &TileParams {
        self.tiles
            .get(t)
            .and_then(|t| t.as_deref())
            .and_then(|t| t.own.as_ref())
            .unwrap_or(self.main_params)
    }
}

/// Warns of each restriction of the profile the codestream declares that
/// it breaks, once.
pub(super) fn check(p: &Parsed<'_>, w: &mut Warnings) -> Result<(), Error> {
    let profile = match p.siz.rsiz {
        1 => 0,
        2 => 1,
        _ => return Ok(()),
    };
    let broken: &[Option<&'static str>] = if profile == 0 {
        &profile_0(p)
    } else {
        &profile_1(p)
    };
    for &restriction in broken.iter().flatten() {
        w.push(Warning::ProfileRestriction {
            profile,
            restriction,
        })?;
    }
    Ok(())
}

/// Warns of each restriction T.814 Annex A places on an HTJ2K codestream
/// that `p`, one, breaks, once: an RGN marker segment's shift past 37
/// (A.5), where Part 1 allows 255; and, where its CAP marker segment
/// gives Part 15's capabilities, `ccap15`, each set of T.814 clause 8 they
/// say the codestream belongs to and its tile-components' coding styles,
/// its RGN marker segments or its tile-part headers show it does not
/// (A.3.2, A.3.4, A.3.5, A.3.6). The SINGLEHT set (A.3.3) is one of the
/// code-blocks' HT sets, which Tier-2 reads.
pub(super) fn check_ht(p: &Parsed<'_>, ccap15: Option<u16>, w: &mut Warnings) -> Result<(), Error> {
    let shift = shift_over_37(p).then_some("RGN marker segment");
    let sets = ccap15.map_or([None; 5], |c| sets_left(p, c));
    for restriction in std::iter::once(shift).chain(sets).flatten() {
        w.push(Warning::HtRestriction { restriction })?;
    }
    Ok(())
}

/// The sets of T.814 clause 8 that Part 15's capabilities `ccap15` say a
/// codestream belongs to (A.3) and that `p`, one, shows it does not, in
/// the order of A.3's clauses.
///
/// The sets of code-blocks are those of tile-components, so they are
/// held to the coding style each tile-component takes, not to every COD
/// or COC marker segment: a main header's COD of the irreversible
/// transform whose every component a COC gives the reversible one, as
/// the transcoder writes T.803's p0_02, signals it for no tile-component.
fn sets_left(p: &Parsed<'_>, ccap15: u16) -> [Option<&'static str>; 5] {
    let ht = |s: &CodingStyle| s.block_style & block_style::HT != 0;
    let mixed = |s: &CodingStyle| s.block_style & block_style::MIXED != 0;
    [
        // A.3.2: bits 14 and 15 clear, every code-block an HT one (HTONLY),
        // as none of a tile-component whose SPcod or SPcoc has bit 6 clear
        // is (A.4). Bits 6 and 7 both set leave the kind to each
        // code-block, which may make every one an HT one (A.3.2's NOTE).
        (ccap15 >> 14 == 0 && p.any_tile_style(|s| !ht(s))).then_some("HTONLY set"),
        // Bit 15 alone: each tile-component's code-blocks of one kind
        // (HTDECLARED), so that no SPcod or SPcoc sets bit 7.
        (ccap15 >> 14 == 0b10 && p.any_tile_style(mixed)).then_some("HTDECLARED set"),
        // A.3.4: bit 12 clear, no RGN marker segment (RGNFREE).
        (ccap15 & 1 << 12 == 0 && p.headers().any(|h| !h.rgn.is_empty())).then_some("RGNFREE set"),
        // A.3.5: bit 11 clear, no COD, COC, RGN, QCD, QCC or POC marker
        // segment in a tile-part header, and no PPT marker segment
        // (HOMOGENEOUS, 8.5), so that a decoder may take its configuration
        // from the main header alone. Those a tile-part header after a
        // tile's first holds are warned of as misplaced, and not kept.
        (ccap15 & 1 << 11 == 0
            && p.tiles
                .iter()
                .flatten()
                .any(|t| t.params.any() || !t.ppt.is_empty()))
        .then_some("HOMOGENEOUS set"),
        // A.3.6: bit 5 clear, HT code-blocks with reversible transforms
        // alone (HTREV): a tile-component of the irreversible transform
        // has bit 6 of its SPcod or SPcoc clear.
        (ccap15 & 1 << 5 == 0 && p.any_tile_style(|s| ht(s) && !s.reversible))
            .then_some("HTREV set"),
    ]
}

/// Whether the image is one tile.
fn one_tile(siz: &Siz) -> bool {
    u64::from(siz.tx0) + u64::from(siz.tw) >= u64::from(siz.x1)
        && u64::from(siz.ty0) + u64::from(siz.th) >= u64::from(siz.y1)
}

/// Whether a side's samples, `n` of them, are more than 128 at `levels`
/// levels down.
fn ll_over_128(n: u64, levels: u8) -> bool {
    n > 128 << levels
}

/// Whether any RGN segment's shift is over 37.
fn shift_over_37(p: &Parsed<'_>) -> bool {
    p.headers()
        .any(|h| h.rgn.iter().any(|&(_, shift)| shift > 37))
}

/// Whether the image's grid reaches 2^31 on either side.
fn size_past_2_31(siz: &Siz) -> bool {
    siz.x1 >= 1 << 31 || siz.y1 >= 1 << 31
}

/// The restrictions of Profile 0 a codestream breaks, in Table A.45's
/// order.
fn profile_0(p: &Parsed<'_>) -> [Option<&'static str>; 13] {
    let siz = p.siz;
    let one = one_tile(siz);
    let first = p.tile_params(0);
    let components = || siz.components.iter();
    let image_ll = || {
        let (width, height) = (u64::from(siz.x1 - siz.x0), u64::from(siz.y1 - siz.y0));
        // Table A.45 bounds the LL band of components 0 to 3 only.
        first.comps.iter().take(4).any(|c| {
            let levels = c.style.levels;
            ll_over_128(width, levels) || ll_over_128(height, levels)
        })
    };
    let tile_header_segments = p.tiles.iter().flatten().any(|t| {
        let h = &t.params;
        h.cod.is_some() || h.qcd.is_some() || !h.coc.is_empty() || !h.qcc.is_empty()
    });
    let poc_starts_late = p.headers().any(|h| {
        h.poc
            .first()
            .is_some_and(|v| v.res_start != 0 || v.comp_start != 0)
    });
    let allowed = block_style::TERMALL | block_style::ERTERM | block_style::SEGMARK;
    [
        size_past_2_31(siz).then_some("image size"),
        (!(one || siz.tw == 128 && siz.th == 128)).then_some("tiles"),
        (siz.x0 != 0 || siz.y0 != 0 || siz.tx0 != 0 || siz.ty0 != 0)
            .then_some("image and tile origin"),
        shift_over_37(p).then_some("RGN marker segment"),
        components()
            .any(|c| ![1, 2, 4].contains(&c.dx) || ![1, 2, 4].contains(&c.dy))
            .then_some("sub-sampling"),
        p.styles()
            .any(|s| s.xcb != s.ycb || !(5..=6).contains(&s.xcb))
            .then_some("code-block size"),
        p.styles()
            .any(|s| s.block_style & !allowed != 0)
            .then_some("code-block style"),
        (p.ppm || p.tiles.iter().flatten().any(|t| !t.ppt.is_empty())).then_some("packed headers"),
        tile_header_segments.then_some("COD, COC, QCD, QCC"),
        (one && image_ll()).then_some("LL resolution"),
        poc_starts_late.then_some("parsability"),
        (!p.parts_in_order).then_some("tile-parts"),
        precincts_split(p).then_some("precinct size"),
    ]
}

/// Whether a resolution of tile 0 of at most 128 by 128 samples has more
/// than one precinct.
fn precincts_split(p: &Parsed<'_>) -> bool {
    let siz = p.siz;
    let rect = siz.tile_rect(0);
    let params = p.tile_params(0);
    params.comps.iter().zip(&siz.components).any(|(cp, comp)| {
        let crect = component_rect(rect, comp.dx.into(), comp.dy.into());
        let levels = cp.style.levels;
        (0..=levels).any(|r| {
            let rr = rect_at_level(crect, u32::from(levels - r));
            let (ppx, ppy) = cp.style.precinct(r.into());
            let (pw, ph) = precinct_counts(rr, ppx, ppy);
            rr.width() <= 128 && rr.height() <= 128 && u64::from(pw) * u64::from(ph) > 1
        })
    })
}

/// The restrictions of Profile 1 a codestream breaks, in Table A.45's
/// order.
fn profile_1(p: &Parsed<'_>) -> [Option<&'static str>; 6] {
    let siz = p.siz;
    let finest = siz
        .components
        .iter()
        .map(|c| u64::from(c.dx.min(c.dy)))
        .min()
        .unwrap_or(1);
    let square = siz.tw == siz.th && u64::from(siz.tw) <= 1024 * finest;
    let past = |v: u32| v >= 1 << 31;
    [
        size_past_2_31(siz).then_some("image size"),
        (!(one_tile(siz) || square)).then_some("tiles"),
        (past(siz.x0) || past(siz.y0) || past(siz.tx0) || past(siz.ty0))
            .then_some("image and tile origin"),
        shift_over_37(p).then_some("RGN marker segment"),
        p.styles()
            .any(|s| s.xcb > 6 || s.ycb > 6)
            .then_some("code-block size"),
        tile_ll_over_128(p).then_some("LL resolution"),
    ]
}

/// Whether the LL band of any of the first four components of any tile is
/// more than 128 samples a side, on the reference grid (B-7 to B-10): its
/// edges' ceilings at 2^NL.
fn tile_ll_over_128(p: &Parsed<'_>) -> bool {
    let siz = p.siz;
    let ceil = |v: u32, levels: u8| u64::from(v).div_ceil(1 << levels);
    (0..siz.tiles() as usize).any(|t| {
        let rect = siz.tile_rect(t as u32);
        p.tile_params(t).comps.iter().take(4).any(|c| {
            let levels = c.style.levels;
            ceil(rect.x1, levels) - ceil(rect.x0, levels) > 128
                || ceil(rect.y1, levels) - ceil(rect.y0, levels) > 128
        })
    })
}
