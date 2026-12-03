//! The marker segments of a transcode: the input's, found where they lie,
//! and the output's, which are the input's but for those that say how
//! code-blocks are coded, how many layers there are and where packets are.

use std::ops::Range;

use crate::Error;
use crate::codestream::{block_style, cap_body, cpf_body};

const SOC: u16 = 0xFF4F;
const SIZ: u16 = 0xFF51;
const CAP: u16 = 0xFF50;
const CPF: u16 = 0xFF59;
const COD: u16 = 0xFF52;
const COC: u16 = 0xFF53;
const RGN: u16 = 0xFF5E;
const QCD: u16 = 0xFF5C;
const QCC: u16 = 0xFF5D;
const POC: u16 = 0xFF5F;
const TLM: u16 = 0xFF55;
const PLM: u16 = 0xFF57;
const PLT: u16 = 0xFF58;
const PPM: u16 = 0xFF60;
const PPT: u16 = 0xFF61;
const PRF: u16 = 0xFF56;
const SOT: u16 = 0xFF90;
const SOD: u16 = 0xFF93;
const EOC: u16 = 0xFFD9;

/// A marker segment: its marker and its bytes in the data, the marker's
/// among them.
#[derive(Clone, Debug)]
pub(super) struct Seg {
    pub(super) marker: u16,
    pub(super) at: Range<usize>,
}

/// A tile-part as the data holds it.
#[derive(Clone, Debug)]
pub(super) struct PartIn {
    pub(super) tile: u16,
    /// Its SOT marker segment.
    pub(super) sot: Range<usize>,
    pub(super) header: Vec<Seg>,
    /// Whether TNsot gave the tile's count of tile-parts.
    pub(super) counted: bool,
}

/// The main header's segments and every tile-part the data holds a header
/// of, in the codestream's order.
#[derive(Clone, Debug, Default)]
pub(super) struct Scan {
    pub(super) main: Vec<Seg>,
    pub(super) parts: Vec<PartIn>,
}

impl Scan {
    pub(super) fn main_has(&self, marker: u16) -> bool {
        self.main.iter().any(|s| s.marker == marker)
    }

    pub(super) fn any_part_has(&self, marker: u16) -> bool {
        self.parts
            .iter()
            .any(|p| p.header.iter().any(|s| s.marker == marker))
    }
}

fn u16_at(d: &[u8], i: usize) -> Option<u16> {
    d.get(i..i + 2).map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    d.get(i..i + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn invalid(what: &'static str, offset: usize) -> Error {
    Error::Invalid { what, offset }
}

/// The marker segments from `pos` up to a marker of `stop`; `None` where
/// the data ends first.
fn segments(d: &[u8], mut pos: usize, stop: &[u16]) -> Result<Option<(Vec<Seg>, usize)>, Error> {
    let mut segs = Vec::new();
    loop {
        let Some(m) = u16_at(d, pos) else {
            return Ok(None);
        };
        if stop.contains(&m) {
            return Ok(Some((segs, pos)));
        }
        if m < 0xFF30 {
            return Err(invalid("marker", pos));
        }
        // SOC and the reserved markers 0xFF30 to 0xFF3F have no length
        // (T.800 A.1.4).
        let len = if (0xFF30..=0xFF3F).contains(&m) || m == SOC {
            0
        } else {
            match u16_at(d, pos + 2) {
                Some(l) => usize::from(l),
                None => return Ok(None),
            }
        };
        let end = pos + 2 + len;
        if end > d.len() {
            return Ok(None);
        }
        segs.push(Seg {
            marker: m,
            at: pos..end,
        });
        pos = end;
    }
}

/// Finds the main header's segments and each tile-part whose header the
/// data holds whole. A parse has checked the headers: what is found here
/// is where they lie.
pub(super) fn scan(d: &[u8]) -> Result<Scan, Error> {
    let (main, mut pos) = segments(d, 0, &[SOT, EOC])?.ok_or(Error::Truncated)?;
    let mut parts = Vec::new();
    while u16_at(d, pos) == Some(SOT) {
        let (Some(tile), Some(psot), Some(&counted)) =
            (u16_at(d, pos + 4), u32_at(d, pos + 6), d.get(pos + 11))
        else {
            break;
        };
        let Some((header, sod)) = segments(d, pos + 12, &[SOD])? else {
            break;
        };
        parts.push(PartIn {
            tile,
            sot: pos..pos + 12,
            header,
            counted: counted != 0,
        });
        if psot == 0 {
            break;
        }
        let end = pos + psot as usize;
        if end < sod + 2 {
            return Err(invalid("Psot", pos));
        }
        pos = end;
    }
    Ok(Scan { main, parts })
}

/// What a tile-part of the output holds beyond its header: its packets'
/// headers where PPM or PPT hold them, and its bytes after SOD.
#[derive(Clone, Debug, Default)]
pub(super) struct PartOut {
    /// Its tile-part in [`Scan::parts`].
    pub(super) part: usize,
    /// Its packets' headers, where packed, one after another, and the
    /// length of each.
    pub(super) heads: Vec<u8>,
    pub(super) head_lens: Vec<u32>,
    /// Its bytes after SOD.
    pub(super) body: Vec<u8>,
    /// Each packet's length as PLT and PLM give it.
    pub(super) lens: Vec<u32>,
}

/// What the output's headers say that the input's do not.
pub(super) struct Header {
    pub(super) ccap15: u16,
    /// The CPF marker segment's CPFnum, where one is written.
    pub(super) cpf: Option<u16>,
    /// Whether every packet goes to the first layer.
    pub(super) one_layer: bool,
    /// The layers the data holds whole, which the output keeps at most.
    pub(super) held: u16,
    /// Whether component indices take two bytes (Csiz > 256).
    pub(super) wide: bool,
}

impl Header {
    /// The layers a COD that said `n` says in the output.
    fn layers(&self, n: u16) -> u16 {
        if self.one_layer { 1 } else { n.min(self.held) }
    }
}

fn put_segment(out: &mut Vec<u8>, marker: u16, body: &[u8]) {
    out.extend_from_slice(&marker.to_be_bytes());
    out.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(body);
}

/// A packet length as PLT and PLM give it (Table A.36): seven bits a byte,
/// the most significant first, each byte but the last with its top bit set.
pub(super) fn length_bytes(len: u32, out: &mut Vec<u8>) {
    let groups = (32 - len.leading_zeros()).div_ceil(7).max(1);
    for g in (0..groups).rev() {
        let more = if g > 0 { 0x80 } else { 0 };
        out.push(((len >> (7 * g)) & 0x7F) as u8 | more);
    }
}

/// The most bytes of parameters after the index that one PLM, PLT, PPM or
/// PPT marker segment holds: Lxxx counts itself and the index.
const MOST: usize = 65_535 - 3;

/// Writes `units` as a series of marker segments of `marker`, each its
/// index and then whole units, as many as fit (A.7.2 to A.7.5: each ends
/// with a whole packet length or header).
fn put_series(out: &mut Vec<u8>, marker: u16, units: &[Vec<u8>]) -> Result<(), Error> {
    // No units, as a tile-part of no packets has, take no segment: one of
    // an index alone is shorter than the least Lplt and Lppt allow.
    if units.is_empty() {
        return Ok(());
    }
    let mut body: Vec<u8> = vec![0];
    let mut index = 0u32;
    for u in units {
        if u.len() > MOST {
            return Err(Error::Unsupported(
                "a packet header longer than a marker segment holds",
            ));
        }
        if body.len() - 1 + u.len() > MOST {
            put_segment(out, marker, &body);
            index += 1;
            if index > 255 {
                return Err(Error::Unsupported(
                    "packet lengths or headers past 256 marker segments",
                ));
            }
            body.clear();
            body.push(index as u8);
        }
        body.extend_from_slice(u);
    }
    put_segment(out, marker, &body);
    Ok(())
}

/// A COD or COC segment for HT code-blocks: its code-block style 0x40 with
/// the input's vertically causal flag, the others meaningless to HT
/// code-blocks (T.814 Table A.3); and COD's layer count as `layers` says.
fn patch_coding_style(seg: &[u8], marker: u16, h: &Header) -> Vec<u8> {
    let mut s = seg.to_vec();
    let at = if marker == COD {
        let layers = u16::from_be_bytes([s[6], s[7]]);
        s[6..8].copy_from_slice(&h.layers(layers).to_be_bytes());
        12
    } else {
        // Marker, length, Ccoc, Scoc, then levels, xcb and ycb.
        4 + if h.wide { 2 } else { 1 } + 1 + 3
    };
    s[at] = (s[at] & block_style::VCAUSAL) | block_style::HT;
    s
}

/// A POC segment whose progressions end at no more layers than the output
/// has.
fn patch_poc(seg: &[u8], h: &Header) -> Vec<u8> {
    let mut s = seg.to_vec();
    let c = if h.wide { 2 } else { 1 };
    let entry = 1 + c + 2 + 1 + c + 1;
    let mut at = 4;
    while at + entry <= s.len() {
        let lye = at + 1 + c;
        let layers = u16::from_be_bytes([s[lye], s[lye + 1]]);
        let most = h.layers(u16::MAX);
        s[lye..lye + 2].copy_from_slice(&layers.min(most).max(1).to_be_bytes());
        at += entry;
    }
    s
}

/// The PRF marker segment's profile number (T.800 A.5.3), where the main
/// header has one.
fn profile_number(d: &[u8], main: &[Seg]) -> Option<u32> {
    let seg = main.iter().find(|s| s.marker == PRF)?;
    let (words, _) = d[seg.at.start + 4..seg.at.end].as_chunks::<2>();
    let mut num = 4095u32;
    for (i, w) in words.iter().enumerate().take(2) {
        num = num.saturating_add(u32::from(u16::from_be_bytes(*w)) << (16 * i));
    }
    Some(num)
}

/// The CPFnum of a codestream transcoded from the one of Rsiz `rsiz`
/// (T.814 A.6): its profile, from PRF where Rsiz says 4095.
pub(super) fn corresponding_profile(d: &[u8], scan: &Scan, rsiz: u16) -> u32 {
    let num = u32::from(rsiz & 0x0FFF);
    if num == 4095 {
        profile_number(d, &scan.main).unwrap_or(num)
    } else {
        num
    }
}

/// Writes the output: the input's headers with the changes `h` and `parts`
/// call for, each tile-part's packets, and EOC.
pub(super) fn write(
    d: &[u8],
    scan: &Scan,
    parts: &[PartOut],
    h: &Header,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    // Each output tile-part's header, its index in its tile, and its
    // length.
    let mut headers: Vec<Vec<u8>> = Vec::with_capacity(parts.len());
    let mut psots: Vec<u32> = Vec::with_capacity(parts.len());
    let mut tparts: Vec<u8> = Vec::with_capacity(parts.len());
    let mut per_tile: std::collections::HashMap<u16, u8> = std::collections::HashMap::new();
    for p in parts {
        let input = &scan.parts[p.part];
        let k = per_tile.entry(input.tile).or_insert(0);
        tparts.push(*k);
        *k = k.wrapping_add(1);
        let mut hdr = Vec::new();
        let (mut plt, mut ppt) = (false, false);
        for s in &input.header {
            let seg = &d[s.at.clone()];
            match s.marker {
                COD | COC => hdr.extend_from_slice(&patch_coding_style(seg, s.marker, h)),
                POC => hdr.extend_from_slice(&patch_poc(seg, h)),
                PLT => plt = true,
                PPT => ppt = true,
                _ => hdr.extend_from_slice(seg),
            }
        }
        if plt {
            let units: Vec<Vec<u8>> = p
                .lens
                .iter()
                .map(|&l| {
                    let mut u = Vec::new();
                    length_bytes(l, &mut u);
                    u
                })
                .collect();
            put_series(&mut hdr, PLT, &units)?;
        }
        if ppt {
            put_series(&mut hdr, PPT, &header_units(&p.heads, &p.head_lens, None))?;
        }
        let psot = 12 + hdr.len() + 2 + p.body.len();
        psots.push(
            u32::try_from(psot)
                .map_err(|_| Error::Unsupported("a tile-part longer than Psot can say"))?,
        );
        headers.push(hdr);
    }

    let (mut tlm, mut plm, mut ppm) = (false, false, false);
    for s in &scan.main {
        let seg = &d[s.at.clone()];
        match s.marker {
            SIZ => {
                let mut siz = seg.to_vec();
                let rsiz = u16::from_be_bytes([siz[4], siz[5]]);
                // Part 15 in Rsiz, a Part 2 flag kept; the Part 1
                // profile, where one is named, goes to CPF.
                siz[4..6].copy_from_slice(&((rsiz & 0x8000) | 0x4000).to_be_bytes());
                out.extend_from_slice(&siz);
                put_segment(out, CAP, &cap_body(h.ccap15));
                if let Some(num) = h.cpf {
                    put_segment(out, CPF, &cpf_body(num));
                }
            }
            COD | COC => out.extend_from_slice(&patch_coding_style(seg, s.marker, h)),
            POC => out.extend_from_slice(&patch_poc(seg, h)),
            TLM if !std::mem::replace(&mut tlm, true) => {
                write_tlm(out, seg[5] >> 4 & 3, scan, parts, &psots)?;
            }
            PLM if !std::mem::replace(&mut plm, true) => write_plm(out, parts)?,
            PPM if !std::mem::replace(&mut ppm, true) => {
                let mut units = Vec::new();
                for p in parts {
                    units.extend(header_units(&p.heads, &p.head_lens, Some(p.heads.len())));
                }
                put_series(out, PPM, &units)?;
            }
            TLM | PLM | PPM => {}
            _ => out.extend_from_slice(seg),
        }
    }
    let count = |tile: u16| {
        parts
            .iter()
            .filter(|p| scan.parts[p.part].tile == tile)
            .count()
    };
    for (i, p) in parts.iter().enumerate() {
        let input = &scan.parts[p.part];
        let mut sot = d[input.sot.clone()].to_vec();
        sot[6..10].copy_from_slice(&psots[i].to_be_bytes());
        sot[10] = tparts[i];
        if input.counted {
            sot[11] = u8::try_from(count(input.tile)).unwrap_or(0);
        }
        out.extend_from_slice(&sot);
        out.extend_from_slice(&headers[i]);
        out.extend_from_slice(&SOD.to_be_bytes());
        out.extend_from_slice(&p.body);
    }
    out.extend_from_slice(&EOC.to_be_bytes());
    Ok(())
}

/// A tile-part's packet headers as units of a PPM or PPT series, each
/// whole; for PPM, its Nppm before the first.
fn header_units(heads: &[u8], lens: &[u32], nppm: Option<usize>) -> Vec<Vec<u8>> {
    let mut units = Vec::with_capacity(lens.len().max(1));
    let mut first = nppm.map(|n| (n as u32).to_be_bytes().to_vec());
    let mut at = 0usize;
    for &l in lens {
        let mut u = first.take().unwrap_or_default();
        u.extend_from_slice(&heads[at..at + l as usize]);
        at += l as usize;
        units.push(u);
    }
    // A tile-part of no packets has its Nppm of 0 alone.
    units.extend(first);
    units
}

/// TLM over the output's tile-parts: Ttlm of the input's width where it
/// still lists them, 32-bit lengths, as many segments as they take.
fn write_tlm(
    out: &mut Vec<u8>,
    st: u8,
    scan: &Scan,
    parts: &[PartOut],
    psots: &[u32],
) -> Result<(), Error> {
    let tiles: Vec<u16> = parts.iter().map(|p| scan.parts[p.part].tile).collect();
    let in_order = tiles.iter().enumerate().all(|(i, &t)| usize::from(t) == i);
    let st = match st {
        0 if in_order => 0,
        0 | 1 if tiles.iter().all(|&t| t < 255) => 1,
        _ => 2,
    };
    let per = (65_535 - 4) / (usize::from(st) + 4);
    for (z, chunk) in tiles.chunks(per.max(1)).enumerate() {
        let z = u8::try_from(z)
            .map_err(|_| Error::Unsupported("tile-part lengths past 256 TLM segments"))?;
        let mut body = vec![z, st << 4 | 1 << 6];
        for (k, &t) in chunk.iter().enumerate() {
            match st {
                1 => body.push(t as u8),
                2 => body.extend_from_slice(&t.to_be_bytes()),
                _ => {}
            }
            body.extend_from_slice(&psots[z as usize * per + k].to_be_bytes());
        }
        put_segment(out, TLM, &body);
    }
    Ok(())
}

/// PLM over the output's tile-parts: each its Nplm and its packets'
/// lengths. A tile-part whose lengths take more than Nplm's 255 bytes
/// cannot be listed, and A.7.2 then forbids PLM.
fn write_plm(out: &mut Vec<u8>, parts: &[PartOut]) -> Result<(), Error> {
    let mut units = Vec::new();
    for p in parts {
        let mut lens: Vec<Vec<u8>> = p
            .lens
            .iter()
            .map(|&l| {
                let mut u = Vec::new();
                length_bytes(l, &mut u);
                u
            })
            .collect();
        let n: usize = lens.iter().map(Vec::len).sum();
        let n = u8::try_from(n)
            .map_err(|_| Error::Unsupported("a tile-part whose packet lengths PLM cannot list"))?;
        match lens.first_mut() {
            Some(first) => first.insert(0, n),
            None => lens.push(vec![n]),
        }
        units.extend(lens);
    }
    put_series(out, PLM, &units)
}

/// Whether a functional marker segment, or PPT, lies in a tile-part header
/// (T.814 A.3.5's heterogeneous codestream).
pub(super) fn heterogeneous(scan: &Scan) -> bool {
    [COD, COC, RGN, QCD, QCC, POC, PPT]
        .iter()
        .any(|&m| scan.any_part_has(m))
}

/// Whether an RGN marker segment lies anywhere.
pub(super) fn has_rgn(scan: &Scan) -> bool {
    scan.main_has(RGN) || scan.any_part_has(RGN)
}

/// Whether the main header holds a CAP marker segment: the input declares
/// capabilities of other parts, which a transcode does not merge.
pub(super) fn has_cap(scan: &Scan) -> bool {
    scan.main_has(CAP)
}

/// Whether packet headers are packed in PPM or PPT.
pub(super) fn packed(scan: &Scan) -> bool {
    scan.main_has(PPM) || scan.any_part_has(PPT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_are_seven_bits_a_byte() {
        let bytes = |l| {
            let mut v = Vec::new();
            length_bytes(l, &mut v);
            v
        };
        assert_eq!(bytes(0), [0]);
        assert_eq!(bytes(127), [127]);
        assert_eq!(bytes(128), [0x81, 0x00]);
        assert_eq!(bytes(16_383), [0xFF, 0x7F]);
        assert_eq!(bytes(16_384), [0x81, 0x80, 0x00]);
    }

    /// A series ends each segment with a whole unit and numbers them.
    #[test]
    fn a_series_ends_segments_on_whole_units() {
        let units: Vec<Vec<u8>> = (0..3).map(|i| vec![i as u8; 30_000]).collect();
        let mut out = Vec::new();
        put_series(&mut out, PPT, &units).unwrap();
        // Two units fit the first segment, the third the second.
        let first = usize::from(u16::from_be_bytes([out[2], out[3]]));
        assert_eq!(first, 2 + 1 + 60_000);
        assert_eq!(out[4], 0);
        let second = 2 + first;
        assert_eq!(u16_at(&out, second), Some(PPT));
        assert_eq!(out[second + 4], 1);
        assert_eq!(out.len(), second + 2 + 2 + 1 + 30_000);
    }
}
