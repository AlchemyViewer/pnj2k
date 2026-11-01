//! A tile's coding parameters, resolved per component, and its geometry:
//! tile-components, resolutions, subbands, precincts and code-blocks
//! (T.800 Annex B).
//!
//! The geometry lives in flat arrays, each item naming where its children
//! start in the next, so that a decoder keeps one [`Tile`] and lays each
//! tile out in it again without allocating once the arrays have grown.

use crate::codestream::{Codestream, CodingParams, CodingStyle, Poc, Progression, Quant, Rect};
use crate::tier2::TagTrees;
use crate::{Error, limits};

/// A tile's coding parameters, with the precedence of T.800 A.6.1: a
/// tile-part header's COC over its COD over the main header's COC over its
/// COD, and the same for QCC, QCD and RGN.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TileParams {
    pub(crate) progression: Progression,
    pub(crate) layers: u16,
    pub(crate) mct: bool,
    pub(crate) sop: bool,
    pub(crate) eph: bool,
    pub(crate) pocs: Vec<Poc>,
    pub(crate) comps: Vec<CompParams>,
}

/// One tile-component's coding parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompParams {
    pub(crate) style: CodingStyle,
    pub(crate) quant: Quant,
    pub(crate) roi_shift: u8,
}

/// Component `c`'s entry of a per-component list, where it has one.
fn pick<T>(list: &[Option<T>], c: usize) -> Option<&T> {
    list.get(c).and_then(Option::as_ref)
}

impl TileParams {
    /// The parameters of a tile whose tile-part headers give `tile`, or of
    /// one that gives none.
    pub(crate) fn resolve(
        components: usize,
        main: &CodingParams,
        tile: Option<&CodingParams>,
    ) -> Self {
        let main_cod = main.cod.as_ref().expect("the parse requires COD");
        let tile_cod = tile.and_then(|t| t.cod.as_ref());
        let cod = tile_cod.unwrap_or(main_cod);
        let main_qcd = main.qcd.as_ref().expect("the parse requires QCD");
        let comps = (0..components)
            .map(|c| {
                let style = tile
                    .and_then(|t| pick(&t.coc, c))
                    .or(tile_cod.map(|d| &d.style))
                    .or(pick(&main.coc, c))
                    .unwrap_or(&main_cod.style);
                let quant = tile
                    .and_then(|t| pick(&t.qcc, c).or(t.qcd.as_ref()))
                    .or(pick(&main.qcc, c))
                    .unwrap_or(main_qcd);
                let roi = tile
                    .and_then(|t| pick(&t.rgn, c))
                    .or(pick(&main.rgn, c))
                    .copied()
                    .unwrap_or(0);
                CompParams {
                    style: *style,
                    quant: quant.clone(),
                    roi_shift: roi,
                }
            })
            .collect();
        let pocs = match tile {
            Some(t) if !t.poc.is_empty() => t.poc.clone(),
            _ => main.poc.clone(),
        };
        Self {
            progression: cod.progression,
            layers: cod.layers,
            mct: cod.mct,
            sop: cod.sop,
            eph: cod.eph,
            pocs,
            comps,
        }
    }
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

/// A tile's geometry and Tier-2 state.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tile {
    pub(crate) comps: Vec<TileComp>,
    pub(crate) resolutions: Vec<Res>,
    pub(crate) bands: Vec<Band>,
    pub(crate) precincts: Vec<Precinct>,
    pub(crate) precinct_bands: Vec<PrecinctBand>,
    pub(crate) blocks: Vec<CodeBlock>,
    pub(crate) contributions: Vec<Contribution>,
    pub(crate) tags: TagTrees,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TileComp {
    pub(crate) levels: u8,
    pub(crate) dx: u32,
    pub(crate) dy: u32,
    /// Its first resolution in [`Tile::resolutions`]; it has `levels + 1`.
    pub(crate) res: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Res {
    pub(crate) rect: Rect,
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

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Band {
    pub(crate) orient: Orient,
    pub(crate) rect: Rect,
    /// Code-block size exponents, after the precinct's limit.
    pub(crate) xcb: u8,
    pub(crate) ycb: u8,
    /// Magnitude bit-planes, Mb (T.800 E.1.1.1).
    pub(crate) mb: i32,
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

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Precinct {
    /// Its first entry in [`Tile::precinct_bands`], one for each of its
    /// resolution's subbands.
    pub(crate) bands: u32,
    /// Layers whose packets have been read whole.
    pub(crate) complete: u16,
    /// Layers whose packets the progression has reached.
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
    pub(crate) inclusion: u32,
    pub(crate) zero_planes: u32,
}

/// No contribution: the end of a code-block's list.
pub(crate) const NONE: u32 = u32::MAX;

/// A code-block: its area in its subband, its Tier-2 state and the
/// contributions packets have given it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CodeBlock {
    pub(crate) rect: Rect,
    pub(crate) included: bool,
    pub(crate) lblock: u8,
    pub(crate) zero_planes: u8,
    /// Whether a contribution was missing, so that no later one counts.
    pub(crate) closed: bool,
    /// Coding passes its packet headers have given it.
    pub(crate) signalled: u32,
    /// Coding passes whose data is present.
    pub(crate) passes: u32,
    /// Passes in its last codeword segment.
    pub(crate) segment_passes: u32,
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
            first: NONE,
            last: NONE,
        }
    }
}

/// Coding passes a packet gives a code-block and the bytes that hold them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Contribution {
    pub(crate) start: usize,
    pub(crate) len: u32,
    pub(crate) passes: u16,
    /// The quality layer whose packet gave it.
    pub(crate) layer: u16,
    /// Whether it begins a codeword segment.
    pub(crate) new_segment: bool,
    /// The code-block's next contribution, or [`NONE`].
    pub(crate) next: u32,
}

impl Contribution {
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

pub(crate) fn rect_at_level(r: Rect, e: u32) -> Rect {
    Rect {
        x0: ceil_div_pow2(r.x0.into(), e) as u32,
        y0: ceil_div_pow2(r.y0.into(), e) as u32,
        x1: ceil_div_pow2(r.x1.into(), e) as u32,
        y1: ceil_div_pow2(r.y1.into(), e) as u32,
    }
}

/// A subband's area (T.800 B.5): `ceil((tc - 2^(nb-1) * ob) / 2^nb)`.
fn band_rect(tc: Rect, nb: u32, orient: Orient) -> Rect {
    let (xob, yob) = orient.offsets();
    let edge = |v: u32, ob: u32| -> u32 {
        if nb == 0 {
            return v;
        }
        let d = 1i64 << nb;
        let off = i64::from(ob) << (nb - 1);
        (i64::from(v) - off + d - 1).div_euclid(d).max(0) as u32
    };
    Rect {
        x0: edge(tc.x0, xob),
        y0: edge(tc.y0, yob),
        x1: edge(tc.x1, xob),
        y1: edge(tc.y1, yob),
    }
}

/// A tile-component's area on its own grid.
pub(crate) fn component_rect(tile: Rect, dx: u32, dy: u32) -> Rect {
    Rect {
        x0: tile.x0.div_ceil(dx),
        y0: tile.y0.div_ceil(dy),
        x1: tile.x1.div_ceil(dx),
        y1: tile.y1.div_ceil(dy),
    }
}

impl Tile {
    /// Lays out tile `rect`'s code-blocks and precincts, refusing more of
    /// either than the limits allow before any is made.
    pub(crate) fn layout(
        &mut self,
        cs: &Codestream,
        rect: Rect,
        p: &TileParams,
    ) -> Result<(), Error> {
        self.comps.clear();
        self.resolutions.clear();
        self.bands.clear();
        self.precincts.clear();
        self.precinct_bands.clear();
        self.blocks.clear();
        self.contributions.clear();
        self.tags.clear();
        let mut blocks = 0u64;
        let mut precincts = 0u64;
        for (c, cp) in p.comps.iter().enumerate() {
            let comp = cs.siz.components[c];
            let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
            let crect = component_rect(rect, dx, dy);
            let levels = cp.style.levels;
            let precision = i32::from(comp.precision);
            self.comps.push(TileComp {
                levels,
                dx,
                dy,
                res: self.resolutions.len() as u32,
            });
            for r in 0..=levels {
                let rr = rect_at_level(crect, u32::from(levels - r));
                let (ppx, ppy) = cp.style.precinct(r.into());
                let (pw, ph) = if rr.is_empty() {
                    (0, 0)
                } else {
                    let count = |lo: u32, hi: u32, e: u8| {
                        (ceil_div_pow2(hi.into(), e.into()) - (u64::from(lo) >> e)) as u32
                    };
                    (count(rr.x0, rr.x1, ppx), count(rr.y0, rr.y1, ppy))
                };
                precincts += u64::from(pw) * u64::from(ph);
                limits::check("precincts in a tile", precincts, cs.limits.max_code_blocks)?;
                let orients: &[Orient] = if r == 0 {
                    &[Orient::Ll]
                } else {
                    &[Orient::Hl, Orient::Lh, Orient::Hh]
                };
                let (pbx, pby) = if r == 0 {
                    (ppx, ppy)
                } else {
                    (ppx - 1, ppy - 1)
                };
                let xcb = cp.style.xcb.min(pbx);
                let ycb = cp.style.ycb.min(pby);
                self.resolutions.push(Res {
                    rect: rr,
                    ppx,
                    ppy,
                    pw,
                    ph,
                    bands: self.bands.len() as u32,
                    band_count: orients.len() as u8,
                    precincts: 0,
                });
                for (b, &orient) in orients.iter().enumerate() {
                    let nb = if r == 0 { levels } else { levels - r + 1 };
                    let band = band_rect(crect, nb.into(), orient);
                    let index = if r == 0 {
                        0
                    } else {
                        1 + 3 * (usize::from(r) - 1) + b
                    };
                    let (eps, mant) = cp.quant.step(index, nb, levels).ok_or(Error::Invalid {
                        what: "quantisation for fewer subbands than the tile-component has",
                        offset: 0,
                    })?;
                    let mb = i32::from(cp.quant.guard_bits) + eps - 1;
                    let rb = precision + orient.gain_bits();
                    let step = (f64::from(rb - eps)).exp2() * (1.0 + f64::from(mant) / 2048.0);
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
                    limits::check("code-blocks in a tile", blocks, cs.limits.max_code_blocks)?;
                    self.bands.push(Band {
                        orient,
                        rect: band,
                        xcb,
                        ycb,
                        mb,
                        step,
                        bx0,
                        by0,
                        bw,
                        bh,
                        blocks: 0,
                    });
                }
            }
        }
        // Make the code-blocks and precincts only once every count has
        // passed its limit.
        for band in &mut self.bands {
            band.blocks = self.blocks.len() as u32;
            for j in 0..band.bh {
                for i in 0..band.bw {
                    let (bx, by) = (band.bx0 + i, band.by0 + j);
                    let cell = Rect {
                        x0: (bx << band.xcb).max(band.rect.x0),
                        y0: (by << band.ycb).max(band.rect.y0),
                        x1: ((u64::from(bx) + 1) << band.xcb).min(band.rect.x1.into()) as u32,
                        y1: ((u64::from(by) + 1) << band.ycb).min(band.rect.y1.into()) as u32,
                    };
                    self.blocks.push(CodeBlock {
                        rect: cell,
                        ..CodeBlock::default()
                    });
                }
            }
        }
        for c in 0..self.comps.len() {
            let tc = self.comps[c];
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
        Ok(())
    }

    fn precinct(&mut self, res: &Res, r: usize, i: u32, j: u32) {
        let cell_x0 = (u64::from(res.rect.x0 >> res.ppx) + u64::from(i)) << res.ppx;
        let cell_y0 = (u64::from(res.rect.y0 >> res.ppy) + u64::from(j)) << res.ppy;
        let (shift, cw, ch) = if r == 0 {
            (0, 1u64 << res.ppx, 1u64 << res.ppy)
        } else {
            (1, 1u64 << (res.ppx - 1), 1u64 << (res.ppy - 1))
        };
        self.precincts.push(Precinct {
            bands: self.precinct_bands.len() as u32,
            complete: 0,
            visited: 0,
        });
        for b in 0..usize::from(res.band_count) {
            let band = self.bands[res.bands as usize + b];
            let x0 = (cell_x0 >> shift).max(band.rect.x0.into());
            let y0 = (cell_y0 >> shift).max(band.rect.y0.into());
            let x1 = ((cell_x0 >> shift) + cw).min(band.rect.x1.into());
            let y1 = ((cell_y0 >> shift) + ch).min(band.rect.y1.into());
            let (bx0, by0, bx1, by1) = if x0 >= x1 || y0 >= y1 {
                (0, 0, 0, 0)
            } else {
                (
                    (x0 >> band.xcb) as u32,
                    (y0 >> band.ycb) as u32,
                    ceil_div_pow2(x1, band.xcb.into()) as u32,
                    ceil_div_pow2(y1, band.ycb.into()) as u32,
                )
            };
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

    /// Component `c`'s resolutions.
    pub(crate) fn comp_resolutions(&self, c: usize) -> &[Res] {
        let tc = &self.comps[c];
        let start = tc.res as usize;
        &self.resolutions[start..start + usize::from(tc.levels) + 1]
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
}
