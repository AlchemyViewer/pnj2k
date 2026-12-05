//! Resolves tile-component parameters using the precedence in T.800 A.6.1.
//!
//! COC, QCC and RGN entries are stored only for the components named in the
//! headers, so storage grows with header bytes. Each tile has a default
//! parameter set and a list of component overrides. When a tile's headers
//! set neither COD nor QCD, components they do not name use the main
//! header's parameters. Quantisation data is shared instead of copied.

use std::cell::OnceCell;
use std::ops::Index;
use std::sync::{Arc, LazyLock};

use super::segments::{Cod, CodingStyle, Poc, Quant};
use crate::tile::{CompParams, TileParams};

/// Coding parameters as a main header, or a tile's first tile-part header,
/// gives them (or, where the tile's tile-parts are read in the order of
/// their indices, its header of index 0). The per-component lists hold the
/// components a COC, QCC or RGN names, sorted by component once
/// [`finish`](Self::finish) has run, and are empty where no segment names
/// one; a POC's progressions come from every tile-part header of a tile.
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
    /// segments that name the same one, as the later of two COD or QCD
    /// segments is kept. T.800 A.6.2, A.6.3 and A.6.5 allow a header one of
    /// each per component, and a parse warns of a second
    /// ([`Warning::DuplicateSegment`](crate::Warning::DuplicateSegment)).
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

/// `list` shared, the empty list of a header without POC among every
/// other's: made once, not for every parse.
fn pocs(list: &[Poc]) -> Arc<[Poc]> {
    static NONE: LazyLock<Arc<[Poc]>> = LazyLock::new(|| Arc::from([]));
    if list.is_empty() {
        Arc::clone(&NONE)
    } else {
        Arc::from(list)
    }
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

/// The bytes an `Arc` of `T` holds beside `T`'s own: its counts.
const ARC_COUNTS: usize = 2 * size_of::<usize>();

/// The bytes a shared quantisation holds.
fn quant_bytes(q: &Quant) -> u64 {
    (ARC_COUNTS + size_of::<Quant>() + q.steps.capacity() * size_of::<(u8, u16)>()) as u64
}

impl CompList {
    /// The bytes a copy of the list keeps: the parameters of the components
    /// it names, which it holds of its own, and what it shares with the
    /// codestream and keeps once that is gone, each once: the main
    /// header's list that a tile's refers to, and the quantisations, of
    /// which those the components alike take are one.
    pub(crate) fn kept_bytes(&self) -> u64 {
        let own = (self.named.len() * size_of::<(u16, CompParams)>()) as u64;
        let rest = &self.rest().quant;
        let mut last = rest;
        let mut quants = 0u64;
        for (_, p) in &self.named {
            if !Arc::ptr_eq(&p.quant, rest) && !Arc::ptr_eq(&p.quant, last) {
                quants = quants.saturating_add(quant_bytes(&p.quant));
            }
            last = &p.quant;
        }
        let others = match &self.others {
            Others::Same(p) => quant_bytes(&p.quant),
            Others::Main(main) => (ARC_COUNTS + size_of::<CompList>()) as u64 + main.kept_bytes(),
        };
        own.saturating_add(quants).saturating_add(others)
    }

    /// The parameters of the components it does not name: its own, or
    /// those the main header's list gives them.
    fn rest(&self) -> &CompParams {
        match &self.others {
            Others::Same(p) => p,
            Others::Main(main) => main.rest(),
        }
    }

    /// A copy of the list, unless the system refuses the room for the
    /// parameters of the components it names. The rest are shared.
    pub(crate) fn try_clone(&self) -> Result<Self, std::collections::TryReserveError> {
        let mut named = Vec::new();
        named.try_reserve_exact(self.named.len())?;
        named.extend(self.named.iter().cloned());
        Ok(Self {
            len: self.len,
            named,
            others: self.others.clone(),
            min_levels: self.min_levels,
        })
    }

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

    /// The components the list names, in order, with their parameters.
    pub(crate) fn named(&self) -> &[(u16, CompParams)] {
        &self.named
    }

    /// What the components the list does not name take: parameters of its
    /// own (`Ok`), or those the main header's list, given (`Err`), has for
    /// each.
    pub(crate) fn others(&self) -> Result<&CompParams, &CompList> {
        match &self.others {
            Others::Same(p) => Ok(p),
            Others::Main(main) => Err(main),
        }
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

    /// Inlined, with the list that names no component taken first: every
    /// component of most images shares its parameters, and a decode looks
    /// them up for every subband it lays out and every code-block a packet
    /// header includes.
    #[inline]
    fn index(&self, index: usize) -> &CompParams {
        let c = index;
        assert!(
            c < self.len,
            "component {c} of a tile of {} components",
            self.len
        );
        if let (true, Others::Same(p)) = (self.named.is_empty(), &self.others) {
            return p;
        }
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
    /// The main header's list where it names a component; where it names
    /// none, `plain` shared, once a tile's list refers to it.
    main_comps: OnceCell<Arc<CompList>>,
    /// The list of a main header that names no component, which gives
    /// every one the same parameters.
    plain: CompList,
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
        let mut r = Self {
            components,
            main,
            cod,
            qcd,
            main_comps: OnceCell::new(),
            plain: CompList {
                len: components,
                named: Vec::new(),
                others: Others::Same(rest.clone()),
                min_levels: rest.style.levels,
            },
            main_pocs: pocs(&main.poc),
            main_levels: levels,
            main_qcc_rgn: union(&[&keys(&main.qcc), &rgn]),
            main_coc_rgn: union(&[&keys(&main.coc), &rgn]),
            main_rgn: rgn,
        };
        let named = union(&[&keys(&main.coc), &keys(&main.qcc), &keys(&main.rgn)]);
        if !named.is_empty() {
            let comps = r.list(&named, None, Others::Same(rest));
            for (_, p) in &comps.named {
                r.main_levels[usize::from(cod.style.levels)] -= 1;
                r.main_levels[usize::from(p.style.levels)] += 1;
            }
            r.main_comps = OnceCell::from(Arc::new(comps));
        }
        r
    }

    /// The main header's list.
    fn main_list(&self) -> &CompList {
        self.main_comps.get().map_or(&self.plain, |list| list)
    }

    /// The main header's list, shared.
    fn shared(&self) -> Arc<CompList> {
        Arc::clone(self.main_comps.get_or_init(|| Arc::new(self.plain.clone())))
    }

    /// The parameters of a tile whose tile-part headers change none: the
    /// main header's list itself where it names no component, and so
    /// gives every one the same.
    pub(crate) fn main_params(&self) -> TileParams {
        let comps = if self.main_list().named.is_empty() {
            self.plain.clone()
        } else {
            CompList {
                len: self.components,
                named: Vec::new(),
                others: Others::Main(self.shared()),
                min_levels: self.main_list().min_levels,
            }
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
            None => self.list(&own, Some(tile), Others::Main(self.shared())),
            Some(main) => {
                let rest = self.rest(Some(tile));
                self.list(&union(&[main, &own]), Some(tile), Others::Same(rest))
            }
        };
        let pocs = if tile.poc.is_empty() {
            Arc::clone(&self.main_pocs)
        } else {
            pocs(&tile.poc)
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

    /// Resolves component `c`'s parameters with precedence
    /// `tile COC > tile COD > main COC > main COD` (T.800 A.6.1, A.6.2).
    /// Quantisation follows the same order
    /// with QCC and QCD (A.6.4, A.6.5). ROI shift uses tile RGN over main
    /// RGN, defaulting to zero (A.6.3).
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
