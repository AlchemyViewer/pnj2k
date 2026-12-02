//! Checks Profile 0 and Profile 1 restrictions after parsing. See SIZ's
//! Rsiz field in T.800 A.10 and Table A.45. And the restrictions T.814
//! Annex A places on an HTJ2K codestream that a parse can see.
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

use super::params::CodingParams;
use super::segments::{CodingStyle, block_style};
use super::{Siz, Tile};
use crate::error::Warnings;
use crate::tile::{TileParams, component_rect, precinct_counts, rect_at_level};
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
/// (A.5), where Part 1 allows 255.
pub(super) fn check_ht(p: &Parsed<'_>, w: &mut Warnings) -> Result<(), Error> {
    if shift_over_37(p) {
        w.push(Warning::HtRestriction {
            restriction: "RGN marker segment",
        })?;
    }
    Ok(())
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
