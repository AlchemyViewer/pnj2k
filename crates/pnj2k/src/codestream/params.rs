//! Coding parameters as headers give them, and as each tile-component
//! takes them under the precedence of T.800 A.6.1.
//!
//! A header names the components its COC, QCC and RGN segments set, and
//! no others, so what a parse holds for them grows with the headers'
//! bytes. A tile's parameters are kept as one set that most of its
//! components take and the components that differ from it, never one entry
//! per component: a tile whose headers set neither COD nor QCD defers to
//! the main header's parameters for every component it does not name, and
//! the parameters share their quantisation rather than copying it.

use std::ops::Index;
use std::sync::Arc;

use super::segments::{Cod, CodingStyle, Poc, Quant};
use crate::tile::{CompParams, TileParams};

/// Coding parameters as a main header, or a tile's first tile-part header,
/// gives them. The per-component lists hold the components a COC, QCC or
/// RGN names, sorted by component once [`finish`](Self::finish) has run,
/// and are empty where no segment names one; a POC's progressions come from
/// every tile-part header of a tile.
#[derive(Clone, Debug, Default)]
pub(crate) struct CodingParams {
    pub(crate) cod: Option<Cod>,
    pub(crate) coc: Vec<(u16, CodingStyle)>,
    pub(crate) qcd: Option<Arc<Quant>>,
    pub(crate) qcc: Vec<(u16, Arc<Quant>)>,
    pub(crate) rgn: Vec<(u16, u8)>,
    pub(crate) poc: Vec<Poc>,
}

impl CodingParams {
    /// Whether these parameters change anything.
    pub(crate) fn any(&self) -> bool {
        self.cod.is_some()
            || self.qcd.is_some()
            || !self.coc.is_empty()
            || !self.qcc.is_empty()
            || !self.rgn.is_empty()
            || !self.poc.is_empty()
    }

    /// Sorts the per-component lists by component, keeping the later of two
    /// segments that name the same one.
    pub(crate) fn finish(&mut self) {
        last_per_component(&mut self.coc);
        last_per_component(&mut self.qcc);
        last_per_component(&mut self.rgn);
    }
}

fn last_per_component<T>(list: &mut Vec<(u16, T)>) {
    // Reversed, a stable sort puts the later of two entries first, and
    // dedup keeps the first.
    list.reverse();
    list.sort_by_key(|e| e.0);
    list.dedup_by_key(|e| e.0);
    list.shrink_to_fit();
}

/// Component `c`'s entry of a sorted per-component list.
fn find<T>(list: &[(u16, T)], c: u16) -> Option<&T> {
    list.binary_search_by_key(&c, |e| e.0)
        .ok()
        .map(|i| &list[i].1)
}

/// The components that appear in any of `lists`, sorted, each once.
fn union(lists: &[&[u16]]) -> Vec<u16> {
    let mut all: Vec<u16> = lists.iter().flat_map(|l| l.iter().copied()).collect();
    all.sort_unstable();
    all.dedup();
    all
}

fn keys<T>(list: &[(u16, T)]) -> Vec<u16> {
    list.iter().map(|e| e.0).collect()
}

/// A tile's coding parameters per component: one set most components take,
/// and those of the components that differ from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompList {
    len: usize,
    /// The components whose parameters differ from `others`', by component.
    named: Vec<(u16, CompParams)>,
    others: Others,
    min_levels: u8,
}

/// What the components a [`CompList`] does not name take.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Others {
    /// These parameters.
    Same(CompParams),
    /// The main header's: those of a tile whose headers set neither COD nor
    /// QCD.
    Main(Arc<CompList>),
}

impl CompList {
    /// The number of components.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Each component's parameters, in order.
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &CompParams> + '_ {
        (0..self.len).map(|c| &self[c])
    }

    /// The fewest decomposition levels any component has.
    pub(crate) fn min_levels(&self) -> u8 {
        self.min_levels
    }

    /// The list of every component's parameters in turn, as an encoder
    /// lays its tiles out: the first component's taken by the rest that
    /// share them.
    pub(crate) fn from_params(params: Vec<CompParams>) -> Self {
        let len = params.len();
        let min_levels = params.iter().map(|p| p.style.levels).min().unwrap_or(0);
        let mut params = params.into_iter();
        let first = params.next().expect("an image has a component");
        let named = params
            .enumerate()
            .filter(|(_, p)| *p != first)
            .map(|(i, p)| (i as u16 + 1, p))
            .collect();
        Self {
            len,
            named,
            others: Others::Same(first),
            min_levels,
        }
    }
}

impl Index<usize> for CompList {
    type Output = CompParams;

    fn index(&self, c: usize) -> &CompParams {
        assert!(
            c < self.len,
            "component {c} of a tile of {} components",
            self.len
        );
        let found = self.named.binary_search_by_key(&c, |e| usize::from(e.0));
        match (found, &self.others) {
            (Ok(i), _) => &self.named[i].1,
            (Err(_), Others::Same(p)) => p,
            (Err(_), Others::Main(main)) => &main[c],
        }
    }
}

/// Works out the tiles' coding parameters against the main header's.
pub(crate) struct Resolver<'a> {
    components: usize,
    main: &'a CodingParams,
    cod: &'a Cod,
    qcd: &'a Arc<Quant>,
    main_comps: Arc<CompList>,
    main_pocs: Arc<[Poc]>,
    /// How many of the main header's components have each number of
    /// decomposition levels.
    main_levels: [u32; 33],
    /// The components the main header's QCC or RGN segments name, which a
    /// tile that sets COD but not QCD names again.
    main_qcc_rgn: Vec<u16>,
    /// Those its COC or RGN segments name, for a tile that sets QCD but not
    /// COD.
    main_coc_rgn: Vec<u16>,
    /// Those its RGN segments name, for a tile that sets both.
    main_rgn: Vec<u16>,
}

impl<'a> Resolver<'a> {
    /// A resolver for an image of `components` components whose main
    /// header, [`finish`](CodingParams::finish)ed, gives `main`, with the
    /// COD and QCD every main header holds.
    pub(crate) fn new(
        components: usize,
        main: &'a CodingParams,
        cod: &'a Cod,
        qcd: &'a Arc<Quant>,
    ) -> Self {
        let rgn = keys(&main.rgn);
        let rest = CompParams {
            style: cod.style,
            quant: Arc::clone(qcd),
            roi_shift: 0,
        };
        let mut levels = [0; 33];
        levels[usize::from(rest.style.levels)] = components as u32;
        // As though the main header named no component, until its list is
        // made.
        let mut r = Self {
            components,
            main,
            cod,
            qcd,
            main_comps: Arc::new(CompList {
                len: components,
                named: Vec::new(),
                others: Others::Same(rest.clone()),
                min_levels: rest.style.levels,
            }),
            main_pocs: Arc::from(main.poc.as_slice()),
            main_levels: levels,
            main_qcc_rgn: union(&[&keys(&main.qcc), &rgn]),
            main_coc_rgn: union(&[&keys(&main.coc), &rgn]),
            main_rgn: rgn,
        };
        let named = union(&[&keys(&main.coc), &keys(&main.qcc), &keys(&main.rgn)]);
        let comps = r.list(&named, None, Others::Same(rest));
        for (_, p) in &comps.named {
            r.main_levels[usize::from(cod.style.levels)] -= 1;
            r.main_levels[usize::from(p.style.levels)] += 1;
        }
        r.main_comps = Arc::new(comps);
        r
    }

    /// The parameters of a tile whose tile-part headers change none.
    pub(crate) fn main_params(&self) -> TileParams {
        let comps = CompList {
            len: self.components,
            named: Vec::new(),
            others: Others::Main(Arc::clone(&self.main_comps)),
            min_levels: self.main_comps.min_levels,
        };
        self.params(None, comps, Arc::clone(&self.main_pocs))
    }

    /// At most how many components' parameters [`tile_params`] holds for
    /// a tile whose headers, [`finish`](CodingParams::finish)ed, give
    /// `tile`: those its headers name, and those the main header names
    /// that its COD or QCD does not override.
    ///
    /// [`tile_params`]: Self::tile_params
    pub(crate) fn cost(&self, tile: &CodingParams) -> usize {
        let main = match (tile.cod.is_some(), tile.qcd.is_some()) {
            (false, false) => 0,
            (true, false) => self.main_qcc_rgn.len(),
            (false, true) => self.main_coc_rgn.len(),
            (true, true) => self.main_rgn.len(),
        };
        main + tile.coc.len() + tile.qcc.len() + tile.rgn.len()
    }

    /// The parameters of a tile whose headers, [`finish`](CodingParams::finish)ed,
    /// give `tile`.
    pub(crate) fn tile_params(&self, tile: &CodingParams) -> TileParams {
        let own = union(&[&keys(&tile.coc), &keys(&tile.qcc), &keys(&tile.rgn)]);
        let main = match (tile.cod.is_some(), tile.qcd.is_some()) {
            (false, false) => None,
            (true, false) => Some(&self.main_qcc_rgn),
            (false, true) => Some(&self.main_coc_rgn),
            (true, true) => Some(&self.main_rgn),
        };
        let comps = match main {
            None => self.list(&own, Some(tile), Others::Main(Arc::clone(&self.main_comps))),
            Some(main) => {
                let rest = self.rest(Some(tile));
                self.list(&union(&[main, &own]), Some(tile), Others::Same(rest))
            }
        };
        let pocs = if tile.poc.is_empty() {
            Arc::clone(&self.main_pocs)
        } else {
            Arc::from(tile.poc.as_slice())
        };
        self.params(Some(tile), comps, pocs)
    }

    fn params(&self, tile: Option<&CodingParams>, comps: CompList, pocs: Arc<[Poc]>) -> TileParams {
        let cod = tile.and_then(|t| t.cod.as_ref()).unwrap_or(self.cod);
        TileParams {
            progression: cod.progression,
            layers: cod.layers,
            mct: cod.mct,
            sop: cod.sop,
            eph: cod.eph,
            pocs,
            comps,
        }
    }

    /// The parameters of a component no header names.
    fn rest(&self, tile: Option<&CodingParams>) -> CompParams {
        let style = tile.and_then(|t| t.cod.as_ref()).unwrap_or(self.cod).style;
        let quant = tile.and_then(|t| t.qcd.as_ref()).unwrap_or(self.qcd);
        CompParams {
            style,
            quant: Arc::clone(quant),
            roi_shift: 0,
        }
    }

    /// Component `c`'s parameters: the tile's COC over its COD over the
    /// main header's COC over its COD, and the same for QCC, QCD and RGN.
    fn component(&self, c: u16, tile: Option<&CodingParams>) -> CompParams {
        let main = self.main;
        let tile_cod = tile.and_then(|t| t.cod.as_ref());
        let style = tile
            .and_then(|t| find(&t.coc, c))
            .or(tile_cod.map(|d| &d.style))
            .or(find(&main.coc, c))
            .unwrap_or(&self.cod.style);
        let quant = tile
            .and_then(|t| find(&t.qcc, c).or(t.qcd.as_ref()))
            .or(find(&main.qcc, c))
            .unwrap_or(self.qcd);
        let roi = tile
            .and_then(|t| find(&t.rgn, c))
            .or(find(&main.rgn, c))
            .copied()
            .unwrap_or(0);
        CompParams {
            style: *style,
            quant: Arc::clone(quant),
            roi_shift: roi,
        }
    }

    /// The list of `names`' parameters that differ from what `others` gives.
    fn list(&self, names: &[u16], tile: Option<&CodingParams>, others: Others) -> CompList {
        let mut named: Vec<(u16, CompParams)> = names
            .iter()
            .map(|&c| (c, self.component(c, tile)))
            .filter(|(c, p)| match &others {
                Others::Same(rest) => p != rest,
                Others::Main(main) => p != &main[usize::from(*c)],
            })
            .collect();
        named.shrink_to_fit();
        let mut list = CompList {
            len: self.components,
            named,
            others,
            min_levels: 0,
        };
        list.min_levels = self.min_levels(&list);
        list
    }

    fn min_levels(&self, list: &CompList) -> u8 {
        let named = list.named.iter().map(|(_, p)| p.style.levels).min();
        let others = match &list.others {
            Others::Same(p) => (list.named.len() < list.len).then_some(p.style.levels),
            // The main header's count of each level, less the components
            // the list names.
            Others::Main(main) => {
                let mut levels = self.main_levels;
                for &(c, _) in &list.named {
                    levels[usize::from(main[usize::from(c)].style.levels)] -= 1;
                }
                levels.iter().position(|&n| n > 0).map(|l| l as u8)
            }
        };
        named.into_iter().chain(others).min().unwrap_or(0)
    }
}
