//! An encode's plan: its parameters checked against Part 1's limits and
//! the image, and resolved into what each component is coded with, in the
//! decoder's own types, so that the encoder lays out its tiles and orders
//! its packets as a decoder will read them.

use std::sync::Arc;

use super::params::{Content, EncodeParams, Quantisation};
use super::samples::Kind;
use crate::codestream::{CodingStyle, CompList, Poc, Quant, Rect, Siz};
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
#[derive(Clone, Debug)]
pub(crate) struct Plan {
    pub(crate) siz: Siz,
    pub(crate) comps: Vec<CompPlan>,
    pub(crate) mct: bool,
    pub(crate) progression: Progression,
    pub(crate) pocs: Vec<Poc>,
    pub(crate) sop: bool,
    pub(crate) eph: bool,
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
            return Err(invalid(format!("{n} components: 1 to 16384")));
        }
        if shape.x1 <= shape.x0 || shape.y1 <= shape.y0 {
            return Err(Error::InvalidRequest("an image of no samples"));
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
                return Err(invalid(format!(
                    "component {c} of {} bits sampled every {}x{}: 1 to 38 bits, 1 to 255 apart",
                    comp.precision, comp.dx, comp.dy
                )));
            }
        }
        let comps: Vec<CompPlan> = (0..n).map(|c| comp_plan(params, c as u16)).collect();
        for (c, comp) in comps.iter().enumerate() {
            // The last precinct size given repeats: past the lowest
            // resolution it must be at least 1.
            for r in 1..=usize::from(comp.style.levels) {
                let (x, y) = comp.style.precinct(r);
                if comp.precincts && (x == 0 || y == 0) {
                    return Err(invalid(format!(
                        "component {c}'s precinct exponents ({x}, {y}) at resolution {r}: at                          least 1 past the lowest resolution (T.800 A.21)"
                    )));
                }
            }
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
            let precision = shape.comps[c].precision;
            comp.kind =
                Kind::of(precision, comp.style.reversible, mct && c < 3).ok_or_else(|| {
                    invalid(format!(
                        "component {c} of {precision} bits with the {} wavelet: not written yet",
                        if comp.style.reversible { "5/3" } else { "9/7" }
                    ))
                })?;
        }
        if !params.registration.is_empty() && params.registration.len() != n {
            return Err(invalid(format!(
                "{} component registration offsets for {n} components",
                params.registration.len()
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
            })
            .collect();
        let siz = Siz {
            rsiz: 0,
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
        Ok(Self {
            siz,
            comps,
            mct,
            progression: params.progression,
            pocs,
            sop: params.markers.contains(super::Markers::SOP),
            eph: params.markers.contains(super::Markers::EPH),
            registration: params.registration.clone(),
        })
    }

    /// Each tile's parameters, as a decoder works them out from the
    /// headers this plan writes, with `layers` layers. Quantisation
    /// matters only for its count of subbands: the encoder lays tiles out
    /// for their geometry and keeps its own steps.
    pub(crate) fn tile_params(&self, layers: u16) -> TileParams {
        let comps = self
            .comps
            .iter()
            .map(|c| CompParams {
                style: c.style,
                quant: Arc::new(Quant {
                    style: 2,
                    guard_bits: 1,
                    steps: vec![(8, 0); 3 * usize::from(c.style.levels) + 1],
                }),
                roi_shift: 0,
            })
            .collect();
        TileParams {
            progression: self.progression,
            layers,
            mct: self.mct,
            sop: self.sop,
            eph: self.eph,
            pocs: Arc::from(self.pocs.as_slice()),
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
