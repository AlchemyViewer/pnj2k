//! A transcode's packets (T.800 B.9, B.10): each the input's, its header
//! written again for what its code-blocks now hold.

use super::block::{Lists, Out};
use super::blocks::Worker;
use super::markers::PartOut;
use crate::Error;
use crate::encoder::packets::{BitWriter, TagTree, UNKNOWN};
use crate::tier2::{LOST, Packet};
use crate::tile::{Band, Tile};

/// What writing a tile's packets keeps, from tile to tile and transcode to
/// transcode, so that it takes no allocation where the tiles are alike.
#[derive(Debug, Default)]
pub(super) struct Trees {
    /// Each precinct band's inclusion and zero bit-plane trees, made at
    /// its first packet with every leaf known: the transcode knows each
    /// block's first layer and zero bit-planes before it writes a packet.
    pairs: Vec<(TagTree, TagTree)>,
    /// Whether each precinct band's trees are made for the tile.
    made: Vec<bool>,
    /// A tree of every leaf [`UNKNOWN`] for each size of the last tile's
    /// precinct bands, up to [`BLANKS`] of them: a band's trees are copied
    /// from it into what they held before. Each is used in the tile; one
    /// that is not is let go after it.
    blanks: Vec<Blank>,
    /// A packet's header and body as they are written.
    bits: BitWriter,
    body: Vec<u8>,
}

/// A tree of every leaf [`UNKNOWN`], its size, and whether the tile being
/// written has used it.
#[derive(Debug)]
struct Blank {
    size: (u32, u32),
    tree: TagTree,
    used: bool,
}

/// The most sizes of blank tree kept: a tile of precinct bands of more
/// sizes makes the trees of the rest each time.
const BLANKS: usize = 64;

impl Trees {
    /// Makes `trees[pbi]` trees over `width` by `height` leaves, every
    /// value [`UNKNOWN`].
    fn blank(&mut self, pbi: usize, width: u32, height: u32) {
        let (inclusion, zero_planes) = &mut self.pairs[pbi];
        let size = (width, height);
        let found = match self.blanks.iter().position(|b| b.size == size) {
            Some(i) => Some(i),
            None if self.blanks.len() < BLANKS => {
                self.blanks.push(Blank {
                    size,
                    tree: TagTree::new(width, height, UNKNOWN),
                    used: false,
                });
                Some(self.blanks.len() - 1)
            }
            None => None,
        };
        if let Some(i) = found {
            let b = &mut self.blanks[i];
            b.used = true;
            inclusion.clone_from(&b.tree);
            zero_planes.clone_from(&b.tree);
        } else {
            *inclusion = TagTree::new(width, height, UNKNOWN);
            *zero_planes = TagTree::new(width, height, UNKNOWN);
        }
    }
}

/// The lists that hold block `o`'s contributions.
fn lists<'w>(workers: &'w [Worker], o: &Out) -> &'w Lists {
    &workers[o.list as usize].lists
}

fn block_index(band: &Band, x: u32, y: u32) -> usize {
    (band.blocks + (y - band.by0) * band.bw + (x - band.bx0)) as usize
}

/// Writes the tile's packets that `packets` lists, in its order, each into
/// the output tile-part `parts[at[i]]` where the input's tile-part `i` of
/// the tile held it, from what each code-block became (`outs`, by its
/// index in the tile) and the lists of the workers that transcoded them:
/// their headers into the tile-part's packed headers where `packed`, else
/// before their bodies; an SOP marker segment before each where `sop`,
/// numbering the packets written, and EPH after each header where `eph`.
/// Packets of layers from `layers` on are left out. A packet the read lost
/// to damage ([`LOST`]) is written empty, as no code-block of its precinct
/// contributes to it, so that those read after it keep their places. Gives
/// the bytes the tile-parts took, or [`Error::OutOfMemory`] where the
/// system refuses them.
#[expect(
    clippy::too_many_arguments,
    reason = "a tile's packets, where they go, and how they are marked"
)]
pub(super) fn write(
    tile: &Tile,
    outs: &mut [Out],
    workers: &[Worker],
    trees: &mut Trees,
    packets: &[(Packet, u32)],
    layers: u16,
    at: &[usize],
    parts: &mut [PartOut],
    sop: bool,
    eph: bool,
    packed: bool,
) -> Result<u64, Error> {
    let mut added = 0u64;
    let bands = tile.precinct_bands.len();
    trees.pairs.truncate(bands);
    trees.pairs.resize_with(bands, Default::default);
    trees.made.clear();
    trees.made.resize(bands, false);
    trees.blanks.iter_mut().for_each(|b| b.used = false);
    let mut bits = std::mem::take(&mut trees.bits);
    let mut body = std::mem::take(&mut trees.body);
    let mut seq = 0usize;
    for &(pkt, part) in packets {
        if pkt.layer >= layers {
            continue;
        }
        let Some(part) = at.get((part & !LOST) as usize).copied() else {
            continue;
        };
        let tc = tile.comps[usize::from(pkt.comp)];
        let res = tile.resolutions[(tc.res + u32::from(pkt.res)) as usize];
        let prec = tile.precincts[pkt.index as usize];
        let layer = u32::from(pkt.layer);
        bits.clear();
        body.clear();
        let here = |outs: &[Out], i: usize| {
            let o = &outs[i];
            o.next < o.contribs.end
                && u32::from(lists(workers, o).contribs[o.next as usize].layer) == layer
        };
        // Whether any block of the precinct contributes to the layer.
        let mut any = false;
        for b in 0..u32::from(res.band_count) {
            let pbi = (prec.bands + b) as usize;
            let pb = tile.precinct_bands[pbi];
            let band = tile.bands[(res.bands + b) as usize];
            if !trees.made[pbi] {
                trees.blank(pbi, pb.bx1 - pb.bx0, pb.by1 - pb.by0);
                trees.made[pbi] = true;
                let (inclusion, zero_planes) = &mut trees.pairs[pbi];
                for y in pb.by0..pb.by1 {
                    for x in pb.bx0..pb.bx1 {
                        let o = &outs[block_index(&band, x, y)];
                        if o.first != UNKNOWN {
                            inclusion.lower(x - pb.bx0, y - pb.by0, o.first);
                            zero_planes.lower(x - pb.bx0, y - pb.by0, o.zero_planes);
                        }
                    }
                }
            }
            for y in pb.by0..pb.by1 {
                for x in pb.bx0..pb.bx1 {
                    any |= here(outs, block_index(&band, x, y));
                }
            }
        }
        // The header's first bit says whether the packet is empty (B.10.3).
        bits.put(u32::from(any));
        if any {
            for b in 0..u32::from(res.band_count) {
                let pbi = (prec.bands + b) as usize;
                let pb = tile.precinct_bands[pbi];
                let band = tile.bands[(res.bands + b) as usize];
                let (inclusion, zero_planes) = &mut trees.pairs[pbi];
                for y in pb.by0..pb.by1 {
                    for x in pb.bx0..pb.bx1 {
                        let (lx, ly) = (x - pb.bx0, y - pb.by0);
                        let i = block_index(&band, x, y);
                        let contributes = here(outs, i);
                        let o = &mut outs[i];
                        if o.first == UNKNOWN || o.first >= layer {
                            // Not included before: its inclusion, and on
                            // its first, its zero bit-planes (B.10.4,
                            // B.10.5).
                            inclusion.encode(&mut bits, lx, ly, layer + 1);
                            if !contributes {
                                continue;
                            }
                            zero_planes.encode(&mut bits, lx, ly, u32::MAX);
                        } else {
                            bits.put(u32::from(contributes));
                            if !contributes {
                                continue;
                            }
                        }
                        let l = lists(workers, o);
                        let c = &l.contribs[o.next as usize];
                        o.next += 1;
                        bits.passes(c.passes);
                        // Each segment's length takes Lblock and
                        // floor(log2 passes) bits (B.10.7.2): one Lblock
                        // serves them all, raised once before the first
                        // until each fits.
                        let pieces = &l.pieces[c.pieces.start as usize..c.pieces.end as usize];
                        let bit_len = |v: u32| 32 - v.leading_zeros();
                        let mut lblock = o.lblock;
                        while pieces
                            .iter()
                            .any(|p| lblock + p.passes.ilog2() < bit_len(p.len))
                        {
                            bits.put(1);
                            lblock += 1;
                        }
                        bits.put(0);
                        let bytes: u32 = pieces.iter().map(|p| p.len).sum();
                        body.try_reserve(bytes as usize)?;
                        for p in pieces {
                            bits.bits(p.len, lblock + p.passes.ilog2());
                            body.extend_from_slice(
                                &l.arena[p.start as usize..(p.start + p.len) as usize],
                            );
                        }
                        o.lblock = lblock;
                    }
                }
            }
        }
        bits.finish();
        if eph {
            bits.out.extend_from_slice(&[0xFF, 0x92]);
        }
        let out = &mut parts[part];
        // SOP's six bytes, the header and the body.
        let bytes = 6 + bits.out.len() + body.len();
        out.body.try_reserve(bytes)?;
        out.lens.try_reserve(1)?;
        if packed {
            out.heads.try_reserve(bits.out.len())?;
            out.head_lens.try_reserve(1)?;
        }
        let mut len = body.len();
        if sop {
            // Nsop numbers a tile's packets from 0 (A.8.1).
            out.body.extend_from_slice(&[0xFF, 0x91, 0x00, 0x04]);
            out.body
                .extend_from_slice(&((seq % 65_536) as u16).to_be_bytes());
            len += 6;
        }
        seq += 1;
        if packed {
            out.heads.extend_from_slice(&bits.out);
            out.head_lens.push(bits.out.len() as u32);
        } else {
            out.body.extend_from_slice(&bits.out);
            len += bits.out.len();
        }
        out.body.extend_from_slice(&body);
        out.lens.push(len as u32);
        added += (len + if packed { bits.out.len() } else { 0 }) as u64;
    }
    trees.bits = bits;
    trees.body = body;
    trees.blanks.retain(|b| b.used);
    Ok(added)
}
