//! The order of a tile's packets (T.800 B.12): the five progression
//! orders, and the volumes progression order changes (POC) mark out.

use std::ops::ControlFlow;

use crate::codestream::{Poc, Progression, Rect};
use crate::tile::Tile;

/// A packet: one layer of one precinct of one resolution of one component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Packet {
    pub(crate) layer: u16,
    pub(crate) res: u8,
    pub(crate) comp: u16,
    pub(crate) precinct: u32,
}

/// What the progression needs of a tile-component.
#[derive(Clone, Debug)]
struct Comp {
    dx: u64,
    dy: u64,
    levels: u8,
    res: Vec<Res>,
}

#[derive(Clone, Debug)]
struct Res {
    rect: Rect,
    ppx: u8,
    ppy: u8,
    pw: u32,
    ph: u32,
}

/// One progression: layers below `layers`, resolutions and components in
/// their ranges, in one order.
#[derive(Clone, Copy, Debug)]
struct Volume {
    layers: u16,
    res: (u8, u8),
    comps: (u16, u16),
    order: Progression,
}

/// Walks a tile's packets in order, each once.
pub(crate) struct Order {
    tile: Rect,
    comps: Vec<Comp>,
    volumes: Vec<Volume>,
    /// Layers already visited, per component, resolution and precinct.
    visited: Vec<Vec<Vec<u16>>>,
}

impl Order {
    pub(crate) fn new(
        tile_rect: Rect,
        tile: &Tile,
        layers: u16,
        order: Progression,
        pocs: &[Poc],
    ) -> Self {
        let comps: Vec<Comp> = tile
            .comps
            .iter()
            .map(|c| Comp {
                dx: c.dx.into(),
                dy: c.dy.into(),
                levels: c.levels,
                res: c
                    .resolutions
                    .iter()
                    .map(|r| Res {
                        rect: r.rect,
                        ppx: r.ppx,
                        ppy: r.ppy,
                        pw: r.pw,
                        ph: r.ph,
                    })
                    .collect(),
            })
            .collect();
        let max_res = comps.iter().map(|c| c.levels + 1).max().unwrap_or(0);
        let n = comps.len() as u16;
        let volumes = if pocs.is_empty() {
            vec![Volume {
                layers,
                res: (0, max_res),
                comps: (0, n),
                order,
            }]
        } else {
            pocs.iter()
                .map(|p| Volume {
                    layers: p.layer_end.min(layers),
                    res: (p.res_start, p.res_end.min(max_res)),
                    comps: (p.comp_start, p.comp_end.min(n)),
                    order: p.progression,
                })
                .collect()
        };
        let visited = comps
            .iter()
            .map(|c| {
                c.res
                    .iter()
                    .map(|r| vec![0; (r.pw * r.ph) as usize])
                    .collect()
            })
            .collect();
        Self {
            tile: tile_rect,
            comps,
            volumes,
            visited,
        }
    }

    /// Calls `f` with each packet in order, stopping where it breaks.
    pub(crate) fn visit(
        &mut self,
        mut f: impl FnMut(Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        for v in self.volumes.clone() {
            if v.res.0 >= v.res.1 || v.comps.0 >= v.comps.1 || v.layers == 0 {
                continue;
            }
            match v.order {
                Progression::Lrcp => {
                    for l in 0..v.layers {
                        for r in v.res.0..v.res.1 {
                            for c in v.comps.0..v.comps.1 {
                                self.precincts(l, r, c, &mut f)?;
                            }
                        }
                    }
                }
                Progression::Rlcp => {
                    for r in v.res.0..v.res.1 {
                        for l in 0..v.layers {
                            for c in v.comps.0..v.comps.1 {
                                self.precincts(l, r, c, &mut f)?;
                            }
                        }
                    }
                }
                Progression::Rpcl => {
                    for r in v.res.0..v.res.1 {
                        let steps = self.steps(v.comps.0..v.comps.1, r..r + 1);
                        self.positions(&steps, |this, x, y| {
                            for c in v.comps.0..v.comps.1 {
                                this.at(x, y, c, r, v.layers, &mut f)?;
                            }
                            ControlFlow::Continue(())
                        })?;
                    }
                }
                Progression::Pcrl => {
                    let steps = self.steps(v.comps.0..v.comps.1, v.res.0..v.res.1);
                    self.positions(&steps, |this, x, y| {
                        for c in v.comps.0..v.comps.1 {
                            for r in v.res.0..v.res.1 {
                                this.at(x, y, c, r, v.layers, &mut f)?;
                            }
                        }
                        ControlFlow::Continue(())
                    })?;
                }
                Progression::Cprl => {
                    for c in v.comps.0..v.comps.1 {
                        let steps = self.steps(c..c + 1, v.res.0..v.res.1);
                        self.positions(&steps, |this, x, y| {
                            for r in v.res.0..v.res.1 {
                                this.at(x, y, c, r, v.layers, &mut f)?;
                            }
                            ControlFlow::Continue(())
                        })?;
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn emit(
        &mut self,
        p: Packet,
        f: &mut impl FnMut(Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let seen = &mut self.visited[usize::from(p.comp)][usize::from(p.res)][p.precinct as usize];
        if *seen != p.layer {
            return ControlFlow::Continue(());
        }
        *seen += 1;
        f(p)
    }

    /// Every precinct of a resolution, in raster order, at one layer.
    fn precincts(
        &mut self,
        layer: u16,
        res: u8,
        comp: u16,
        f: &mut impl FnMut(Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let Some(r) = self.comps[usize::from(comp)].res.get(usize::from(res)) else {
            return ControlFlow::Continue(());
        };
        for precinct in 0..r.pw * r.ph {
            self.emit(
                Packet {
                    layer,
                    res,
                    comp,
                    precinct,
                },
                f,
            )?;
        }
        ControlFlow::Continue(())
    }

    /// The reference grid strides at which precincts of these components
    /// and resolutions start: a position can begin a precinct only on a
    /// multiple of one of them, or on the tile's edge.
    fn steps(&self, comps: std::ops::Range<u16>, res: std::ops::Range<u8>) -> Vec<(u64, u64)> {
        let mut steps = Vec::new();
        for c in comps {
            let comp = &self.comps[usize::from(c)];
            for r in res.clone() {
                // An empty resolution has no precincts to start, and its
                // strides would only make the walk visit positions in vain.
                let Some(rr) = comp
                    .res
                    .get(usize::from(r))
                    .filter(|rr| rr.pw > 0 && rr.ph > 0)
                else {
                    continue;
                };
                let level = u32::from(comp.levels - r);
                let sx = shl(comp.dx, u32::from(rr.ppx) + level);
                let sy = shl(comp.dy, u32::from(rr.ppy) + level);
                steps.push((sx, sy));
            }
        }
        steps
    }

    /// Calls `f` at each position of the tile where a precinct may start,
    /// rows outermost, as B.12.1.3 to B.12.1.5 walk the reference grid.
    fn positions(
        &mut self,
        steps: &[(u64, u64)],
        mut f: impl FnMut(&mut Self, u64, u64) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        if steps.is_empty() {
            return ControlFlow::Continue(());
        }
        let (x0, y0) = (u64::from(self.tile.x0), u64::from(self.tile.y0));
        let (x1, y1) = (u64::from(self.tile.x1), u64::from(self.tile.y1));
        let next = |v: u64, pick: fn(&(u64, u64)) -> u64| {
            steps
                .iter()
                .map(|s| {
                    let s = pick(s);
                    (v / s + 1).saturating_mul(s)
                })
                .min()
                .unwrap_or(u64::MAX)
        };
        let mut y = y0;
        while y < y1 {
            let mut x = x0;
            while x < x1 {
                f(self, x, y)?;
                x = next(x, |s| s.0);
            }
            y = next(y, |s| s.1);
        }
        ControlFlow::Continue(())
    }

    /// The packets of the precinct of component `c` and resolution `r` that
    /// starts at `(x, y)` on the reference grid, if one does.
    fn at(
        &mut self,
        x: u64,
        y: u64,
        c: u16,
        r: u8,
        layers: u16,
        f: &mut impl FnMut(Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let comp = &self.comps[usize::from(c)];
        let Some(rr) = comp.res.get(usize::from(r)) else {
            return ControlFlow::Continue(());
        };
        if rr.pw == 0 || rr.ph == 0 || rr.rect.is_empty() {
            return ControlFlow::Continue(());
        }
        let level = u32::from(comp.levels - r);
        let (tx0, ty0) = (u64::from(self.tile.x0), u64::from(self.tile.y0));
        let (trx0, try0) = (u64::from(rr.rect.x0), u64::from(rr.rect.y0));
        let starts = |v: u64, t0: u64, tr0: u64, d: u64, pp: u8| {
            let rp = u32::from(pp) + level;
            v.is_multiple_of(shl(d, rp)) || (v == t0 && !shl(tr0, level).is_multiple_of(shl(1, rp)))
        };
        if !starts(y, ty0, try0, comp.dy, rr.ppy) || !starts(x, tx0, trx0, comp.dx, rr.ppx) {
            return ControlFlow::Continue(());
        }
        let px = (x.div_ceil(shl(comp.dx, level)) >> rr.ppx) - (trx0 >> rr.ppx);
        let py = (y.div_ceil(shl(comp.dy, level)) >> rr.ppy) - (try0 >> rr.ppy);
        if px >= u64::from(rr.pw) || py >= u64::from(rr.ph) {
            return ControlFlow::Continue(());
        }
        let precinct = (py * u64::from(rr.pw) + px) as u32;
        for layer in 0..layers {
            self.emit(
                Packet {
                    layer,
                    res: r,
                    comp: c,
                    precinct,
                },
                f,
            )?;
        }
        ControlFlow::Continue(())
    }
}

/// `v << s`, saturating rather than wrapping.
fn shl(v: u64, s: u32) -> u64 {
    if v == 0 {
        0
    } else if s >= 64 || v.leading_zeros() < s {
        u64::MAX
    } else {
        v << s
    }
}
