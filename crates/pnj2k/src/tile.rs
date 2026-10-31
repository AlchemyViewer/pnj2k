//! A tile's coding parameters, resolved per component, and its geometry:
//! tile-components, resolutions, subbands, precincts and code-blocks
//! (T.800 Annex B).

use std::ops::Range;

use crate::codestream::{Codestream, CodingStyle, Poc, Progression, Quant, Rect};
use crate::tier2::TagTree;
use crate::{Error, limits};

/// A tile's coding parameters, with the precedence of T.800 A.6.1: a
/// tile-part header's COC over its COD over the main header's COC over its
/// COD, and the same for QCC, QCD and RGN.
#[derive(Clone, Debug)]
pub(crate) struct TileParams {
    pub(crate) index: u32,
    pub(crate) rect: Rect,
    pub(crate) progression: Progression,
    pub(crate) layers: u16,
    pub(crate) mct: bool,
    pub(crate) sop: bool,
    pub(crate) eph: bool,
    pub(crate) pocs: Vec<Poc>,
    pub(crate) comps: Vec<CompParams>,
}

/// One tile-component's coding parameters.
#[derive(Clone, Debug)]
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
    pub(crate) fn resolve(cs: &Codestream, index: u32) -> Self {
        let main = &cs.main;
        let tile = cs.tiles[index as usize].as_deref().map(|t| &t.params);
        let main_cod = main.cod.as_ref().expect("the parse requires COD");
        let tile_cod = tile.and_then(|t| t.cod.as_ref());
        let cod = tile_cod.unwrap_or(main_cod);
        let main_qcd = main.qcd.as_ref().expect("the parse requires QCD");
        let comps = (0..cs.siz.components.len())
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
            index,
            rect: cs.siz.tile_rect(index),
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Orient {
    Ll,
    Hl,
    Lh,
    Hh,
}

impl Orient {
    /// Horizontal and vertical high-pass flags (xob, yob).
    fn offsets(self) -> (u32, u32) {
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
#[derive(Debug)]
pub(crate) struct Tile {
    pub(crate) comps: Vec<TileComp>,
}

#[derive(Debug)]
pub(crate) struct TileComp {
    pub(crate) levels: u8,
    pub(crate) dx: u32,
    pub(crate) dy: u32,
    pub(crate) resolutions: Vec<Res>,
}

#[derive(Debug)]
pub(crate) struct Res {
    pub(crate) rect: Rect,
    pub(crate) ppx: u8,
    pub(crate) ppy: u8,
    /// Precincts across and down.
    pub(crate) pw: u32,
    pub(crate) ph: u32,
    pub(crate) bands: Vec<Band>,
    pub(crate) precincts: Vec<Precinct>,
}

#[derive(Debug)]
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
    pub(crate) blocks: Vec<CodeBlock>,
}

#[derive(Debug)]
pub(crate) struct Precinct {
    pub(crate) bands: Vec<PrecinctBand>,
    /// Layers whose packets have been read whole.
    pub(crate) complete: u16,
}

/// The code-blocks of one subband that a precinct holds, by absolute
/// column and row in the subband's code-block grid.
#[derive(Debug)]
pub(crate) struct PrecinctBand {
    pub(crate) bx0: u32,
    pub(crate) by0: u32,
    pub(crate) bx1: u32,
    pub(crate) by1: u32,
    pub(crate) inclusion: TagTree,
    pub(crate) zero_planes: TagTree,
}

/// A code-block: its area in its subband, its Tier-2 state and the
/// contributions packets have given it.
#[derive(Debug, Default)]
pub(crate) struct CodeBlock {
    pub(crate) rect: Rect,
    pub(crate) included: bool,
    pub(crate) lblock: u8,
    pub(crate) zero_planes: u8,
    /// Coding passes its packet headers have given it.
    pub(crate) signalled: u32,
    /// Whether a contribution was missing, so that no later one counts.
    pub(crate) closed: bool,
    /// Coding passes whose data is present.
    pub(crate) passes: u32,
    pub(crate) segments: Vec<Segment>,
}

/// A codeword segment: coding passes and the byte ranges of the data
/// holding them, in order.
#[derive(Debug, Default)]
pub(crate) struct Segment {
    pub(crate) passes: u32,
    pub(crate) ranges: Vec<Range<usize>>,
}

fn ceil_div_pow2(v: u64, e: u32) -> u64 {
    if e >= 64 {
        u64::from(v != 0)
    } else {
        (v + (1u64 << e) - 1) >> e
    }
}

fn rect_at_level(r: Rect, e: u32) -> Rect {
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

impl Tile {
    /// Lays out the tile's code-blocks and precincts, refusing more of
    /// either than the limits allow.
    pub(crate) fn new(cs: &Codestream, p: &TileParams) -> Result<Self, Error> {
        let mut blocks = 0u64;
        let mut precincts = 0u64;
        let mut comps = Vec::with_capacity(p.comps.len());
        for (c, cp) in p.comps.iter().enumerate() {
            let comp = cs.siz.components[c];
            let (dx, dy) = (u32::from(comp.dx), u32::from(comp.dy));
            let rect = Rect {
                x0: p.rect.x0.div_ceil(dx),
                y0: p.rect.y0.div_ceil(dy),
                x1: p.rect.x1.div_ceil(dx),
                y1: p.rect.y1.div_ceil(dy),
            };
            let levels = cp.style.levels;
            let precision = i32::from(comp.precision);
            let mut resolutions = Vec::with_capacity(usize::from(levels) + 1);
            for r in 0..=levels {
                let rr = rect_at_level(rect, u32::from(levels - r));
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
                let mut bands = Vec::with_capacity(orients.len());
                for (b, &orient) in orients.iter().enumerate() {
                    let nb = if r == 0 { levels } else { levels - r + 1 };
                    let band = band_rect(rect, nb.into(), orient);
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
                    bands.push(Band {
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
                        blocks: Vec::new(),
                    });
                }
                resolutions.push(Res {
                    rect: rr,
                    ppx,
                    ppy,
                    pw,
                    ph,
                    bands,
                    precincts: Vec::new(),
                });
            }
            comps.push(TileComp {
                levels,
                dx,
                dy,
                resolutions,
            });
        }
        // Allocate only once every count has passed its limit.
        for comp in &mut comps {
            for (r, res) in comp.resolutions.iter_mut().enumerate() {
                for band in &mut res.bands {
                    band.blocks.reserve_exact((band.bw * band.bh) as usize);
                    for j in 0..band.bh {
                        for i in 0..band.bw {
                            let (bx, by) = (band.bx0 + i, band.by0 + j);
                            let cell = Rect {
                                x0: (bx << band.xcb).max(band.rect.x0),
                                y0: (by << band.ycb).max(band.rect.y0),
                                x1: ((u64::from(bx) + 1) << band.xcb).min(band.rect.x1.into())
                                    as u32,
                                y1: ((u64::from(by) + 1) << band.ycb).min(band.rect.y1.into())
                                    as u32,
                            };
                            band.blocks.push(CodeBlock {
                                rect: cell,
                                lblock: 3,
                                ..CodeBlock::default()
                            });
                        }
                    }
                }
                res.precincts = (0..res.ph)
                    .flat_map(|j| (0..res.pw).map(move |i| (i, j)))
                    .map(|(i, j)| precinct(res, r, i, j))
                    .collect();
            }
        }
        Ok(Self { comps })
    }
}

fn precinct(res: &Res, r: usize, i: u32, j: u32) -> Precinct {
    let cell_x0 = (u64::from(res.rect.x0 >> res.ppx) + u64::from(i)) << res.ppx;
    let cell_y0 = (u64::from(res.rect.y0 >> res.ppy) + u64::from(j)) << res.ppy;
    let (shift, cw, ch) = if r == 0 {
        (0, 1u64 << res.ppx, 1u64 << res.ppy)
    } else {
        (1, 1u64 << (res.ppx - 1), 1u64 << (res.ppy - 1))
    };
    let bands = res
        .bands
        .iter()
        .map(|band| {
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
            PrecinctBand {
                bx0,
                by0,
                bx1,
                by1,
                inclusion: TagTree::new(bx1 - bx0, by1 - by0),
                zero_planes: TagTree::new(bx1 - bx0, by1 - by0),
            }
        })
        .collect();
    Precinct { bands, complete: 0 }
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
