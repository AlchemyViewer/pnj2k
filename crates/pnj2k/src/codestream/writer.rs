//! Writes marker segments (T.800 Annex A and T.814 Annex A) for the
//! encoder and the transcoder, as `segments` reads them: each segment and
//! its length, the bodies both write, and the series that packet lengths
//! and packed packet headers take.

use super::markers::TLM;
use super::segments::{CodingStyle, PCAP15, Poc, Siz};

/// Writes a marker segment of `marker` onto `out`: the marker, its length
/// and the body that `body` puts after them, 65,533 bytes at most.
pub(crate) fn segment(out: &mut Vec<u8>, marker: u16, body: impl FnOnce(&mut Vec<u8>)) {
    let at = begin(out, marker);
    body(out);
    end(out, at);
}

/// Begins a marker segment of `marker`, whose length [`end`] fills in:
/// where it begins.
fn begin(out: &mut Vec<u8>, marker: u16) -> usize {
    let at = out.len();
    out.extend_from_slice(&marker.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    at
}

/// Fills in the length of the marker segment that begins at `at` and takes
/// the rest of `out`: its bytes past the marker.
fn end(out: &mut [u8], at: usize) {
    let len = out.len() - at - 2;
    debug_assert!(u16::try_from(len).is_ok(), "a marker segment of {len}");
    out[at + 2..at + 4].copy_from_slice(&(len as u16).to_be_bytes());
}

/// Writes a component's index: one byte or, where `wide`, two, as Csiz
/// past 256 has every segment that names a component take (Tables A.22,
/// A.24, A.31 and A.32).
pub(crate) fn component(out: &mut Vec<u8>, c: u16, wide: bool) {
    if wide {
        out.extend_from_slice(&c.to_be_bytes());
    } else {
        out.push(c as u8);
    }
}

/// Writes SIZ's body (A.5.1).
pub(crate) fn siz(out: &mut Vec<u8>, siz: &Siz) {
    out.extend_from_slice(&siz.rsiz.to_be_bytes());
    for v in [
        siz.x1, siz.y1, siz.x0, siz.y0, siz.tw, siz.th, siz.tx0, siz.ty0,
    ] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out.extend_from_slice(&(siz.components.len() as u16).to_be_bytes());
    for c in &siz.components {
        out.extend_from_slice(&[(c.precision - 1) | u8::from(c.signed) << 7, c.dx, c.dy]);
    }
}

/// CAP's body for Part 15's capabilities `ccap15` (T.814 A.3).
pub(crate) fn cap_body(ccap15: u16) -> [u8; 6] {
    let mut body = [0; 6];
    body[..4].copy_from_slice(&PCAP15.to_be_bytes());
    body[4..].copy_from_slice(&ccap15.to_be_bytes());
    body
}

/// CPF's body for corresponding profile `num` (T.814 A.6).
pub(crate) fn cpf_body(num: u16) -> Vec<u8> {
    let sum = u32::from(num) + 1;
    let mut body = (sum as u16).to_be_bytes().to_vec();
    if sum > 0xFFFF {
        body.extend_from_slice(&((sum >> 16) as u16).to_be_bytes());
    }
    body
}

/// Writes SPcod or SPcoc (Table A.15): the levels, the code-blocks' size
/// and style, the wavelet and, where `precincts`, as Scod or Scoc then
/// says, each resolution's precinct size.
pub(crate) fn spcod(out: &mut Vec<u8>, style: &CodingStyle, precincts: bool) {
    out.extend_from_slice(&[
        style.levels,
        style.xcb - 2,
        style.ycb - 2,
        style.block_style,
        u8::from(style.reversible),
    ]);
    if precincts {
        out.extend_from_slice(&style.precincts[..=usize::from(style.levels)]);
    }
}

/// Writes Sqcd or Sqcc and its steps (Tables A.27 to A.30), each a
/// subband's exponent and mantissa: of quantisation style 0, none, the
/// exponent alone.
pub(crate) fn sqcd(
    out: &mut Vec<u8>,
    style: u8,
    guard_bits: u8,
    steps: impl Iterator<Item = (u8, u16)>,
) {
    out.push(guard_bits << 5 | style);
    for (exponent, mantissa) in steps {
        if style == 0 {
            out.push(exponent << 3);
        } else {
            out.extend_from_slice(&(u16::from(exponent) << 11 | mantissa).to_be_bytes());
        }
    }
}

/// Writes RGN's body for component `c`: Maxshift (Srgn 0) by `shift`
/// bit-planes (A.6.3).
pub(crate) fn rgn(out: &mut Vec<u8>, c: u16, wide: bool, shift: u8) {
    component(out, c, wide);
    out.extend_from_slice(&[0, shift]);
}

/// Writes one progression of a POC segment (A.6.6), its bounds as they
/// are given. In one byte, a component end of 256 is written as 0, which
/// Table A.32 has it mean.
pub(crate) fn progression(out: &mut Vec<u8>, poc: &Poc, wide: bool) {
    out.push(poc.res_start);
    component(out, poc.comp_start, wide);
    out.extend_from_slice(&poc.layer_end.to_be_bytes());
    out.push(poc.res_end);
    component(out, poc.comp_end, wide);
    out.push(poc.progression.to_u8());
}

/// Writes CRG's body (A.9.1): each component's offset, horizontal and
/// vertical.
pub(crate) fn registration(out: &mut Vec<u8>, offsets: &[(u16, u16)]) {
    for &(x, y) in offsets {
        out.extend_from_slice(&x.to_be_bytes());
        out.extend_from_slice(&y.to_be_bytes());
    }
}

/// The tile-parts one TLM segment lists, each its tile's index of `st`
/// bytes and its length of four, within the 65,535 its length field allows.
pub(crate) fn tlm_per_segment(st: u8) -> usize {
    (65_535 - 4) / (usize::from(st) + 4)
}

/// Writes TLM segment `index` (A.7.1): the tile, in `st` bytes, and the
/// length, in four, of each of `parts`, [`tlm_per_segment`] at most.
pub(crate) fn tlm(out: &mut Vec<u8>, index: u8, st: u8, parts: impl Iterator<Item = (u16, u32)>) {
    segment(out, TLM, |body| {
        // Stlm: ST, Ttlm's bytes, in bits 4 and 5, and SP set for a 32-bit
        // Ptlm (Table A.34).
        body.extend_from_slice(&[index, st << 4 | 1 << 6]);
        for (tile, length) in parts {
            match st {
                0 => {}
                1 => body.push(tile as u8),
                _ => body.extend_from_slice(&tile.to_be_bytes()),
            }
            body.extend_from_slice(&length.to_be_bytes());
        }
    });
}

/// The bytes packet length `len` takes in PLT or PLM (Table A.36): seven
/// bits a byte.
pub(crate) fn length_bytes(len: u32) -> usize {
    (32 - len.leading_zeros()).max(1).div_ceil(7) as usize
}

/// Writes packet length `len` as PLT and PLM give it (Table A.36): seven
/// bits a byte, the most significant first, each byte but the last with
/// its top bit set.
pub(crate) fn push_length(out: &mut Vec<u8>, len: u32) {
    for i in (0..length_bytes(len)).rev() {
        let more = if i > 0 { 0x80 } else { 0 };
        out.push((len >> (7 * i)) as u8 & 0x7F | more);
    }
}

/// The most bytes that one PLM, PLT, PPM or PPT segment holds: what its
/// length field counts, less the length's own bytes and the index's.
pub(crate) const SERIES_BYTES: usize = 65_535 - 3;

/// The most segments of a series, which one byte indexes.
pub(crate) const SERIES_SEGMENTS: usize = 256;

/// How the units of a series fall into segments, each of which holds as
/// many whole ones as fit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Split {
    /// The most bytes of units a segment takes.
    most: usize,
    /// The bytes of units the last segment holds.
    held: usize,
    segments: usize,
}

impl Split {
    /// Segments of `most` bytes of units at most, itself [`SERIES_BYTES`]
    /// at most.
    pub(crate) fn new(most: usize) -> Self {
        debug_assert!(most <= SERIES_BYTES, "{most} bytes to a segment");
        Self {
            most,
            held: 0,
            segments: 0,
        }
    }

    /// Takes a unit of `bytes`: whether a segment begins with it.
    pub(crate) fn unit(&mut self, bytes: usize) -> bool {
        let begins = self.segments == 0 || self.held + bytes > self.most;
        if begins {
            self.segments += 1;
            self.held = 0;
        }
        self.held += bytes;
        begins
    }

    /// The segments the units so far take.
    pub(crate) fn segments(&self) -> usize {
        self.segments
    }
}

/// A series of PLM, PLT, PPM or PPT segments (A.7.2 to A.7.5), each its
/// index, from 0, and whole units: packet lengths or packet headers, which
/// no segment ends inside. With no unit it has no segment, as one of an
/// index alone is shorter than their lengths allow.
#[derive(Debug)]
pub(crate) struct Series {
    marker: u16,
    split: Split,
    /// Where the last segment begins.
    at: usize,
}

impl Series {
    /// A series of segments of `marker`, each of `most` bytes of units at
    /// most, itself [`SERIES_BYTES`] at most.
    pub(crate) fn new(marker: u16, most: usize) -> Self {
        Self {
            marker,
            split: Split::new(most),
            at: 0,
        }
    }

    /// Readies `out` for a unit of `bytes`, no more than a segment takes,
    /// which the caller then writes: begins a segment where the last has no
    /// room for it. Nothing but the series goes onto `out` until
    /// [`end`](Self::end).
    pub(crate) fn unit(&mut self, out: &mut Vec<u8>, bytes: usize) {
        debug_assert!(bytes <= self.split.most, "a unit of {bytes} bytes");
        let before = self.split.segments();
        if self.split.unit(bytes) {
            if before > 0 {
                end(out, self.at);
            }
            self.at = begin(out, self.marker);
            // Past 255 only in a series of too many segments, which its
            // writer refuses.
            out.push(before as u8);
        }
    }

    /// The segments begun, of which an index tells [`SERIES_SEGMENTS`]
    /// apart.
    pub(crate) fn segments(&self) -> usize {
        self.split.segments()
    }

    /// Ends the series: the segments it took.
    pub(crate) fn end(self, out: &mut [u8]) -> usize {
        if self.segments() > 0 {
            end(out, self.at);
        }
        self.segments()
    }
}

#[cfg(test)]
mod tests;
