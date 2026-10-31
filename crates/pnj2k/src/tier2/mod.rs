//! Tier-2 (T.800 Annex B.9 to B.12): packets, read in their progression,
//! give each code-block its coding passes and the bytes that hold them.
//!
//! A tile's packets are read in order across its tile-parts. Each packet
//! header lists, for every code-block of its precinct, whether the block
//! is included, its zero bit-planes when first included, the passes it
//! gains and their lengths; the bodies that follow hold the bytes. Packet
//! headers come from the packet data itself, or from PPM or PPT marker
//! segments where those hold them.
//!
//! Truncation and damage are handled as `docs/behaviour.md` describes:
//!
//! - A code-block's header entry counts only once every bit of it has been
//!   read, so a header cut mid-entry leaves the block as it was, and nothing
//!   after a cut header in that tile-part is read.
//! - A code-block takes the contributions whose bytes are wholly present;
//!   a contribution cut short is dropped, and so is every later one to that
//!   block.

mod bits;
mod progression;
mod tagtree;

use std::ops::ControlFlow;

pub(crate) use bits::{Bits, Cut};
pub(crate) use tagtree::TagTree;

use crate::codestream::{Codestream, block_style};
use crate::error::Warnings;
use crate::tile::{CodeBlock, Res, Segment, Tile, TileParams};
use crate::{Error, Warning};
use progression::{Order, Packet};

/// The coding pass that ends the codeword segment holding pass `p`
/// (T.800 Table D.9), exclusive.
pub(crate) fn segment_end(style: u8, p: u32) -> u32 {
    if style & block_style::TERMALL != 0 {
        p + 1
    } else if style & block_style::BYPASS != 0 {
        if p < 10 {
            10
        } else if (p - 10).is_multiple_of(3) {
            p + 2
        } else {
            p + 1
        }
    } else {
        u32::MAX
    }
}

/// Which code-blocks' data a decode keeps: components and the resolutions
/// up to a limit for each, and layers up to a count.
pub(crate) struct Keep {
    /// The highest resolution kept for each component, or `None` for a
    /// component whose data is not needed.
    pub(crate) resolutions: Vec<Option<u8>>,
    pub(crate) layers: u16,
}

/// One code-block's entry in a packet header.
struct Entry {
    band: u8,
    block: u32,
    /// Passes and byte length for each codeword segment it adds to.
    lens: Vec<(u32, u32)>,
}

enum Bad {
    Cut,
    Invalid,
}

impl From<Cut> for Bad {
    fn from(_: Cut) -> Self {
        Bad::Cut
    }
}

/// Where packet headers come from.
enum Headers {
    /// From the packet data, before each body.
    Inline,
    /// From PPM (one run a tile-part) or PPT (one run a tile).
    Packed {
        bytes: Vec<u8>,
        pos: usize,
        per_part: bool,
    },
}

struct Part {
    start: usize,
    end: usize,
    /// Whether all the data its length claims is present.
    whole: bool,
}

struct Reader<'a, 'w> {
    cs: &'a Codestream,
    data: &'a [u8],
    tile: u32,
    sop: bool,
    eph: bool,
    parts: Vec<Part>,
    /// The tile-part being read, as an index into `parts`.
    part: usize,
    pos: usize,
    headers: Headers,
    entries: Vec<Entry>,
    w: &'w mut Warnings,
    error: Option<Error>,
}

/// Reads tile `p.index`'s packets from `data` into `tile`'s code-blocks.
pub(crate) fn read(
    cs: &Codestream,
    data: &[u8],
    p: &TileParams,
    tile: &mut Tile,
    keep: &Keep,
    w: &mut Warnings,
) -> Result<(), Error> {
    let Some(t) = cs.tiles[p.index as usize].as_deref() else {
        return Ok(());
    };
    let parts: Vec<Part> = t
        .parts
        .iter()
        .map(|&i| {
            let tp = &cs.tile_parts[i as usize];
            let end = tp.claimed_end.min(data.len());
            Part {
                start: tp.data_start.min(end),
                end,
                whole: end == tp.claimed_end,
            }
        })
        .collect();
    if parts.is_empty() {
        return Ok(());
    }
    let ppm = t
        .parts
        .first()
        .is_some_and(|&i| !cs.tile_parts[i as usize].ppm.is_empty());
    let headers = if ppm {
        Headers::Packed {
            bytes: gather(data, &cs.tile_parts[t.parts[0] as usize].ppm),
            pos: 0,
            per_part: true,
        }
    } else if !t.ppt.is_empty() {
        let ranges: Vec<_> = t.ppt.iter().map(|(_, r)| r.clone()).collect();
        Headers::Packed {
            bytes: gather(data, &ranges),
            pos: 0,
            per_part: false,
        }
    } else {
        Headers::Inline
    };
    let mut r = Reader {
        cs,
        data,
        tile: p.index,
        sop: p.sop,
        eph: p.eph,
        pos: parts[0].start,
        parts,
        part: 0,
        headers,
        entries: Vec::new(),
        w,
        error: None,
    };
    let mut order = Order::new(p.rect, tile, p.layers, p.progression, &p.pocs);
    let styles: Vec<u8> = p.comps.iter().map(|c| c.style.block_style).collect();
    let _ = order.visit(|pkt| r.packet(pkt, tile, &styles, keep));
    match r.error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn gather(data: &[u8], ranges: &[std::ops::Range<usize>]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in ranges {
        if let Some(b) = data.get(r.start..r.end.min(data.len())) {
            out.extend_from_slice(b);
        }
    }
    out
}

impl Reader<'_, '_> {
    fn warn(&mut self, warning: Warning) -> ControlFlow<()> {
        match self.w.push(warning) {
            Ok(()) => ControlFlow::Continue(()),
            Err(e) => {
                self.error = Some(e);
                ControlFlow::Break(())
            }
        }
    }

    /// Moves to the next tile-part, or gives `false` where there is none.
    fn next_part(&mut self) -> bool {
        if self.part + 1 >= self.parts.len() {
            return false;
        }
        self.part += 1;
        self.pos = self.parts[self.part].start;
        if let Headers::Packed {
            bytes,
            pos,
            per_part: true,
        } = &mut self.headers
        {
            let t = self.cs.tiles[self.tile as usize].as_deref();
            let ranges = t
                .map(|t| &self.cs.tile_parts[t.parts[self.part] as usize].ppm)
                .map_or(&[][..], |v| &v[..]);
            *bytes = gather(self.data, ranges);
            *pos = 0;
        }
        true
    }

    /// Ends the current tile-part: nothing more is read from it.
    fn end_part(&mut self) {
        self.pos = self.parts[self.part].end;
        if let Headers::Packed {
            bytes,
            pos,
            per_part: true,
        } = &mut self.headers
        {
            *pos = bytes.len();
        }
    }

    fn packet(
        &mut self,
        pkt: Packet,
        tile: &mut Tile,
        styles: &[u8],
        keep: &Keep,
    ) -> ControlFlow<()> {
        // Find a tile-part with something left to read.
        loop {
            let end = self.parts[self.part].end;
            let exhausted = match &self.headers {
                Headers::Inline => self.pos >= end,
                Headers::Packed {
                    bytes,
                    pos,
                    per_part: true,
                } => *pos >= bytes.len(),
                Headers::Packed {
                    per_part: false, ..
                } => self.pos >= end && self.part + 1 < self.parts.len(),
            };
            if !exhausted {
                break;
            }
            if !self.next_part() {
                return ControlFlow::Break(());
            }
        }
        if let Headers::Packed { bytes, pos, .. } = &self.headers
            && *pos >= bytes.len()
        {
            return ControlFlow::Break(());
        }
        let part_end = self.parts[self.part].end;
        let whole = self.parts[self.part].whole;
        let data = self.data;
        if self.sop
            && data.get(self.pos..self.pos + 2) == Some(&[0xFF, 0x91])
            && self.pos + 6 <= part_end
        {
            self.pos += 6;
        }

        let c = usize::from(pkt.comp);
        let comp = &mut tile.comps[c];
        let r = usize::from(pkt.res);
        let res = &mut comp.resolutions[r];
        let style = styles[c];
        self.entries.clear();
        let (slice, base) = match &self.headers {
            Headers::Inline => (&data[self.pos..part_end], self.pos),
            Headers::Packed { bytes, pos, .. } => (&bytes[*pos..], *pos),
        };
        let mut bits = Bits::new(slice);
        let outcome = read_header(&mut bits, pkt, res, style, &mut self.entries)
            .and_then(|nonempty| bits.align().map(|()| nonempty).map_err(Bad::from));
        let nonempty = match outcome {
            Ok(n) => n,
            Err(bad) => {
                // In a tile-part cut short by the end of the data, a cut
                // header is the truncation the parse reported.
                let damaged = matches!(bad, Bad::Invalid)
                    || whole
                    || matches!(self.headers, Headers::Packed { .. });
                self.end_part();
                if damaged {
                    return self.warn(Warning::BadPacketHeader { tile: self.tile });
                }
                return ControlFlow::Continue(());
            }
        };
        let consumed = bits.consumed();
        let mut eph_missing = false;
        match &mut self.headers {
            Headers::Inline => {
                self.pos = base + consumed;
                if self.eph {
                    if data.get(self.pos..self.pos + 2) == Some(&[0xFF, 0x92])
                        && self.pos + 2 <= part_end
                    {
                        self.pos += 2;
                    } else {
                        eph_missing = true;
                    }
                }
            }
            Headers::Packed { bytes, pos, .. } => {
                *pos = base + consumed;
                if self.eph {
                    if bytes.get(*pos..*pos + 2) == Some(&[0xFF, 0x92]) {
                        *pos += 2;
                    } else {
                        eph_missing = true;
                    }
                }
            }
        }
        if eph_missing {
            self.warn(Warning::MissingEph { tile: self.tile })?;
        }

        // The bodies: each code-block's contributions, in header order.
        let kept = keep.resolutions[c].is_some_and(|max| pkt.res <= max);
        let mut cut = false;
        if nonempty {
            for e in &self.entries {
                let cb = &mut res.bands[usize::from(e.band)].blocks[e.block as usize];
                for &(passes, len) in &e.lens {
                    let len = len as usize;
                    if cut || self.pos + len > part_end {
                        cut = true;
                        cb.closed = true;
                        continue;
                    }
                    let range = self.pos..self.pos + len;
                    self.pos += len;
                    if !kept {
                        continue;
                    }
                    if pkt.layer >= keep.layers {
                        cb.closed = true;
                    }
                    if !cb.closed {
                        add(cb, style, passes, range);
                    }
                }
            }
        }
        if cut {
            self.pos = part_end;
            if whole {
                return self.warn(Warning::BadPacketHeader { tile: self.tile });
            }
            return ControlFlow::Continue(());
        }
        let precinct = &mut res.precincts[pkt.precinct as usize];
        if precinct.complete == pkt.layer {
            precinct.complete += 1;
        }
        ControlFlow::Continue(())
    }
}

/// Adds `passes` coding passes held in `range` to a code-block.
fn add(cb: &mut CodeBlock, style: u8, passes: u32, range: std::ops::Range<usize>) {
    let start = cb.passes;
    let new_segment = match cb.segments.last() {
        None => true,
        Some(_) => {
            let first = start - cb.segments.last().map_or(0, |s| s.passes);
            segment_end(style, first) <= start
        }
    };
    if new_segment {
        cb.segments.push(Segment::default());
    }
    let seg = cb.segments.last_mut().expect("a segment was just ensured");
    seg.passes += passes;
    seg.ranges.push(range);
    cb.passes += passes;
}

/// Reads one packet header's code-block entries (T.800 B.10), giving
/// whether the packet is non-empty. Each code-block's header state changes
/// only once its whole entry has been read.
fn read_header(
    bits: &mut Bits<'_>,
    pkt: Packet,
    res: &mut Res,
    style: u8,
    entries: &mut Vec<Entry>,
) -> Result<bool, Bad> {
    if bits.bit()? == 0 {
        return Ok(false);
    }
    let precinct = &mut res.precincts[pkt.precinct as usize];
    for (b, pb) in precinct.bands.iter_mut().enumerate() {
        let band = &mut res.bands[b];
        for by in pb.by0..pb.by1 {
            for bx in pb.bx0..pb.bx1 {
                let (lx, ly) = (bx - pb.bx0, by - pb.by0);
                let index = (by - band.by0) * band.bw + (bx - band.bx0);
                let cb = &mut band.blocks[index as usize];
                let included = if cb.included {
                    bits.bit()? == 1
                } else {
                    pb.inclusion
                        .decode(bits, lx, ly, u32::from(pkt.layer) + 1)?
                };
                if !included {
                    continue;
                }
                let zero_planes = if cb.included {
                    None
                } else {
                    let mut t = 1;
                    while !pb.zero_planes.decode(bits, lx, ly, t)? {
                        t += 1;
                        if t > 255 {
                            return Err(Bad::Invalid);
                        }
                    }
                    Some(t - 1)
                };
                let passes = bits.passes()?;
                let mut lblock = u32::from(cb.lblock);
                while bits.bit()? == 1 {
                    lblock += 1;
                    if lblock > 32 {
                        return Err(Bad::Invalid);
                    }
                }
                let mut lens = Vec::with_capacity(1);
                let mut done = cb.signalled;
                let mut left = passes;
                while left > 0 {
                    let take = left
                        .min(segment_end(style, done).saturating_sub(done))
                        .max(1);
                    let n = lblock + (31 - take.leading_zeros());
                    if n > 32 {
                        return Err(Bad::Invalid);
                    }
                    lens.push((take, bits.bits(n)?));
                    done = done.saturating_add(take);
                    left -= take;
                }
                cb.included = true;
                cb.lblock = lblock as u8;
                if let Some(z) = zero_planes {
                    cb.zero_planes = z as u8;
                }
                cb.signalled = done;
                entries.push(Entry {
                    band: b as u8,
                    block: index,
                    lens,
                });
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_follow_table_d9() {
        assert_eq!(segment_end(0, 0), u32::MAX);
        assert_eq!(segment_end(block_style::TERMALL, 7), 8);
        let b = block_style::BYPASS;
        assert_eq!(segment_end(b, 0), 10);
        assert_eq!(segment_end(b, 9), 10);
        assert_eq!(segment_end(b, 10), 12);
        assert_eq!(segment_end(b, 11), 12);
        assert_eq!(segment_end(b, 12), 13);
        assert_eq!(segment_end(b, 13), 15);
        assert_eq!(segment_end(b | block_style::TERMALL, 13), 14);
    }

    #[test]
    fn contributions_join_their_segments() {
        let mut cb = CodeBlock::default();
        let b = block_style::BYPASS;
        add(&mut cb, b, 4, 0..3);
        add(&mut cb, b, 6, 3..9);
        add(&mut cb, b, 2, 9..10);
        add(&mut cb, b, 1, 10..12);
        let shape: Vec<u32> = cb.segments.iter().map(|s| s.passes).collect();
        assert_eq!(shape, [10, 2, 1]);
        assert_eq!(cb.segments[0].ranges, [0..3, 3..9]);
        assert_eq!(cb.passes, 13);
    }
}
