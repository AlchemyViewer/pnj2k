//! The marker segments of a transcode: the input's, found where they lie,
//! and the output's, which are the input's but for those that say how
//! code-blocks are coded, how many layers there are and where packets are.

use std::ops::Range;

use crate::Error;
use crate::codestream::markers::{
    CAP, COC, COD, CPF, EOC, PLM, PLT, POC, PPM, PPT, PRF, QCC, QCD, RGN, SIZ, SOC, SOD, SOT, TLM,
    is_lengthless,
};
use crate::codestream::{block_style, cap_body, cpf_body};

/// A marker segment: its marker and its bytes in the data, the marker's
/// among them.
#[derive(Clone, Debug)]
pub(super) struct Seg {
    pub(super) marker: u16,
    pub(super) at: Range<usize>,
}

/// A tile-part as the data holds it.
#[derive(Clone, Debug, Default)]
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

/// The marker segments from `pos` up to a marker of `stop`, onto `segs`,
/// and where they end; `None` where the data ends first.
fn segments(
    d: &[u8],
    mut pos: usize,
    stop: &[u16],
    segs: &mut Vec<Seg>,
) -> Result<Option<usize>, Error> {
    loop {
        let Some(m) = u16_at(d, pos) else {
            return Ok(None);
        };
        if stop.contains(&m) {
            return Ok(Some(pos));
        }
        if m < 0xFF30 {
            return Err(invalid("marker", pos));
        }
        // SOC and the reserved markers 0xFF30 to 0xFF3F have no length
        // (T.800 A.4.1, A.1.3).
        let len = if is_lengthless(m) || m == SOC {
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
/// data holds whole, of the codestream that starts at `start` and runs to
/// the end of `d` at most, into `scan`, whose lists it takes again. A
/// parse has checked the headers: what is found here is where they lie.
pub(super) fn scan(d: &[u8], start: usize, scan: &mut Scan) -> Result<(), Error> {
    scan.main.clear();
    let mut pos = segments(d, start, &[SOT, EOC], &mut scan.main)?.ok_or(Error::Truncated)?;
    let mut n = 0;
    while u16_at(d, pos) == Some(SOT) {
        let (Some(tile), Some(psot), Some(&counted)) =
            (u16_at(d, pos + 4), u32_at(d, pos + 6), d.get(pos + 11))
        else {
            break;
        };
        if scan.parts.len() == n {
            scan.parts.push(PartIn::default());
        }
        let part = &mut scan.parts[n];
        part.header.clear();
        let Some(sod) = segments(d, pos + 12, &[SOD], &mut part.header)? else {
            break;
        };
        part.tile = tile;
        part.sot = pos..pos + 12;
        part.counted = counted != 0;
        n += 1;
        if psot == 0 {
            break;
        }
        let end = pos + psot as usize;
        if end < sod + 2 {
            scan.parts.truncate(n);
            return Err(invalid("Psot", pos));
        }
        pos = end;
    }
    scan.parts.truncate(n);
    Ok(())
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
    /// Whether a COD marker segment in its header gives no colour
    /// transform in the output, where the input's gives one its tile's
    /// decode skips.
    pub(super) mct_off: bool,
}

impl PartOut {
    /// Empties it for the input's tile-part `part`, keeping its buffers.
    pub(super) fn clear(&mut self, part: usize) {
        self.part = part;
        self.heads.clear();
        self.head_lens.clear();
        self.body.clear();
        self.lens.clear();
        self.mct_off = false;
    }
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
    /// Whether the main header's COD gives no colour transform in the
    /// output, where the input's gives one that every tile that takes it
    /// skips.
    pub(super) mct_off: bool,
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

/// Begins a marker segment of `marker` at the end of `out`, its length to
/// be given by [`end_segment`]: where it begins.
fn begin_segment(out: &mut Vec<u8>, marker: u16) -> usize {
    let at = out.len();
    out.extend_from_slice(&marker.to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    at
}

/// Ends the marker segment that begins at `at`, the rest of `out`: its
/// length.
fn end_segment(out: &mut [u8], at: usize) {
    let len = (out.len() - at - 2) as u16;
    out[at + 2..at + 4].copy_from_slice(&len.to_be_bytes());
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

/// Units of a series of marker segments ([`put_series`]), one after
/// another, each a packet's length or header that one segment holds whole.
#[derive(Debug, Default)]
struct Units {
    bytes: Vec<u8>,
    /// Where each ends in `bytes`.
    ends: Vec<usize>,
}

impl Units {
    fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
    }

    /// Reserves room for `units` more units of `bytes` bytes together, where
    /// the system may refuse it.
    fn reserve(&mut self, bytes: usize, units: usize) -> Result<(), Error> {
        self.bytes.try_reserve(bytes)?;
        self.ends.try_reserve(units)?;
        Ok(())
    }

    /// Ends the unit whose bytes were put since the last ended.
    fn end(&mut self) {
        self.ends.push(self.bytes.len());
    }

    fn iter(&self) -> impl Iterator<Item = &[u8]> {
        let mut start = 0;
        self.ends.iter().map(move |&end| {
            let unit = &self.bytes[start..end];
            start = end;
            unit
        })
    }
}

/// Writes `units` as a series of marker segments of `marker`, each its
/// index and then whole units, as many as fit (A.7.2 to A.7.5: each ends
/// with a whole packet length or header).
fn put_series(out: &mut Vec<u8>, marker: u16, units: &Units) -> Result<(), Error> {
    // No units, as a tile-part of no packets has, take no segment: one of
    // an index alone is shorter than the least Lplt and Lppt allow.
    if units.ends.is_empty() {
        return Ok(());
    }
    let mut index = 0u8;
    let mut at = begin_segment(out, marker);
    out.push(index);
    let mut held = 0;
    for u in units.iter() {
        if u.len() > MOST {
            return Err(Error::Unsupported(
                "a packet header longer than a marker segment holds",
            ));
        }
        // The unit, and a segment's marker, length and index before it.
        out.try_reserve(u.len() + 5)?;
        if held + u.len() > MOST {
            end_segment(out, at);
            index = index.checked_add(1).ok_or(Error::Unsupported(
                "packet lengths or headers past 256 marker segments",
            ))?;
            at = begin_segment(out, marker);
            out.push(index);
            held = 0;
        }
        out.extend_from_slice(u);
        held += u.len();
    }
    end_segment(out, at);
    Ok(())
}

/// Puts a COD or COC segment for HT code-blocks: its code-block style
/// 0x40 with the input's vertically causal flag, the others meaningless
/// to HT code-blocks (T.814 Table A.3); and COD's layer count as `layers`
/// says, and its colour transform (SGcod's last byte, Table A.17) none
/// where `mct_off` says.
fn put_coding_style(out: &mut Vec<u8>, seg: &[u8], marker: u16, h: &Header, mct_off: bool) {
    let s = out.len();
    out.extend_from_slice(seg);
    let s = &mut out[s..];
    let at = if marker == COD {
        let layers = u16::from_be_bytes([s[6], s[7]]);
        s[6..8].copy_from_slice(&h.layers(layers).to_be_bytes());
        if mct_off {
            s[8] = 0;
        }
        12
    } else {
        // Marker, length, Ccoc, Scoc, then levels, xcb and ycb.
        4 + if h.wide { 2 } else { 1 } + 1 + 3
    };
    s[at] = (s[at] & block_style::VCAUSAL) | block_style::HT;
}

/// Puts a POC segment whose progressions end at no more layers than the
/// output has.
fn put_poc(out: &mut Vec<u8>, seg: &[u8], h: &Header) {
    let s = out.len();
    out.extend_from_slice(seg);
    let s = &mut out[s..];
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

/// What writing the output's marker segments keeps from transcode to
/// transcode, so that it takes no allocation where the codestreams are
/// alike.
#[derive(Debug, Default)]
pub(super) struct Scratch {
    /// Each output tile-part's header, one after another, and where each
    /// ends.
    headers: Vec<u8>,
    header_ends: Vec<usize>,
    /// Each output tile-part's length and its index in its tile.
    psots: Vec<u32>,
    tparts: Vec<u8>,
    /// Each tile's tile-parts in the output, by tile.
    counts: Vec<u32>,
    units: Units,
    /// The output's main header.
    main: Vec<u8>,
}

/// Makes the output's headers, with the changes `h` and `parts` call for,
/// into `s`: the length of the output that [`put`] then writes, or
/// [`Error::OutOfMemory`] where the system refuses the headers' memory.
pub(super) fn prepare(
    d: &[u8],
    scan: &Scan,
    parts: &[PartOut],
    h: &Header,
    s: &mut Scratch,
) -> Result<usize, Error> {
    // Each output tile-part's header, its index in its tile, and its
    // length.
    s.headers.clear();
    s.header_ends.clear();
    s.psots.clear();
    s.tparts.clear();
    s.counts.clear();
    s.header_ends.try_reserve(parts.len())?;
    s.psots.try_reserve(parts.len())?;
    s.tparts.try_reserve(parts.len())?;
    let main_ppm = scan.main_has(PPM);
    for p in parts {
        let input = &scan.parts[p.part];
        let tile = usize::from(input.tile);
        if s.counts.len() <= tile {
            s.counts.try_reserve(tile + 1 - s.counts.len())?;
            s.counts.resize(tile + 1, 0);
        }
        s.tparts.push(s.counts[tile] as u8);
        s.counts[tile] += 1;
        let start = s.headers.len();
        let mut plt = false;
        let copied = input.header.iter().map(|seg| seg.at.len()).sum();
        s.headers.try_reserve(copied)?;
        for seg in &input.header {
            let bytes = &d[seg.at.clone()];
            match seg.marker {
                COD | COC => put_coding_style(&mut s.headers, bytes, seg.marker, h, p.mct_off),
                POC => put_poc(&mut s.headers, bytes, h),
                PLT => plt = true,
                PPT => {}
                _ => s.headers.extend_from_slice(bytes),
            }
        }
        if plt {
            s.units.clear();
            s.units.reserve(5 * p.lens.len(), p.lens.len())?;
            for &l in &p.lens {
                length_bytes(l, &mut s.units.bytes);
                s.units.end();
            }
            put_series(&mut s.headers, PLT, &s.units)?;
        }
        // Packed headers not in PPM go in a PPT series in the header of
        // the tile-part that holds their packets, wherever the input's
        // PPT segments lay: A.7.5 lets them lie in that tile-part's header
        // or an earlier one of the tile.
        if !main_ppm && !p.head_lens.is_empty() {
            s.units.clear();
            s.units.reserve(p.heads.len(), p.head_lens.len())?;
            append_header_units(&p.heads, &p.head_lens, None, &mut s.units);
            put_series(&mut s.headers, PPT, &s.units)?;
        }
        let psot = 12 + s.headers.len() - start + 2 + p.body.len();
        s.psots.push(
            u32::try_from(psot)
                .map_err(|_| Error::Unsupported("a tile-part longer than Psot can say"))?,
        );
        s.header_ends.push(s.headers.len());
    }

    // The main header.
    let out = &mut s.main;
    out.clear();
    out.try_reserve(scan.main.iter().map(|seg| seg.at.len()).sum::<usize>() + 64)?;
    let (mut tlm, mut plm, mut ppm) = (false, false, false);
    for seg in &scan.main {
        let bytes = &d[seg.at.clone()];
        match seg.marker {
            SIZ => {
                let at = out.len();
                out.extend_from_slice(bytes);
                let rsiz = u16::from_be_bytes([out[at + 4], out[at + 5]]);
                // Part 15 in Rsiz, a Part 2 flag kept, and Rsiz's Part 1
                // profile dropped; where the output is its T.814 8.8
                // transcoding (`Kept` or `Exact`) and the profile's number
                // fits, CPF names it (T.814 A.6), as in T.803's HTJ2K
                // codestreams (`Header::cpf`).
                out[at + 4..at + 6].copy_from_slice(&((rsiz & 0x8000) | 0x4000).to_be_bytes());
                put_segment(out, CAP, &cap_body(h.ccap15));
                if let Some(num) = h.cpf {
                    put_segment(out, CPF, &cpf_body(num));
                }
            }
            COD | COC => put_coding_style(out, bytes, seg.marker, h, h.mct_off),
            POC => put_poc(out, bytes, h),
            // One too short for its Stlm, at which a strict parse fails and
            // a lenient one has the headers made again, lists nothing.
            TLM if bytes.len() > 5 && !std::mem::replace(&mut tlm, true) => {
                write_tlm(out, bytes[5] >> 4 & 3, scan, parts, &s.psots)?;
            }
            PLM if !std::mem::replace(&mut plm, true) => write_plm(out, parts, &mut s.units)?,
            PPM if !std::mem::replace(&mut ppm, true) => {
                s.units.clear();
                let heads = parts.iter().map(|p| p.heads.len() + 4).sum();
                let units = parts.iter().map(|p| p.head_lens.len().max(1)).sum();
                s.units.reserve(heads, units)?;
                for p in parts {
                    let nppm = p.heads.len();
                    append_header_units(&p.heads, &p.head_lens, Some(nppm), &mut s.units);
                }
                put_series(out, PPM, &s.units)?;
            }
            // Written once, above, from what the output holds. PRF names a
            // profile of Part 1 alone, beside an Rsiz of 4095 (T.800 Table
            // A.10), and the output's Rsiz no longer says 4095, nor are its
            // code-blocks Part 1's: it goes, and its number to CPF where
            // CPF is written. (A.5.3's range of Rsiz without PRF, 0x0000 to
            // 0x0FFE, does not reach the output's 0x4000.) A CPF the input
            // carried would be a second (T.814 A.6 allows one) and need not
            // name the output. A CAP the input carried, of Part 15 alone (a
            // parse refuses any other part's), is the output's own, written
            // after SIZ, whose Ccap15 says what its HT code-blocks need.
            TLM | PLM | PPM | PRF | CPF | CAP => {}
            _ => out.extend_from_slice(bytes),
        }
    }
    let parts_bytes: usize = s.psots.iter().map(|&p| p as usize).sum();
    Ok(s.main.len() + parts_bytes + 2)
}

/// Writes the output [`prepare`] made the headers of into `s`: its main
/// header, each tile-part's header and packets, and EOC, in the room
/// `prepare` said it takes, which `out` must have.
pub(super) fn put(d: &[u8], scan: &Scan, parts: &[PartOut], s: &Scratch, out: &mut Vec<u8>) {
    out.extend_from_slice(&s.main);
    let mut start = 0;
    for (i, p) in parts.iter().enumerate() {
        let input = &scan.parts[p.part];
        let at = out.len();
        out.extend_from_slice(&d[input.sot.clone()]);
        out[at + 6..at + 10].copy_from_slice(&s.psots[i].to_be_bytes());
        out[at + 10] = s.tparts[i];
        if input.counted {
            out[at + 11] = u8::try_from(s.counts[usize::from(input.tile)]).unwrap_or(0);
        }
        let end = s.header_ends[i];
        out.extend_from_slice(&s.headers[start..end]);
        start = end;
        out.extend_from_slice(&SOD.to_be_bytes());
        out.extend_from_slice(&p.body);
    }
    out.extend_from_slice(&EOC.to_be_bytes());
}

/// A tile-part's packet headers as units of a PPM or PPT series, each
/// whole, onto `units`; for PPM, its Nppm before the first.
fn append_header_units(heads: &[u8], lens: &[u32], nppm: Option<usize>, units: &mut Units) {
    if let Some(n) = nppm {
        units.bytes.extend_from_slice(&(n as u32).to_be_bytes());
    }
    let mut at = 0usize;
    for &l in lens {
        units.bytes.extend_from_slice(&heads[at..at + l as usize]);
        units.end();
        at += l as usize;
    }
    // A tile-part of no packets has its Nppm of 0 alone.
    if nppm.is_some() && lens.is_empty() {
        units.end();
    }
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
    let tile = |i: usize| scan.parts[parts[i].part].tile;
    let in_order = (0..parts.len()).all(|i| usize::from(tile(i)) == i);
    let st = match st {
        0 if in_order => 0,
        0 | 1 if (0..parts.len()).all(|i| tile(i) < 255) => 1,
        _ => 2,
    };
    let per = ((65_535 - 4) / (usize::from(st) + 4)).max(1);
    out.try_reserve(parts.len() * (usize::from(st) + 4) + 6 * (parts.len() / per + 1))?;
    let mut first = 0;
    while first < parts.len() {
        let z = u8::try_from(first / per)
            .map_err(|_| Error::Unsupported("tile-part lengths past 256 TLM segments"))?;
        let at = begin_segment(out, TLM);
        out.extend_from_slice(&[z, st << 4 | 1 << 6]);
        let last = (first + per).min(parts.len());
        for (i, psot) in psots.iter().enumerate().take(last).skip(first) {
            let t = tile(i);
            match st {
                1 => out.push(t as u8),
                2 => out.extend_from_slice(&t.to_be_bytes()),
                _ => {}
            }
            out.extend_from_slice(&psot.to_be_bytes());
        }
        end_segment(out, at);
        first = last;
    }
    Ok(())
}

/// PLM over the output's tile-parts: each its Nplm and its packets'
/// lengths. A tile-part whose lengths take more than Nplm's 255 bytes
/// cannot be listed, and A.7.2 then forbids PLM.
fn write_plm(out: &mut Vec<u8>, parts: &[PartOut], units: &mut Units) -> Result<(), Error> {
    units.clear();
    let bytes = parts.iter().map(|p| 1 + 5 * p.lens.len()).sum();
    let count = parts.iter().map(|p| p.lens.len().max(1)).sum();
    units.reserve(bytes, count)?;
    for p in parts {
        // Each length a unit, the first with Nplm before it, which counts
        // the bytes of them all; Nplm alone where the part has none.
        let nplm = units.bytes.len();
        units.bytes.push(0);
        for &l in &p.lens {
            length_bytes(l, &mut units.bytes);
            units.end();
        }
        if p.lens.is_empty() {
            units.end();
        }
        units.bytes[nplm] = u8::try_from(units.bytes.len() - nplm - 1)
            .map_err(|_| Error::Unsupported("a tile-part whose packet lengths PLM cannot list"))?;
    }
    put_series(out, PLM, units)
}

/// Whether a functional marker segment, or PPT, lies in a tile-part header
/// (T.814 A.3.5's heterogeneous codestream).
pub(super) fn heterogeneous(scan: &Scan) -> bool {
    [COD, COC, RGN, QCD, QCC, POC, PPT]
        .iter()
        .any(|&m| scan.any_part_has(m))
}

/// Whether a header of the input's tile-parts `parts` holds a COD marker
/// segment: whether their tile has a COD of its own.
pub(super) fn has_own_cod(scan: &Scan, parts: &[usize]) -> bool {
    parts
        .iter()
        .any(|&i| scan.parts[i].header.iter().any(|s| s.marker == COD))
}

/// Whether an RGN marker segment lies anywhere.
pub(super) fn has_rgn(scan: &Scan) -> bool {
    scan.main_has(RGN) || scan.any_part_has(RGN)
}

/// The largest region-of-interest shift (SPrgn) of any RGN marker segment
/// in the data, each of which the output copies, or 0 where there is none.
/// SPrgn is a segment's last byte (T.800 A.6.3); a parse has checked its
/// length.
pub(super) fn widest_rgn(d: &[u8], scan: &Scan) -> u8 {
    let parts = scan.parts.iter().flat_map(|p| &p.header);
    scan.main
        .iter()
        .chain(parts)
        .filter(|s| s.marker == RGN)
        .map(|s| d[s.at.end - 1])
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::write;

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

    /// A TLM marker segment too short to hold its Stlm, which no parse lets
    /// through to here unrepaired, is left out, and not read past its end.
    #[test]
    fn a_tlm_too_short_for_its_stlm_is_left_out() {
        for tlm in [&[][..], &[0]] {
            let mut d = SOC.to_be_bytes().to_vec();
            put_segment(&mut d, SIZ, &[0; 38]);
            put_segment(&mut d, TLM, tlm);
            d.extend_from_slice(&EOC.to_be_bytes());
            let mut found = Scan::default();
            scan(&d, 0, &mut found).unwrap();
            assert!(found.main_has(TLM));
            let h = Header {
                ccap15: 0,
                cpf: None,
                one_layer: true,
                held: 1,
                wide: false,
                mct_off: false,
            };
            let mut s = Scratch::default();
            let len = prepare(&d, &found, &[], &h, &mut s).unwrap();
            let mut out = Vec::new();
            put(&d, &found, &[], &s, &mut out);
            assert_eq!(out.len(), len);
            scan(&out, 0, &mut found).unwrap();
            assert!(found.main_has(CAP) && !found.main_has(TLM));
        }
    }

    /// A series ends each segment with a whole unit and numbers them.
    #[test]
    fn a_series_ends_segments_on_whole_units() {
        let mut units = Units::default();
        for i in 0..3u8 {
            units.bytes.extend(std::iter::repeat_n(i, 30_000));
            units.end();
        }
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

    /// The segments of `marker` from `at`, read as T.800 A.7 has them: each
    /// no longer than its length field allows, holding a parameter past
    /// its index, and indexed one past the last from 0. Their parameters
    /// one after another, where each segment's end falls among them, and
    /// where the series ends.
    fn read_series(bytes: &[u8], mut at: usize, marker: u16) -> (Vec<u8>, Vec<usize>, usize) {
        let (mut params, mut ends) = (Vec::new(), Vec::new());
        while u16_at(bytes, at) == Some(marker) {
            let len = usize::from(u16_at(bytes, at + 2).unwrap());
            assert!(len >= 4, "{marker:#x}: a segment of {len}");
            assert_eq!(usize::from(bytes[at + 4]), ends.len(), "{marker:#x}");
            params.extend_from_slice(&bytes[at + 5..at + 2 + len]);
            ends.push(params.len());
            at += 2 + len;
        }
        (params, ends, at)
    }

    /// Packet lengths of seven bits a byte (Table A.36), `count` of them
    /// from `at`, and where each ends.
    fn lengths_at(params: &[u8], at: &mut usize, count: usize) -> (Vec<u32>, Vec<usize>) {
        let (mut lens, mut ends) = (Vec::new(), Vec::new());
        while lens.len() < count {
            let mut l = 0u32;
            loop {
                let b = params[*at];
                *at += 1;
                l = l << 7 | u32::from(b & 0x7F);
                if b & 0x80 == 0 {
                    break;
                }
            }
            lens.push(l);
            ends.push(*at);
        }
        (lens, ends)
    }

    /// Asserts that every segment ends where a whole unit does (A.7.2 to
    /// A.7.5).
    fn whole(segment_ends: &[usize], unit_ends: &[usize], what: &str) {
        for e in segment_ends {
            assert!(unit_ends.contains(e), "{what}: a segment ends at {e}");
        }
    }

    /// Packet lengths of every size Table A.36 gives, a few and many.
    fn length_cases() -> Vec<Vec<u32>> {
        let mut s = 7u32;
        let mut next = move |most: u32| {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (s >> 8) % most
        };
        vec![
            vec![0, 1, 127, 128, 16_383, 16_384, 2_097_152, u32::MAX],
            (0..22_000).map(|_| 16_384 + next(1 << 20)).collect(),
            (0..45_000).map(|_| next(1 << 15)).collect(),
        ]
    }

    /// Packet headers of `count` bytes in all, of up to `most` each.
    fn header_case(count: usize, most: u32, seed: u32) -> (Vec<u8>, Vec<u32>) {
        let mut s = seed;
        let mut heads = Vec::new();
        let mut total = 0usize;
        while total < count {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let h = 1 + (s >> 8) % most;
            heads.push(h);
            total += h as usize;
        }
        let packed = (0..total).map(|i| (i * 7 % 251) as u8).collect();
        (packed, heads)
    }

    /// The transcoder's PLT and PPT series and the encoder's
    /// ([`write::tile_header`]) write the same packet lengths and headers
    /// for the same packets, every segment ending with a whole one, and the
    /// same bytes where one segment holds them; where more do, each splits
    /// them where it may.
    #[test]
    fn plt_and_ppt_series_agree_with_the_encoders() {
        for lens in length_cases() {
            let mut units = Units::default();
            for &l in &lens {
                length_bytes(l, &mut units.bytes);
                units.end();
            }
            let mut ours = Vec::new();
            put_series(&mut ours, PLT, &units).unwrap();
            let mut theirs = Vec::new();
            write::tile_header(&mut theirs, (0, 0, 1), None, Some(&lens), 0).unwrap();
            let mut got = Vec::new();
            for (bytes, at) in [(&ours, 0), (&theirs, 12)] {
                let (params, ends, end) = read_series(bytes, at, PLT);
                assert_eq!(end, bytes.len() - if at == 0 { 0 } else { 2 });
                let (decoded, unit_ends) = lengths_at(&params, &mut 0, lens.len());
                whole(&ends, &unit_ends, "PLT");
                got.push((decoded, ends.len()));
            }
            assert_eq!(got[0].0, lens);
            assert_eq!(got[1].0, lens);
            // The long series take two segments and more from each.
            assert_eq!(got[0].1 > 1, lens.len() > 20_000);
            assert_eq!(got[1].1 > 1, lens.len() > 20_000);
            if got[0].1 == 1 && got[1].1 == 1 {
                assert_eq!(ours, theirs[12..theirs.len() - 2]);
            }
        }
        for (count, most) in [(300, 40), (150_000, 900), (200_000, 30_000)] {
            let (packed, heads) = header_case(count, most, count as u32);
            let mut units = Units::default();
            append_header_units(&packed, &heads, None, &mut units);
            let mut ours = Vec::new();
            put_series(&mut ours, PPT, &units).unwrap();
            let mut theirs = Vec::new();
            write::tile_header(&mut theirs, (0, 0, 1), Some((&packed, &heads)), None, 0).unwrap();
            let header_ends: Vec<usize> = heads
                .iter()
                .scan(0, |at, &h| {
                    *at += h as usize;
                    Some(*at)
                })
                .collect();
            let mut segments = Vec::new();
            for (bytes, at) in [(&ours, 0), (&theirs, 12)] {
                let (params, ends, _) = read_series(bytes, at, PPT);
                assert!(params == packed, "PPT of {count}");
                whole(&ends, &header_ends, "PPT");
                segments.push(ends.len());
            }
            assert!(count < 65_000 || segments.iter().all(|&n| n > 1));
            if segments == [1, 1] {
                assert_eq!(ours, theirs[12..theirs.len() - 2]);
            }
        }
    }

    /// The transcoder's PLM and PPM series and the encoder's
    /// ([`write::plm`], [`write::ppm`]) list the same tile-parts' packet
    /// lengths and headers, every segment ending with a whole one, and in
    /// the same bytes where one segment holds them.
    #[test]
    fn plm_and_ppm_series_agree_with_the_encoders() {
        for (parts, per) in [(3, 5), (40, 60), (700, 70)] {
            let mut s = parts as u32;
            let mut outs = Vec::new();
            let mut lists = Vec::new();
            let mut packed = Vec::new();
            let mut heads = Vec::new();
            let mut counts = Vec::new();
            for p in 0..parts {
                // A tile-part of no packets among them.
                let n = if p == 1 { 0 } else { per };
                let lens: Vec<u32> = (0..n)
                    .map(|_| {
                        s = s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                        (s >> 8) % 20_000
                    })
                    .collect();
                let (bytes, hs) = if n == 0 {
                    (Vec::new(), Vec::new())
                } else {
                    let (b, mut h) = header_case(n * 30, 60, s);
                    h.truncate(n);
                    let total = h.iter().map(|&h| h as usize).sum();
                    (b[..total].to_vec(), h)
                };
                counts.push(hs.len() as u32);
                heads.extend_from_slice(&hs);
                outs.push(PartOut {
                    part: p,
                    heads: bytes.clone(),
                    head_lens: hs,
                    body: Vec::new(),
                    lens: lens.clone(),
                    mct_off: false,
                });
                packed.extend_from_slice(&bytes);
                lists.push(lens);
            }
            // PLM.
            let mut ours = Vec::new();
            write_plm(&mut ours, &outs, &mut Units::default()).unwrap();
            let mut theirs = Vec::new();
            write::plm(&mut theirs, &lists).unwrap();
            let mut segments = Vec::new();
            for bytes in [&ours, &theirs] {
                let (params, ends, end) = read_series(bytes, 0, PLM);
                assert_eq!(end, bytes.len());
                let (mut at, mut unit_ends) = (0, Vec::new());
                for lens in &lists {
                    let nplm = usize::from(params[at]);
                    at += 1;
                    let from = at;
                    let (got, e) = lengths_at(&params, &mut at, lens.len());
                    assert_eq!(got, *lens, "PLM of {parts} tile-parts");
                    assert_eq!(at - from, nplm);
                    unit_ends.extend(e);
                    if lens.is_empty() {
                        unit_ends.push(at);
                    }
                }
                assert_eq!(at, params.len());
                whole(&ends, &unit_ends, "PLM");
                segments.push(ends.len());
            }
            assert!(parts < 700 || segments.iter().all(|&n| n > 1));
            if segments == [1, 1] {
                assert_eq!(ours, theirs);
            }
            // PPM.
            let mut units = Units::default();
            for p in &outs {
                append_header_units(&p.heads, &p.head_lens, Some(p.heads.len()), &mut units);
            }
            let mut ours = Vec::new();
            put_series(&mut ours, PPM, &units).unwrap();
            let mut theirs = Vec::new();
            write::ppm(&mut theirs, &packed, &heads, &counts).unwrap();
            let mut segments = Vec::new();
            for bytes in [&ours, &theirs] {
                let (params, ends, end) = read_series(bytes, 0, PPM);
                assert_eq!(end, bytes.len());
                let (mut at, mut unit_ends) = (0, Vec::new());
                for p in &outs {
                    let nppm = u32_at(&params, at).unwrap() as usize;
                    at += 4;
                    assert_eq!(nppm, p.heads.len());
                    assert!(
                        params[at..at + nppm] == p.heads,
                        "PPM of {parts} tile-parts"
                    );
                    let mut h_at = at;
                    for &h in &p.head_lens {
                        h_at += h as usize;
                        unit_ends.push(h_at);
                    }
                    if p.head_lens.is_empty() {
                        unit_ends.push(at);
                    }
                    at += nppm;
                }
                assert_eq!(at, params.len());
                whole(&ends, &unit_ends, "PPM");
                segments.push(ends.len());
            }
            assert!(parts < 700 || segments.iter().all(|&n| n > 1));
            if segments == [1, 1] {
                assert_eq!(ours, theirs);
            }
        }
    }
}
