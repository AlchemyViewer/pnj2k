//! Transcoding a Part 1 codestream to HTJ2K without decoding to pixels:
//! each code-block's passes are decoded to quantised magnitudes and coded
//! again with the HT block coder ([`block`]), its packets written again
//! ([`packets`]), and the marker segments that say how blocks are coded
//! changed ([`markers`]). See [`crate::transcode`].

mod block;
mod markers;
mod packets;
#[cfg(test)]
mod tests;

use crate::codestream::{Codestream, block_style};
use crate::encoder::ht::Coder;
use crate::error::Warnings;
use crate::tier1;
use crate::tier2::{self, Keep};
use crate::tile::Tile;
use crate::{Error, Mode, Warning};

/// Which quality layers a transcode writes, and how a code-block's passes
/// lie over them.
///
/// Each decodes at full quality to the samples the input decodes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Layers {
    /// One layer: each code-block's passes in its precinct's first packet,
    /// as one HT set.
    ///
    /// The fewest packets, and a codestream in the order of its
    /// resolutions where the input's progression puts layers first, so
    /// that a prefix holds the lowest resolutions whole.
    #[default]
    One,
    /// The input's layers and packets, one HT set to a code-block, at its
    /// last cleanup pass: the transcoding of T.814 8.8, named in a CPF
    /// marker segment.
    ///
    /// A layer before a block's last cleanup pass gives the block's place
    /// in its packets and nothing more. The bit-planes above a block's HT
    /// set are its zero bit-planes, but for the placeholder passes that
    /// keep it in the packets that held it, as T.803's HTJ2K codestreams
    /// have them.
    Kept,
    /// The input's layers and packets, each layer decoding to what the
    /// input's does: a layer that takes a code-block past the HT set it
    /// has sends another, whole (T.814 Annex B). Named in a CPF marker
    /// segment.
    ///
    /// Each set codes the block over again, so a codestream of many layers
    /// takes several times the bytes. Some decoders read one HT set of a
    /// code-block only.
    Exact,
}

/// What a [`Transcoder`] writes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TranscodeParams {
    layers: Layers,
    magnitude_bound: Option<u8>,
}

impl TranscodeParams {
    /// One layer, and no bound on the HT magnitudes but the codestream's.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Which layers to write.
    #[must_use]
    pub fn layers(mut self, layers: Layers) -> Self {
        self.layers = layers;
        self
    }

    /// Holds the HT cleanup magnitudes to the MAGB set of parameter `b`
    /// (T.814 8.7.3), as a decoder that claims a bound of `b` reads them,
    /// dropping as few of each code-block's last passes as that takes
    /// (T.814 8.8); `None` drops none.
    ///
    /// A cleanup pass is held to the bit-planes from its subband's Mb down
    /// to it, as T.803's HTJ2K codestreams count them: `b` of them in a
    /// subband of the reversible wavelet, and `b` and the subband's
    /// decomposition level of the irreversible, 31 at most where `b` is.
    /// `b` lies from 8 to 74; between the values Ccap15 can say (8 to 27,
    /// then 31 to 71 in fours, and 74), it is taken down to the one below.
    #[must_use]
    pub fn magnitude_bound(mut self, b: Option<u8>) -> Self {
        self.magnitude_bound = b;
        self
    }
}

/// What a transcode did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TranscodeReport {
    /// The quality layers the input held whole: as many as it has, unless
    /// it is a prefix.
    pub layers_held: u16,
    /// The quality layers written.
    pub layers: u16,
    /// The code-blocks that held a coding pass.
    pub code_blocks: u64,
    /// The coding passes dropped to keep to the magnitude bound.
    pub passes_dropped: u64,
    /// The code-blocks that lost a pass to the magnitude bound.
    pub code_blocks_dropping: u64,
    /// The HT sets written beyond one a code-block.
    pub extra_ht_sets: u64,
    /// The MAGB parameter B that CAP gives (T.814 8.7.3): the least that
    /// holds every HT cleanup pass written.
    pub magnitude_bound: u8,
}

/// The values of B that Ccap15's low five bits can give (T.814 A.3.7).
const MAGNITUDE_BOUNDS: [u8; 32] = {
    let mut b = [0; 32];
    let mut p = 0;
    while p < 32 {
        b[p] = match p {
            0..=19 => p as u8 + 8,
            20..=30 => 4 * (p as u8 - 19) + 27,
            _ => 74,
        };
        p += 1;
    }
    b
};

/// A transcoder from Part 1 codestreams to HTJ2K ones, keeping its working
/// memory from one to the next.
#[derive(Debug)]
pub struct Transcoder {
    params: TranscodeParams,
    t1: tier1::Decoder,
    coder: Coder,
    tile: Tile,
    t2: tier2::Scratch,
    block: block::Scratch,
    coded: block::Coded,
    trees: packets::Trees,
    parts: Vec<markers::PartOut>,
}

impl Transcoder {
    /// A transcoder that writes what `params` says.
    #[must_use]
    pub fn new(params: TranscodeParams) -> Self {
        let level = fearless_simd::Level::new();
        Self {
            params,
            t1: tier1::Decoder::new(level),
            coder: Coder::at(Some(level)),
            tile: Tile::default(),
            t2: tier2::Scratch::default(),
            block: block::Scratch::default(),
            coded: block::Coded::default(),
            trees: packets::Trees::default(),
            parts: Vec::new(),
        }
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, to an
    /// HTJ2K one.
    ///
    /// # Errors
    ///
    /// As [`transcode_into`](Self::transcode_into).
    pub fn transcode(&mut self, cs: &Codestream, data: &[u8]) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        self.transcode_into(cs, data, &mut out)?;
        Ok(out)
    }

    /// Transcodes the Part 1 codestream `cs`, parsed from `data`, onto the
    /// end of `out`, and says what it did.
    ///
    /// A prefix of a codestream gives the layers it holds whole.
    ///
    /// # Errors
    ///
    /// - [`Error::DataMismatch`] where `data` is not what `cs` was parsed
    ///   from.
    /// - [`Error::Unsupported`] for a JP2 file, an HTJ2K codestream, one
    ///   with a CAP marker segment, a region-of-interest shift past T.814
    ///   A.5's 37, a code-block of more bit-planes than the decoder holds,
    ///   and a PLM marker segment the transcoded packets' lengths outgrow.
    /// - [`Error::Strict`] for anything a lenient decode would work around:
    ///   a transcode copies only what it can read whole.
    /// - [`Error::Truncated`] for a prefix that holds no layer whole.
    /// - [`Error::InvalidParameter`] for a magnitude bound outside 8 to 74.
    /// - [`Error::LimitExceeded`] and [`Error::OutOfMemory`] as a decode
    ///   gives them.
    pub fn transcode_into(
        &mut self,
        cs: &Codestream,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<TranscodeReport, Error> {
        cs.check_data(data)?;
        if cs.jp2_header().is_some() {
            return Err(Error::Unsupported("a JP2 file: transcode its codestream"));
        }
        // A prefix is truncated, and a tile-part it cuts runs past it;
        // anything else a parse worked around is refused.
        let cut = |w: &Warning| {
            matches!(w, Warning::Truncated)
                || cs.truncated && matches!(w, Warning::LengthPastEnd { .. })
        };
        if let Some(w) = cs.warnings().iter().find(|w| !cut(w)) {
            return Err(Error::Strict(w.clone()));
        }
        let bound = match self.params.magnitude_bound {
            None => None,
            Some(b @ 8..=74) => Some(
                MAGNITUDE_BOUNDS
                    .iter()
                    .copied()
                    .filter(|&v| v <= b)
                    .max()
                    .unwrap_or(8),
            ),
            Some(b) => {
                return Err(Error::InvalidParameter(format!(
                    "a magnitude bound of {b}: T.814 A.3.7 gives 8 to 74"
                )));
            }
        };
        let scan = markers::scan(data)?;
        if markers::has_cap(&scan) {
            return Err(Error::Unsupported(
                "a CAP marker segment: capabilities of other parts",
            ));
        }
        let held = if cs.truncated {
            match cs.reach(data)?.layers(0) {
                Some(n) if n > 0 => n,
                _ => return Err(Error::Truncated),
            }
        } else {
            u16::MAX
        };
        let layers = self.params.layers;
        let packed = markers::packed(&scan);

        // Each tile-part of the output: every one whose header the data
        // holds, in its order.
        self.parts.clear();
        self.parts
            .extend((0..scan.parts.len()).map(|part| markers::PartOut {
                part,
                ..markers::PartOut::default()
            }));
        let mut report = TranscodeReport {
            layers_held: if held == u16::MAX {
                cs.main_params.layers
            } else {
                held
            },
            layers: match layers {
                Layers::One => 1,
                _ => cs.main_params.layers.min(held),
            },
            ..TranscodeReport::default()
        };
        // The widest cleanup pass of each kind of subband, by bit-planes
        // below Mb, for CAP's bound; whether any block takes two sets; and
        // whether any HT tile-component is irreversible.
        let mut widest: Vec<(u32, bool, u32)> = Vec::new();
        let (mut multi, mut irreversible) = (false, false);
        for t in 0..cs.siz.tiles() {
            let mine: Vec<usize> = (0..scan.parts.len())
                .filter(|&i| u32::from(scan.parts[i].tile) == t)
                .collect();
            if mine.is_empty() {
                continue;
            }
            let p = cs.tile_params(t);
            if p.comps
                .iter()
                .any(|c| c.style.block_style & block_style::HT != 0)
            {
                return Err(Error::Unsupported("an HTJ2K codestream"));
            }
            if p.comps.iter().any(|c| c.roi_shift > 37) {
                return Err(Error::Unsupported(
                    "a region-of-interest shift past 37, which HTJ2K does not allow",
                ));
            }
            irreversible |= p.comps.iter().any(|c| !c.style.reversible);
            let rect = cs.siz.tile_rect(t);
            self.tile.layout(cs, rect, p)?;
            let tile_held = p.layers.min(held);
            let resolutions: Vec<Option<u8>> =
                self.tile.comps.iter().map(|tc| Some(tc.levels)).collect();
            let styles: Vec<u8> = p.comps.iter().map(|c| c.style.block_style).collect();
            let keep = Keep {
                resolutions: &resolutions,
                layers: tile_held,
                stop: None,
            };
            let mut w = Warnings::new(Mode::Lenient);
            self.t2.record = Some(Vec::new());
            let read = tier2::read(
                cs,
                data,
                t,
                rect,
                p,
                &mut self.tile,
                &keep,
                &styles,
                &mut w,
                &mut self.t2,
                None,
            );
            let recorded = self.t2.record.take().unwrap_or_default();
            read?;
            if let Some(w) = w.into_vec().into_iter().next() {
                return Err(Error::Strict(w));
            }

            // Each code-block, transcoded.
            let out_layers = match layers {
                Layers::One => 1,
                _ => tile_held,
            };
            self.coded.clear(self.tile.blocks.len());
            let tile = &self.tile;
            for (c, tc) in tile.comps.iter().enumerate() {
                let cp = &p.comps[c];
                for r in 0..=tc.levels {
                    let res = tile.resolutions[(tc.res + u32::from(r)) as usize];
                    let level = u32::from(if r == 0 { tc.levels } else { tc.levels - r + 1 });
                    for b in 0..u32::from(res.band_count) {
                        let band = tile.bands[(res.bands + b) as usize];
                        for i in 0..band.bw * band.bh {
                            let bi = (band.blocks + i) as usize;
                            let cb = tile.blocks[bi];
                            let s = &mut self.block;
                            s.contributions.clear();
                            s.contributions
                                .extend(tile.block_contributions(&cb).copied());
                            if s.contributions.is_empty() {
                                continue;
                            }
                            s.passes.clear();
                            s.passes.resize(usize::from(out_layers), 0);
                            for ct in &s.contributions {
                                let l = match layers {
                                    Layers::One => 0,
                                    _ => usize::from(ct.layer),
                                };
                                if let Some(n) = s.passes.get_mut(l) {
                                    *n += u32::from(ct.passes);
                                }
                            }
                            for l in 1..s.passes.len() {
                                s.passes[l] += s.passes[l - 1];
                            }
                            let planes =
                                band.mb + i32::from(cp.roi_shift) - i32::from(cb.zero_planes);
                            let Ok(planes @ 1..) = u32::try_from(planes) else {
                                return Err(Error::Strict(Warning::TooManyPasses { tile: t }));
                            };
                            let blk = block::BlockIn {
                                width: cb.rect.width(),
                                height: cb.rect.height(),
                                orient: band.orient,
                                style: cp.style.block_style,
                                planes,
                                zero_planes: u32::from(cb.zero_planes),
                                reversible: cp.style.reversible,
                                tile: t,
                            };
                            let bits = bound.map(|b| {
                                block::bound_planes(u32::from(b), cp.style.reversible, level)
                            });
                            let (o, stats) = block::transcode(
                                &blk,
                                data,
                                layers,
                                bits,
                                &mut self.t1,
                                &mut self.coder,
                                s,
                                &mut self.coded,
                            )?;
                            self.coded.outs[bi] = o;
                            report.code_blocks += 1;
                            report.passes_dropped += u64::from(stats.passes_dropped);
                            report.code_blocks_dropping += u64::from(stats.passes_dropped > 0);
                            report.extra_ht_sets += u64::from(stats.sets.saturating_sub(1));
                            multi |= stats.sets > 1;
                            if stats.cleanup_planes > 0 {
                                let kind = (cp.style.reversible, level);
                                match widest.iter_mut().find(|e| (e.1, e.2) == kind) {
                                    Some(e) => e.0 = e.0.max(stats.cleanup_planes),
                                    None => widest.push((stats.cleanup_planes, kind.0, kind.1)),
                                }
                            }
                        }
                    }
                }
            }

            // The tile's packets, into the tile-parts that held them.
            let at: Vec<Option<usize>> = mine.iter().map(|&i| Some(i)).collect();
            packets::write(
                &self.tile,
                &mut self.coded,
                &mut self.trees,
                &recorded,
                out_layers,
                &at,
                &mut self.parts,
                p.sop,
                p.eph,
                packed,
            );
        }

        // CAP's Ccap15 (T.814 Table A.2): every code-block HT (bits 15
        // and 14 clear), more than one set to a block, an RGN marker
        // segment, functional marker segments in tile-part headers, the
        // irreversible wavelet under HT code-blocks, and B.
        let p = MAGNITUDE_BOUNDS
            .iter()
            .position(|&b| {
                widest.iter().all(|&(planes, rev, level)| {
                    planes <= block::bound_planes(b.into(), rev, level)
                })
            })
            .unwrap_or(31);
        report.magnitude_bound = MAGNITUDE_BOUNDS[p];
        let mut ccap15 = p as u16;
        if multi {
            ccap15 |= 1 << 13;
        }
        if markers::has_rgn(&scan) {
            ccap15 |= 1 << 12;
        }
        if markers::heterogeneous(&scan) {
            ccap15 |= 1 << 11;
        }
        if irreversible {
            ccap15 |= 1 << 5;
        }
        // CPF names the input's profile where the output is its T.814 8.8
        // transcoding, packet for packet; one layer is not.
        let cpf = match layers {
            Layers::One => None,
            _ => u16::try_from(markers::corresponding_profile(data, &scan, cs.siz.rsiz))
                .ok()
                .filter(|&n| n < u16::MAX),
        };
        let header = markers::Header {
            ccap15,
            cpf,
            one_layer: layers == Layers::One,
            held,
            wide: cs.siz.components.len() > 256,
        };
        out.try_reserve(data.len() + data.len() / 4 + 1024)
            .map_err(|_| Error::OutOfMemory)?;
        markers::write(data, &scan, &self.parts, &header, out)?;
        Ok(report)
    }
}
