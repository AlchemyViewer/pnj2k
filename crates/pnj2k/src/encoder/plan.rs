//! An encode's plan: its parameters checked against Part 1's limits and
//! the image, and resolved into what each component is coded with, in the
//! decoder's own types, so that the encoder lays out its tiles and orders
//! its packets as a decoder will read them.

use std::sync::{Arc, LazyLock};

use super::params::{
    BlockStyle, Content, EncodeParams, MAX_WIDE_PROGRESSION_CHANGES, Markers, Profile,
    Quantisation, TileAllocation,
};
use super::samples::Kind;
use super::source::no_image;
use crate::codestream::{CodingStyle, CompList, Poc, Quant, RSIZ_HT, Rect, Siz, block_style};
use crate::tile::{CompParams, TileParams};
use crate::{Component, Error, Progression};

/// The image an encode codes: its area on the reference grid and its
/// components.
#[derive(Clone, Debug)]
pub(crate) struct Shape {
    pub(crate) x0: u32,
    pub(crate) y0: u32,
    pub(crate) x1: u32,
    pub(crate) y1: u32,
    pub(crate) comps: Vec<Component>,
}

/// One component's coding parameters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompPlan {
    /// As COD or COC carries it.
    pub(crate) style: CodingStyle,
    /// Whether its COD or COC gives precinct sizes.
    pub(crate) precincts: bool,
    pub(crate) quant: Quantisation,
    /// The type its samples are transformed in.
    pub(crate) kind: Kind,
}

/// What every tile is coded with.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plan {
    pub(crate) siz: Siz,
    pub(crate) comps: Vec<CompPlan>,
    pub(crate) mct: bool,
    pub(crate) progression: Progression,
    pub(crate) pocs: Vec<Poc>,
    pub(crate) sop: bool,
    pub(crate) eph: bool,
    /// The corresponding profile an HTJ2K codestream names (CPF), or
    /// none.
    pub(crate) cpf: Option<u16>,
    /// Each component's registration offset (CRG), or none.
    pub(crate) registration: Vec<(u16, u16)>,
}

fn invalid(s: String) -> Error {
    Error::InvalidParameter(s)
}

impl Plan {
    /// The plan for `shape` under `params`, with the colour transform as
    /// `mct` forces it, or as the parameters choose.
    pub(crate) fn new(
        params: &EncodeParams,
        shape: &Shape,
        mct: Option<bool>,
    ) -> Result<Self, Error> {
        let n = shape.comps.len();
        if n == 0 || n > 16_384 {
            return Err(no_image(format!("{n} components: 1 to 16384")));
        }
        if shape.x1 <= shape.x0 || shape.y1 <= shape.y0 {
            return Err(no_image("an image of no samples"));
        }
        if let Some(&(c, _)) = params.components.last()
            && usize::from(c) >= n
        {
            return Err(invalid(format!(
                "parameters for component {c} of an image of {n} components"
            )));
        }
        let (tw, th, tx0, ty0) = match params.tiles {
            None => (shape.x1 - shape.x0, shape.y1 - shape.y0, shape.x0, shape.y0),
            Some(t) => (t.width, t.height, t.x0, t.y0),
        };
        if tx0 > shape.x0
            || ty0 > shape.y0
            || u64::from(tx0) + u64::from(tw) <= u64::from(shape.x0)
            || u64::from(ty0) + u64::from(th) <= u64::from(shape.y0)
        {
            return Err(invalid(format!(
                "tiles of {tw}x{th} from ({tx0}, {ty0}) for an image from ({}, {}): the grid \
                 starts at or before the image, and its first tile reaches into it (T.800 B.3)",
                shape.x0, shape.y0
            )));
        }
        let tiles_x = (u64::from(shape.x1 - tx0)).div_ceil(u64::from(tw));
        let tiles_y = (u64::from(shape.y1 - ty0)).div_ceil(u64::from(th));
        if tiles_x * tiles_y > 65_535 {
            return Err(invalid(format!(
                "{tiles_x}x{tiles_y} tiles: at most 65535 (T.800 A.4.2)"
            )));
        }
        for (c, comp) in shape.comps.iter().enumerate() {
            if !(1..=38).contains(&comp.precision) || comp.dx == 0 || comp.dy == 0 {
                return Err(no_image(format!(
                    "component {c} of {} bits sampled every {}x{}: 1 to 38 bits, 1 to 255 apart",
                    comp.precision, comp.dx, comp.dy
                )));
            }
        }
        check_positions(params, shape)?;
        let comps: Vec<CompPlan> = (0..n).map(|c| comp_plan(params, c as u16)).collect();
        // The parameters were built for some image. This one may have more
        // components than those with parameters of their own, and an alpha
        // another would be coded without.
        for (c, comp) in comps.iter().enumerate() {
            check_component(params.profile, c as u16, comp)?;
        }
        // Past 256 components a change takes 9 bytes of the one POC marker
        // segment a header holds (T.800 A.6.6, Table A.32).
        let changes = params.progression_changes.len();
        if n > 256 && changes > MAX_WIDE_PROGRESSION_CHANGES {
            return Err(invalid(format!(
                "{changes} progression changes: a POC marker segment holds at most \
                 {MAX_WIDE_PROGRESSION_CHANGES} for more than 256 components"
            )));
        }
        for (i, pc) in params.progression_changes.iter().enumerate() {
            if usize::from(pc.components.start) >= n {
                return Err(invalid(format!(
                    "progression change {i} starts at component {} of {n}",
                    pc.components.start
                )));
            }
        }
        let joinable = n >= 3
            && shape.comps[1..3].iter().all(|c| {
                (c.dx, c.dy, c.precision)
                    == (
                        shape.comps[0].dx,
                        shape.comps[0].dy,
                        shape.comps[0].precision,
                    )
            })
            && comps[1..3]
                .iter()
                .all(|c| c.style.reversible == comps[0].style.reversible);
        let mct = match mct.or(params.colour_transform) {
            Some(true) if !joinable => {
                return Err(invalid(
                    "the colour transform on components that do not share a sample separation, \
                     precision and wavelet (T.800 G.2)"
                        .to_owned(),
                ));
            }
            Some(on) => on,
            None => joinable && params.content == Content::Colour,
        };
        let mut comps = comps;
        for (c, comp) in comps.iter_mut().enumerate() {
            comp.kind = Kind::of(
                shape.comps[c].precision,
                comp.style.reversible,
                mct && c < 3,
            );
        }
        if let Some(roi) = &params.roi {
            if let Some(&c) = roi
                .components
                .iter()
                .flatten()
                .find(|&&c| usize::from(c) >= n)
            {
                return Err(invalid(format!(
                    "a region of interest on component {c} of an image of {n} components"
                )));
            }
            if let Some((w, h, _)) = &roi.mask
                && (*w, *h) != (shape.x1 - shape.x0, shape.y1 - shape.y0)
            {
                return Err(invalid(format!(
                    "a region of interest mask of {w}x{h} for an image of {}x{}",
                    shape.x1 - shape.x0,
                    shape.y1 - shape.y0
                )));
            }
        }
        if !params.registration.is_empty() && params.registration.len() != n {
            return Err(invalid(format!(
                "{} component registration offsets for {n} components",
                params.registration.len()
            )));
        }
        // Lcrg, at most 65,534, holds four bytes for each component.
        if !params.registration.is_empty() && n > 16_383 {
            return Err(invalid(format!(
                "component registration for {n} components: CRG holds at most 16383"
            )));
        }
        let pocs = params
            .progression_changes
            .iter()
            .map(|pc| Poc {
                res_start: pc.resolutions.start,
                comp_start: pc.components.start,
                layer_end: pc.layer_end,
                res_end: pc.resolutions.end,
                comp_end: pc.components.end,
                progression: pc.progression,
                part: 0,
            })
            .collect();
        // Bit 14 of Rsiz says the codestream is an HTJ2K one (T.814 A.2).
        let ht = comps
            .iter()
            .any(|c: &CompPlan| c.style.block_style & block_style::HT != 0);
        // An HTJ2K codestream names its profile as that of the Part 1
        // codestream it corresponds to, in a CPF marker segment (A.6).
        let profile = match params.profile {
            Profile::Unrestricted => 0,
            Profile::Zero => 1,
            Profile::One => 2,
        };
        let siz = Siz {
            rsiz: if ht { RSIZ_HT } else { profile },
            x1: shape.x1,
            y1: shape.y1,
            x0: shape.x0,
            y0: shape.y0,
            tw,
            th,
            tx0,
            ty0,
            tiles_x: tiles_x as u32,
            tiles_y: tiles_y as u32,
            components: shape.comps.clone(),
        };
        check_profile(params, &siz, &comps)?;
        Ok(Self {
            siz,
            comps,
            mct,
            progression: params.progression,
            pocs,
            sop: params.markers.contains(super::Markers::SOP),
            eph: params.markers.contains(super::Markers::EPH),
            cpf: (ht && profile != 0).then_some(profile),
            registration: params.registration.clone(),
        })
    }

    /// Each tile's parameters, as a decoder works them out from the
    /// headers this plan writes, with `layers` layers. Quantisation
    /// matters only for its count of subbands: the encoder lays tiles out
    /// for their geometry and keeps its own steps.
    pub(crate) fn tile_params(&self, layers: u16) -> TileParams {
        // No progression change, made once rather than for every encode.
        static NONE: LazyLock<Arc<[Poc]>> = LazyLock::new(|| Arc::from([]));
        // A component of as many levels as the one before shares its
        // quantisation, which is alike: an image's components mostly are,
        // and every encode lays its tiles out.
        let mut last: Option<Arc<Quant>> = None;
        let comps = self
            .comps
            .iter()
            .map(|c| {
                let count = 3 * usize::from(c.style.levels) + 1;
                let quant = match &last {
                    Some(q) if q.steps.len() == count => Arc::clone(q),
                    _ => Arc::new(Quant {
                        style: 2,
                        guard_bits: 1,
                        steps: vec![(8, 0); count],
                    }),
                };
                last = Some(Arc::clone(&quant));
                CompParams {
                    style: c.style,
                    quant,
                    roi_shift: 0,
                }
            })
            .collect();
        let pocs = if self.pocs.is_empty() {
            Arc::clone(&NONE)
        } else {
            Arc::from(self.pocs.as_slice())
        };
        TileParams {
            progression: self.progression,
            layers,
            mct: self.mct,
            sop: self.sop,
            eph: self.eph,
            pocs,
            comps: CompList::from_params(comps),
        }
    }

    /// Tile `index`'s area on the reference grid.
    pub(crate) fn tile_rect(&self, index: u32) -> Rect {
        self.siz.tile_rect(index)
    }

    /// The highest resolution any component has, plus one.
    pub(crate) fn resolutions(&self) -> u8 {
        self.comps
            .iter()
            .map(|c| c.style.levels + 1)
            .max()
            .unwrap_or(1)
    }
}

/// Refuses a progression driven by position, RPCL or PCRL, over an image
/// a component of which is sampled other than a power of two apart on
/// either axis: T.800 B.12.1.3 has XRsiz and YRsiz powers of two for each
/// component to use RPCL ("must"), and B.12.1.4 to use PCRL ("shall").
/// The progressions packets are ordered by are the progression changes',
/// where there are any, which take the place of COD's (B.12.3), and
/// COD's otherwise. Every component of the image is held to it, those a
/// change's volume leaves out among them, as the clauses' "each
/// component" reads.
fn check_positions(params: &EncodeParams, shape: &Shape) -> Result<(), Error> {
    let name = |p: Progression| match p {
        Progression::Rpcl => Some("RPCL"),
        Progression::Pcrl => Some("PCRL"),
        _ => None,
    };
    let used = if params.progression_changes.is_empty() {
        name(params.progression)
    } else {
        params
            .progression_changes
            .iter()
            .find_map(|pc| name(pc.progression))
    };
    let Some(name) = used else {
        return Ok(());
    };
    let odd = shape
        .comps
        .iter()
        .enumerate()
        .find(|(_, c)| !c.dx.is_power_of_two() || !c.dy.is_power_of_two());
    if let Some((c, comp)) = odd {
        return Err(invalid(format!(
            "{name} over component {c} sampled every {}x{}: RPCL and PCRL take sample \
             separations that are powers of two (T.800 B.12.1.3, B.12.1.4)",
            comp.dx, comp.dy
        )));
    }
    Ok(())
}

/// Refuses a Profile 0 tile some resolution of which, of at most 128x128,
/// has more than one precinct (T.800 Table A.45).
pub(crate) fn check_precincts(profile: Profile, layout: &crate::tile::Tile) -> Result<(), Error> {
    if profile != Profile::Zero {
        return Ok(());
    }
    for res in &layout.resolutions {
        let (w, h) = (res.rect.width(), res.rect.height());
        if w <= 128 && h <= 128 && res.pw * res.ph > 1 {
            return Err(invalid(format!(
                "Profile 0: a resolution of {w}x{h} in {}x{} precincts, one at most 128x128 (T.800 \
                 Table A.45)",
                res.pw, res.ph
            )));
        }
    }
    Ok(())
}

/// The refusal of parameters that break `profile`, saying `what` does.
fn breaks(profile: Profile, what: &str) -> Error {
    let name = match profile {
        Profile::Unrestricted => "no profile",
        Profile::Zero => "Profile 0",
        Profile::One => "Profile 1",
    };
    invalid(format!("{name}: {what} (T.800 Table A.45)"))
}

/// Refuses what no image could be encoded with, where it shows only in what
/// a component takes of its own parameters and the image's together, or of
/// several parameters at once. Each value was checked on its own
/// ([`EncodeParams::check`]), and what an image has of components is checked
/// with it ([`Plan::new`]).
///
/// The image of the fewest components is tried first. One more, which takes
/// the image's parameters, may be the one of HT code-blocks a header needs;
/// and an opaque alpha, where one is dropped, takes what is said of it along.
pub(crate) fn check_together(params: &EncodeParams) -> Result<(), Error> {
    let last = params.components.last().map_or(0, |e| e.0);
    let Err(refused) = check_components(params, last) else {
        return Ok(());
    };
    let dropped = |&alpha: &u16| {
        params.drops_alpha(usize::from(alpha))
            && last <= alpha
            && check_components(&params.without_component(alpha.into()), alpha - 1).is_ok()
    };
    if check_components(params, last.saturating_add(1)).is_ok() || [1, 3].iter().any(dropped) {
        return Ok(());
    }
    Err(refused)
}

/// Refuses what an image of the components up to `last` could not be encoded
/// with, whatever its samples: the parameters of each, of which those that
/// take the image's are alike, and what is said of the image.
fn check_components(params: &EncodeParams, last: u16) -> Result<(), Error> {
    let own = |c: u16| params.components.binary_search_by_key(&c, |e| e.0).is_ok();
    let plain = (0..=last).find(|&c| !own(c));
    let mut comps: Vec<u16> = params.components.iter().map(|e| e.0).collect();
    comps.extend(plain);
    comps.sort_unstable();
    let mut ht = false;
    for c in comps {
        let comp = comp_plan(params, c);
        check_component(params.profile, c, &comp)?;
        ht |= comp.style.block_style & block_style::HT != 0;
    }
    check_declared(params)?;
    params.jp2.as_ref().map_or(Ok(()), |jp2| jp2.check(ht))
}

/// Refuses component `c` as `comp` codes it where no image of it could be
/// encoded: precincts of a sample above the lowest resolution, and
/// code-blocks `profile` does not allow.
fn check_component(profile: Profile, c: u16, comp: &CompPlan) -> Result<(), Error> {
    // The last precinct size given repeats: past the lowest resolution it
    // must be at least 1.
    for r in 1..=usize::from(comp.style.levels) {
        let (x, y) = comp.style.precinct(r);
        if comp.precincts && (x == 0 || y == 0) {
            return Err(invalid(format!(
                "component {c}'s precinct exponents ({x}, {y}) at resolution {r}: at least 1 past \
                 the lowest resolution (T.800 A.21)"
            )));
        }
    }
    check_profile_blocks(profile, c, &comp.style)
}

/// Refuses what Profile 0 does not allow any image, beside its components'
/// code-blocks ([`check_profile_blocks`]).
fn check_declared(params: &EncodeParams) -> Result<(), Error> {
    if params.profile != Profile::Zero {
        return Ok(());
    }
    if params.markers.contains(Markers::PPM) || params.markers.contains(Markers::PPT) {
        return Err(breaks(Profile::Zero, "packed packet headers (PPM, PPT)"));
    }
    if let Some(first) = params.progression_changes.first()
        && (first.resolutions.start, first.components.start) != (0, 0)
    {
        return Err(breaks(
            Profile::Zero,
            "a first progression change not from resolution 0 and component 0",
        ));
    }
    Ok(())
}

/// Refuses code-blocks of component `c` that `profile` does not allow.
fn check_profile_blocks(profile: Profile, c: u16, style: &CodingStyle) -> Result<(), Error> {
    let (xcb, ycb) = (style.xcb, style.ycb);
    let (w, h) = (1 << xcb, 1 << ycb);
    let banned = BlockStyle::BYPASS | BlockStyle::RESET | BlockStyle::VERTICALLY_CAUSAL;
    let what = match profile {
        Profile::One if xcb > 6 || ycb > 6 => {
            format!("component {c}'s code-blocks of {w}x{h}, at most 64 a side")
        }
        Profile::Zero if xcb != ycb || !(5..=6).contains(&xcb) => {
            format!("component {c}'s code-blocks of {w}x{h}: 32x32 or 64x64")
        }
        Profile::Zero if style.block_style & banned.bits() != 0 => {
            format!("component {c}'s bypass, reset or vertically causal code-blocks")
        }
        _ => return Ok(()),
    };
    Err(breaks(profile, &what))
}

/// Refuses an image that breaks the profile the parameters declare (T.800
/// Table A.45), and what they set that breaks it for this image, but for its
/// components' code-blocks ([`check_component`]). The precincts of Profile 0
/// wait for the layout ([`check_precincts`]), and so do its tile-parts
/// written tile by tile ([`check_tile_parts`]).
fn check_profile(params: &EncodeParams, siz: &Siz, comps: &[CompPlan]) -> Result<(), Error> {
    if params.profile == Profile::Unrestricted {
        return Ok(());
    }
    check_declared(params)?;
    let fail = |what: String| Err(breaks(params.profile, &what));
    if siz.x1 >= 1 << 31 || siz.y1 >= 1 << 31 {
        return fail(format!(
            "an image reaching {}x{} on the reference grid, below 2^31 each",
            siz.x1, siz.y1
        ));
    }
    let one_tile = u64::from(siz.tw) + u64::from(siz.tx0) >= u64::from(siz.x1)
        && u64::from(siz.th) + u64::from(siz.ty0) >= u64::from(siz.y1);
    if params.profile == Profile::One {
        let least = siz
            .components
            .iter()
            .map(|c| c.dx.min(c.dy))
            .min()
            .unwrap_or(1);
        if !one_tile && (siz.tw != siz.th || u64::from(siz.tw) > 1024 * u64::from(least)) {
            return fail(format!(
                "tiles of {}x{}: square, at most 1024 times the finest sample separation, or one tile",
                siz.tw, siz.th
            ));
        }
        // Each tile's lowest resolution of the first four components at
        // most 128 a side, on the reference grid.
        let ceil = |v: u32, levels: u8| u64::from(v).div_ceil(1u64 << levels.min(63));
        for t in 0..siz.tiles() {
            let r = siz.tile_rect(t);
            for (c, comp) in comps.iter().enumerate().take(4) {
                let l = comp.style.levels;
                let (w, h) = (ceil(r.x1, l) - ceil(r.x0, l), ceil(r.y1, l) - ceil(r.y0, l));
                if w > 128 || h > 128 {
                    return fail(format!(
                        "tile {t}'s lowest resolution of component {c}, {w}x{h}, at most 128x128"
                    ));
                }
            }
        }
        return Ok(());
    }
    if (siz.x0, siz.y0, siz.tx0, siz.ty0) != (0, 0, 0, 0) {
        return fail("an image or tile grid off the origin".to_owned());
    }
    if !one_tile && (siz.tw, siz.th) != (128, 128) {
        return fail(format!(
            "tiles of {}x{}: 128x128, or one tile",
            siz.tw, siz.th
        ));
    }
    for (c, comp) in siz.components.iter().enumerate() {
        if ![1, 2, 4].contains(&comp.dx) || ![1, 2, 4].contains(&comp.dy) {
            return fail(format!(
                "component {c} sampled every {}x{}: 1, 2 or 4",
                comp.dx, comp.dy
            ));
        }
    }
    for (c, comp) in comps.iter().enumerate() {
        // The lowest resolution of the first four components at most
        // 128x128.
        if c < 4 {
            let d = |v: u32| {
                let l = u32::from(comp.style.levels);
                if l >= 32 {
                    u32::from(v > 0)
                } else {
                    v.div_ceil(1 << l)
                }
            };
            let (w, h) = if one_tile {
                (d(siz.x1) - d(siz.x0), d(siz.y1) - d(siz.y0))
            } else {
                (d(128), d(128))
            };
            if w > 128 || h > 128 {
                return fail(format!(
                    "component {c}'s lowest resolution of {w}x{h}, at most 128x128"
                ));
            }
        }
    }
    Ok(())
}

/// Refuses, under Profile 0, tile-parts written tile by tile where a tile
/// before the last has more than one, `parts` giving each tile's count as
/// the layout split its packets.
///
/// Table A.45 has "Tile-parts with TPsot = 0 of every tile before any
/// tile-parts with TPsot > 0, Tile-parts Isot = 0 to Isot =
/// number_of_tiles - 1, in sequential order for all tile-parts with TPsot
/// = 0". Written tile by tile ([`TileAllocation::PerTile`]), each tile's
/// tile-parts follow one another, so a tile's second comes before the next
/// tile's first unless the tile has one; a split that gives each tile
/// before the last one tile-part (a split by layers of one layer, by
/// components of one component, or by resolutions of none past the
/// lowest) keeps the rule. Over every tile ([`TileAllocation::Global`])
/// every tile's first tile-part is written first, in tile order, whatever
/// the split.
pub(crate) fn check_tile_parts(
    params: &EncodeParams,
    parts: impl ExactSizeIterator<Item = usize>,
) -> Result<(), Error> {
    if params.profile != Profile::Zero || params.allocation != TileAllocation::PerTile {
        return Ok(());
    }
    let tiles = parts.len();
    for (t, n) in parts.enumerate() {
        if n > 1 && t + 1 < tiles {
            return Err(invalid(format!(
                "Profile 0: tile {t}'s {n} tile-parts written tile by tile, its second before \
                 tile {}'s first: every tile's first tile-part comes first (T.800 Table A.45)",
                t + 1
            )));
        }
    }
    Ok(())
}

/// Component `c`'s parameters: its own where `params` sets them, else the
/// image's.
fn comp_plan(params: &EncodeParams, c: u16) -> CompPlan {
    let own = params
        .components
        .binary_search_by_key(&c, |e| e.0)
        .ok()
        .map(|i| &params.components[i].1);
    let levels = own.and_then(|o| o.levels).unwrap_or(params.levels);
    let reversible = own.and_then(|o| o.reversible).unwrap_or(params.reversible);
    let (bw, bh) = own
        .and_then(|o| o.code_blocks)
        .unwrap_or(params.code_blocks);
    let block_style = own
        .and_then(|o| o.block_style)
        .unwrap_or(params.block_style);
    let list = own
        .and_then(|o| o.precincts.as_deref())
        .unwrap_or(&params.precincts);
    let mut precincts = [0xFF; 33];
    if let Some(&last) = list.last() {
        for (r, p) in precincts.iter_mut().enumerate() {
            let (x, y) = list.get(r).copied().unwrap_or(last);
            *p = x | y << 4;
        }
    }
    CompPlan {
        style: CodingStyle {
            levels,
            xcb: bw.trailing_zeros() as u8,
            ycb: bh.trailing_zeros() as u8,
            block_style: block_style.bits(),
            reversible,
            precincts,
        },
        precincts: !list.is_empty(),
        quant: own
            .and_then(|o| o.quantisation)
            .unwrap_or(params.quantisation),
        kind: Kind::F32,
    }
}
