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
    /// The precinct's index within its resolution.
    pub(crate) precinct: u32,
    /// The precinct's index in [`Tile::precincts`].
    pub(crate) index: u32,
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

/// Walks a tile's packets in order, each once: a packet the tile's
/// precincts record as visited is passed over, so that a walk begun again
/// carries on where the last stopped.
pub(crate) struct Order<'s> {
    tile: Rect,
    layers: u16,
    order: Progression,
    pocs: &'s [Poc],
    /// Scratch for the position-driven orders.
    steps: &'s mut Vec<(u64, u64)>,
}

impl<'s> Order<'s> {
    pub(crate) fn new(
        tile: Rect,
        layers: u16,
        order: Progression,
        pocs: &'s [Poc],
        steps: &'s mut Vec<(u64, u64)>,
    ) -> Self {
        Self {
            tile,
            layers,
            order,
            pocs,
            steps,
        }
    }

    fn volume(&self, t: &Tile, i: usize) -> Option<Volume> {
        let max_res = t.comps.iter().map(|c| c.levels + 1).max().unwrap_or(0);
        let n = t.comps.len() as u16;
        if self.pocs.is_empty() {
            return (i == 0).then_some(Volume {
                layers: self.layers,
                res: (0, max_res),
                comps: (0, n),
                order: self.order,
            });
        }
        self.pocs.get(i).map(|p| Volume {
            layers: p.layer_end.min(self.layers),
            res: (p.res_start, p.res_end.min(max_res)),
            comps: (p.comp_start, p.comp_end.min(n)),
            order: p.progression,
        })
    }

    /// Calls `f` with each packet in order, stopping where it breaks.
    pub(crate) fn visit(
        &mut self,
        t: &mut Tile,
        mut f: impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let rect = self.tile;
        let mut i = 0;
        while let Some(v) = self.volume(t, i) {
            i += 1;
            if v.res.0 >= v.res.1 || v.comps.0 >= v.comps.1 || v.layers == 0 {
                continue;
            }
            match v.order {
                Progression::Lrcp => {
                    for l in 0..v.layers {
                        for r in v.res.0..v.res.1 {
                            for c in v.comps.0..v.comps.1 {
                                precincts(t, l, r, c, &mut f)?;
                            }
                        }
                    }
                }
                Progression::Rlcp => {
                    for r in v.res.0..v.res.1 {
                        for l in 0..v.layers {
                            for c in v.comps.0..v.comps.1 {
                                precincts(t, l, r, c, &mut f)?;
                            }
                        }
                    }
                }
                Progression::Rpcl => {
                    for r in v.res.0..v.res.1 {
                        self.steps_for(t, v.comps.0..v.comps.1, r..r + 1);
                        self.positions(t, |t, x, y| {
                            for c in v.comps.0..v.comps.1 {
                                at(t, rect, x, y, c, r, v.layers, &mut f)?;
                            }
                            ControlFlow::Continue(())
                        })?;
                    }
                }
                Progression::Pcrl => {
                    self.steps_for(t, v.comps.0..v.comps.1, v.res.0..v.res.1);
                    self.positions(t, |t, x, y| {
                        for c in v.comps.0..v.comps.1 {
                            for r in v.res.0..v.res.1 {
                                at(t, rect, x, y, c, r, v.layers, &mut f)?;
                            }
                        }
                        ControlFlow::Continue(())
                    })?;
                }
                Progression::Cprl => {
                    for c in v.comps.0..v.comps.1 {
                        self.steps_for(t, c..c + 1, v.res.0..v.res.1);
                        self.positions(t, |t, x, y| {
                            for r in v.res.0..v.res.1 {
                                at(t, rect, x, y, c, r, v.layers, &mut f)?;
                            }
                            ControlFlow::Continue(())
                        })?;
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// The reference grid strides at which precincts of these components
    /// and resolutions start: a position can begin a precinct only on a
    /// multiple of one of them, or on the tile's edge.
    fn steps_for(&mut self, t: &Tile, comps: std::ops::Range<u16>, res: std::ops::Range<u8>) {
        self.steps.clear();
        for c in comps {
            let Some(comp) = t.comps.get(usize::from(c)) else {
                continue;
            };
            for r in res.clone() {
                // An empty resolution has no precincts to start, and its
                // strides would only make the walk visit positions in vain.
                if r > comp.levels {
                    continue;
                }
                let rr = &t.resolutions[comp.res as usize + usize::from(r)];
                if rr.pw == 0 || rr.ph == 0 {
                    continue;
                }
                let level = u32::from(comp.levels - r);
                let sx = shl(comp.dx.into(), u32::from(rr.ppx) + level);
                let sy = shl(comp.dy.into(), u32::from(rr.ppy) + level);
                self.steps.push((sx, sy));
            }
        }
    }

    /// Calls `f` at each position of the tile where a precinct may start,
    /// rows outermost, as B.12.1.3 to B.12.1.5 walk the reference grid.
    fn positions(
        &self,
        t: &mut Tile,
        mut f: impl FnMut(&mut Tile, u64, u64) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let steps = &self.steps[..];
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
                f(t, x, y)?;
                x = next(x, |s| s.0);
            }
            y = next(y, |s| s.1);
        }
        ControlFlow::Continue(())
    }
}

fn emit(
    t: &mut Tile,
    p: Packet,
    f: &mut impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let seen = &mut t.precincts[p.index as usize].visited;
    if *seen != p.layer {
        return ControlFlow::Continue(());
    }
    *seen += 1;
    f(t, p)
}

/// Every precinct of a resolution, in raster order, at one layer.
fn precincts(
    t: &mut Tile,
    layer: u16,
    res: u8,
    comp: u16,
    f: &mut impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let Some(tc) = t.comps.get(usize::from(comp)) else {
        return ControlFlow::Continue(());
    };
    if res > tc.levels {
        return ControlFlow::Continue(());
    }
    let r = t.resolutions[tc.res as usize + usize::from(res)];
    for precinct in 0..r.pw * r.ph {
        emit(
            t,
            Packet {
                layer,
                res,
                comp,
                precinct,
                index: r.precincts + precinct,
            },
            f,
        )?;
    }
    ControlFlow::Continue(())
}

/// The packets of the precinct of component `c` and resolution `r` that
/// starts at `(x, y)` on the reference grid, if one does.
#[allow(clippy::too_many_arguments)]
fn at(
    t: &mut Tile,
    tile: Rect,
    x: u64,
    y: u64,
    c: u16,
    r: u8,
    layers: u16,
    f: &mut impl FnMut(&mut Tile, Packet) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let Some(comp) = t.comps.get(usize::from(c)).copied() else {
        return ControlFlow::Continue(());
    };
    if r > comp.levels {
        return ControlFlow::Continue(());
    }
    let rr = t.resolutions[comp.res as usize + usize::from(r)];
    if rr.pw == 0 || rr.ph == 0 || rr.rect.is_empty() {
        return ControlFlow::Continue(());
    }
    let level = u32::from(comp.levels - r);
    let (tx0, ty0) = (u64::from(tile.x0), u64::from(tile.y0));
    let (trx0, try0) = (u64::from(rr.rect.x0), u64::from(rr.rect.y0));
    let (dx, dy) = (u64::from(comp.dx), u64::from(comp.dy));
    let starts = |v: u64, t0: u64, tr0: u64, d: u64, pp: u8| {
        let rp = u32::from(pp) + level;
        v.is_multiple_of(shl(d, rp)) || (v == t0 && !shl(tr0, level).is_multiple_of(shl(1, rp)))
    };
    if !starts(y, ty0, try0, dy, rr.ppy) || !starts(x, tx0, trx0, dx, rr.ppx) {
        return ControlFlow::Continue(());
    }
    let px = (x.div_ceil(shl(dx, level)) >> rr.ppx) - (trx0 >> rr.ppx);
    let py = (y.div_ceil(shl(dy, level)) >> rr.ppy) - (try0 >> rr.ppy);
    if px >= u64::from(rr.pw) || py >= u64::from(rr.ph) {
        return ControlFlow::Continue(());
    }
    let precinct = (py * u64::from(rr.pw) + px) as u32;
    for layer in 0..layers {
        emit(
            t,
            Packet {
                layer,
                res: r,
                comp: c,
                precinct,
                index: rr.precincts + precinct,
            },
            f,
        )?;
    }
    ControlFlow::Continue(())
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
