//! A walk over a codestream's marker segments, for what `info` reports
//! beyond the library's summary: which markers the headers hold, the
//! code-block style, precincts, quantisation, packet markers and each
//! component's decomposition levels in the main header.
//!
//! It runs only on data the library has parsed, reads every byte through a
//! bounds check, steps over the codes 0xFF30 to 0xFF3F, which carry no
//! segment (T.800 A.1.3), and follows the lengths the headers give. It
//! stops where they lead to no marker, and says at which byte
//! ([`Scan::stopped`]): the library reads on past such damage, searching
//! for the next marker, and its warnings say how, so the walk's counts are
//! of what lies before that byte. A tile-part header segment that runs past
//! its tile-part ends the header there, as the library ends it; one that
//! cannot be read ends the walk's reading of the header; either way the
//! walk goes on at the next tile-part, as the library does.

use std::ops::Range;

const SOC: u16 = 0xFF4F;
const COD: u16 = 0xFF52;
const COC: u16 = 0xFF53;
const QCD: u16 = 0xFF5C;
const SOT: u16 = 0xFF90;
const SOD: u16 = 0xFF93;
const EOC: u16 = 0xFFD9;

/// The first twelve bytes of a JP2 file: its signature box.
const JP2_SIGNATURE: &[u8; 12] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";

/// The code-block style flags (T.800 Table A.19), by bit, with the names
/// `info` gives them.
pub(crate) const BLOCK_STYLES: [(u8, &str); 7] = [
    (0x01, "bypass"),
    (0x02, "reset"),
    (0x04, "termall"),
    (0x08, "vcausal"),
    (0x10, "pterm"),
    (0x20, "segmark"),
    (0x40, "ht"),
];

/// A coding style (COD or COC) as far as `info` reports it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Style {
    /// Decomposition levels.
    pub(crate) levels: u8,
    /// The code-block style flags.
    #[expect(
        clippy::struct_field_names,
        reason = "`block style` is the standard's name for these flags of a coding style"
    )]
    pub(crate) block_style: u8,
    /// Each resolution's precinct size as exponents (width, height),
    /// lowest resolution first; empty where precincts are maximal.
    pub(crate) precincts: Vec<(u8, u8)>,
}

/// The main header's quantisation (QCD).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Quantisation {
    /// 0 none, 1 scalar derived, 2 scalar expounded.
    pub(crate) style: u8,
    /// Guard bits.
    pub(crate) guard_bits: u8,
}

/// What the walk found.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    /// Every marker the main and tile-part headers hold, in the order each
    /// first appears, with how many times it appears.
    pub(crate) markers: Vec<(u16, u32)>,
    /// Tile-parts found.
    pub(crate) tile_parts: u32,
    /// The main header's coding style.
    pub(crate) cod: Option<Style>,
    /// The main header's coding style for each component, COC over COD.
    pub(crate) component_styles: Vec<Option<Style>>,
    /// The main header's quantisation.
    pub(crate) quantisation: Option<Quantisation>,
    /// Whether any coding style, main or tile, puts SOP markers before
    /// packets.
    pub(crate) sop: bool,
    /// Whether any coding style puts EPH markers after packet headers.
    pub(crate) eph: bool,
    /// Where the walk stopped with data left, a byte of the file: the
    /// lengths led there to bytes that are not a marker it can read on
    /// from. `None` where it reached the EOC marker or the end of the data.
    pub(crate) stopped: Option<usize>,
}

impl Scan {
    fn count(&mut self, marker: u16) {
        match self.markers.iter_mut().find(|(m, _)| *m == marker) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => self.markers.push((marker, 1)),
        }
    }

    /// Reads a main header marker segment's body.
    fn main_segment(&mut self, marker: u16, body: &[u8], components: usize) {
        match marker {
            COD => {
                if let Some(style) = self.cod_segment(body) {
                    for s in &mut self.component_styles {
                        // A COC holds whether or not it comes first.
                        if s.is_none() {
                            *s = Some(style.clone());
                        }
                    }
                    self.cod = Some(style);
                }
            }
            COC => {
                // The component index takes two bytes past 256 components.
                let wide = components > 256;
                let (index, rest) = if wide {
                    (u16_at(body, 0).map(usize::from), body.get(2..))
                } else {
                    (body.first().map(|&c| usize::from(c)), body.get(1..))
                };
                let (Some(index), Some(rest)) = (index, rest) else {
                    return;
                };
                let Some((&scoc, spcoc)) = rest.split_first() else {
                    return;
                };
                if let (Some(style), Some(slot)) = (
                    parse_style(scoc & 1 != 0, spcoc),
                    self.component_styles.get_mut(index),
                ) {
                    *slot = Some(style);
                }
            }
            QCD => {
                if let Some(&sqcd) = body.first() {
                    self.quantisation = Some(Quantisation {
                        style: sqcd & 0x1F,
                        guard_bits: sqcd >> 5,
                    });
                }
            }
            _ => {}
        }
    }

    /// Reads a COD body, noting its packet markers.
    fn cod_segment(&mut self, body: &[u8]) -> Option<Style> {
        let scod = *body.first()?;
        self.sop |= scod & 0x02 != 0;
        self.eph |= scod & 0x04 != 0;
        parse_style(scod & 1 != 0, body.get(5..)?)
    }
}

/// Reads SPcod or SPcoc: levels, code-block size, style, wavelet, then the
/// precincts where `custom` says they follow.
fn parse_style(custom: bool, sp: &[u8]) -> Option<Style> {
    let levels = *sp.first()?;
    let block_style = *sp.get(3)?;
    let precincts = if custom {
        let count = usize::from(levels) + 1;
        sp.get(5..5 + count)?
            .iter()
            .map(|&p| (p & 0x0F, p >> 4))
            .collect()
    } else {
        Vec::new()
    };
    Some(Style {
        levels,
        block_style,
        precincts,
    })
}

/// Walks the codestream in `data`, a raw codestream or a JP2 file, whose
/// image has `components` components.
pub(crate) fn scan(data: &[u8], components: usize) -> Scan {
    let mut s = Scan {
        component_styles: vec![None; components],
        ..Scan::default()
    };
    if let Some(range) = codestream_range(data)
        && let Some(d) = data.get(range.clone())
        && let Err(at) = walk(d, components, &mut s)
    {
        s.stopped = Some(range.start + at);
    }
    s
}

/// Walks the codestream `d` into `s`, failing with where it stopped with
/// data left: where a length, or a tile-part's, leads to bytes that are not
/// a marker, or a marker segment's length is below 2. Data that runs out
/// ends the walk without failing.
fn walk(d: &[u8], components: usize, s: &mut Scan) -> Result<(), usize> {
    if u16_at(d, 0) != Some(SOC) {
        return Err(0);
    }
    s.count(SOC);
    let mut pos = 2;
    // The main header, up to the first tile-part.
    loop {
        let Some(marker) = u16_at(d, pos) else {
            return Ok(());
        };
        match marker {
            SOT => break,
            EOC => {
                s.count(EOC);
                return Ok(());
            }
            _ if lengthless(marker) => {
                s.count(marker);
                pos += 2;
                continue;
            }
            _ => {}
        }
        let Some((body, next)) = segment(d, pos) else {
            return if runs_out(d, pos) { Ok(()) } else { Err(pos) };
        };
        s.count(marker);
        s.main_segment(marker, body, components);
        pos = next;
    }
    // Tile-parts, each followed to the next by its length.
    loop {
        let sot = pos;
        match u16_at(d, pos) {
            Some(SOT) => {}
            Some(EOC) => {
                s.count(EOC);
                return Ok(());
            }
            // The data ends where the next tile-part would begin.
            None => return Ok(()),
            Some(_) => return Err(pos),
        }
        let Some((body, next)) = segment(d, pos) else {
            return if runs_out(d, pos) { Ok(()) } else { Err(pos) };
        };
        let psot = u32_at(body, 2).ok_or(pos)?;
        s.count(SOT);
        s.tile_parts = s.tile_parts.saturating_add(1);
        pos = next;
        // Psot counts from the SOT marker's first byte (T.800 A.4.2); a
        // length of zero runs to the end of the data.
        let end = match psot {
            0 => d.len(),
            p => usize::try_from(p)
                .ok()
                .and_then(|p| sot.checked_add(p))
                .ok_or(sot)?,
        };
        // The tile-part's header, no further than the tile-part: a header
        // that runs past its length ends there, as the library ends it, so
        // that tile-parts whose lengths overlap are each walked through
        // their own bytes and no segment is read once for every tile-part
        // before it.
        while pos < end {
            let Some(marker) = u16_at(d, pos) else {
                return Ok(());
            };
            if marker == SOD {
                s.count(SOD);
                break;
            }
            if lengthless(marker) {
                s.count(marker);
                pos += 2;
                continue;
            }
            let Some((body, next)) = segment(d, pos).filter(|&(_, next)| next <= end) else {
                break;
            };
            s.count(marker);
            if marker == COD {
                let _ = s.cod_segment(body);
            }
            pos = next;
        }
        if psot == 0 {
            // The last tile-part, running to the EOC marker at the end.
            if d.ends_with(&EOC.to_be_bytes()) {
                s.count(EOC);
            }
            return Ok(());
        }
        pos = end;
    }
}

/// Whether the marker segment at `pos` runs past the end of the data, as
/// one cut short does: its length leads past `d`, or `d` ends inside it.
fn runs_out(d: &[u8], pos: usize) -> bool {
    u16_at(d, pos).is_some_and(|marker| marker >= 0xFF01)
        && u16_at(d, pos + 2).is_none_or(|len| len >= 2 && pos + 2 + usize::from(len) > d.len())
}

/// Whether `marker` is one of the codes 0xFF30 to 0xFF3F, which carry no
/// segment and are skipped (T.800 A.1.3).
fn lengthless(marker: u16) -> bool {
    (0xFF30..=0xFF3F).contains(&marker)
}

/// The marker segment at `pos`: its body and where the next marker starts,
/// or `None` where the marker takes no length or its length leads past
/// the data.
fn segment(d: &[u8], pos: usize) -> Option<(&[u8], usize)> {
    let marker = u16_at(d, pos)?;
    if marker < 0xFF01 || lengthless(marker) {
        return None;
    }
    let len = usize::from(u16_at(d, pos + 2)?);
    if len < 2 {
        return None;
    }
    let end = pos + 2 + len;
    Some((d.get(pos + 4..end)?, end))
}

/// Where the codestream lies in `data`: all of it for a raw codestream,
/// the first codestream box's contents for a JP2 file.
fn codestream_range(data: &[u8]) -> Option<Range<usize>> {
    if !data.starts_with(JP2_SIGNATURE) {
        return Some(0..data.len());
    }
    let mut pos = 0usize;
    while pos < data.len() {
        let len = u32_at(data, pos)?;
        let kind = data.get(pos + 4..pos + 8)?;
        let (start, end) = match len {
            0 => (pos + 8, data.len()),
            1 => {
                let xl = usize::try_from(u64_at(data, pos + 8)?).ok()?;
                if xl < 16 {
                    return None;
                }
                (pos + 16, pos.checked_add(xl)?.min(data.len()))
            }
            2..=7 => return None,
            l => (pos + 8, pos.checked_add(l as usize)?.min(data.len())),
        };
        if start > end {
            return None;
        }
        if kind == b"jp2c" {
            return Some(start..end);
        }
        pos = end;
    }
    None
}

/// The marker's name, or its code where it has none here.
pub(crate) fn marker_name(code: u16) -> String {
    let name = match code {
        0xFF4F => "SOC",
        0xFF50 => "CAP",
        0xFF51 => "SIZ",
        0xFF52 => "COD",
        0xFF53 => "COC",
        0xFF55 => "TLM",
        0xFF56 => "PRF",
        0xFF57 => "PLM",
        0xFF58 => "PLT",
        0xFF59 => "CPF",
        0xFF5C => "QCD",
        0xFF5D => "QCC",
        0xFF5E => "RGN",
        0xFF5F => "POC",
        0xFF60 => "PPM",
        0xFF61 => "PPT",
        0xFF63 => "CRG",
        0xFF64 => "COM",
        0xFF90 => "SOT",
        0xFF91 => "SOP",
        0xFF92 => "EPH",
        0xFF93 => "SOD",
        0xFFD9 => "EOC",
        _ => return format!("0x{code:04X}"),
    };
    name.to_owned()
}

fn u16_at(d: &[u8], pos: usize) -> Option<u16> {
    let b = d.get(pos..pos.checked_add(2)?)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn u32_at(d: &[u8], pos: usize) -> Option<u32> {
    let b = d.get(pos..pos.checked_add(4)?)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64_at(d: &[u8], pos: usize) -> Option<u64> {
    let b = d.get(pos..pos.checked_add(8)?)?;
    let mut a = [0; 8];
    a.copy_from_slice(b);
    Some(u64::from_be_bytes(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny codestream: an 8x8 greyscale image whose packets are all empty,
    /// so that it decodes to mid-grey.
    fn tiny_codestream() -> Vec<u8> {
        let mut b = vec![0xFF, 0x4F];
        // SIZ: 8x8, one tile, one 8-bit unsigned component.
        b.extend_from_slice(&[0xFF, 0x51, 0, 41, 0, 0]);
        for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&[0, 1, 7, 1, 1]);
        // COD: LRCP, one layer, one level, 64x64 code-blocks, 5/3.
        b.extend_from_slice(&[0xFF, 0x52, 0, 12, 0, 0, 0, 1, 0, 1, 4, 4, 0, 1]);
        // QCD: no quantisation, one guard bit.
        b.extend_from_slice(&[0xFF, 0x5C, 0, 7, 0x20, 8 << 3, 9 << 3, 9 << 3, 10 << 3]);
        // One tile-part holding two empty packets.
        b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 16, 0, 1]);
        b.extend_from_slice(&[0xFF, 0x93, 0, 0, 0xFF, 0xD9]);
        b
    }

    /// No input makes the walk panic: every prefix of a codestream with a
    /// tile-part, and every byte of it changed.
    #[test]
    fn the_walk_survives_any_damage() {
        let base = tiny_codestream();
        for n in 0..=base.len() {
            let _ = scan(&base[..n], 1);
        }
        for i in 0..base.len() {
            for v in [0x00, 0x01, 0x7F, 0xFF] {
                let mut d = base.clone();
                d[i] = v;
                let _ = scan(&d, 1);
                let _ = scan(&d, 300);
            }
        }
    }

    /// Codes 0xFF30 to 0xFF3F carry no segment (T.800 A.1.3), so the walk
    /// steps over each, in a main header and in a tile-part header, to the
    /// markers after it.
    #[test]
    fn markers_without_segments_are_stepped_over() {
        let base = tiny_codestream();
        let (sot, sod) = (base.len() - 18, base.len() - 6);
        let mut d = base.clone();
        // Before the tile-part's SOD, its length counting the marker.
        d.splice(sod..sod, [0xFF, 0x3F]);
        d[sot + 6..sot + 10].copy_from_slice(&18u32.to_be_bytes());
        // Before the main header's COD.
        d.splice(45..45, [0xFF, 0x30]);
        let s = scan(&d, 1);
        let names: Vec<String> = s.markers.iter().map(|&(m, _)| marker_name(m)).collect();
        assert_eq!(
            names,
            [
                "SOC", "SIZ", "0xFF30", "COD", "QCD", "SOT", "0xFF3F", "SOD", "EOC"
            ]
        );
        assert_eq!(s.tile_parts, 1);
        assert_eq!(s.cod.map(|c| c.levels), Some(1));
    }

    /// Tile-parts whose lengths end before their headers do, each header
    /// running on through every tile-part after it, are walked through
    /// their own bytes: every segment is read once, not once for each
    /// tile-part before it.
    #[test]
    fn overlapping_tile_parts_are_walked_once() {
        const COM: u16 = 0xFF64;
        let base = tiny_codestream();
        let main = &base[..base.len() - 18];
        for repeats in [1000u32, 2000, 4000] {
            let mut d = main.to_vec();
            for _ in 0..repeats {
                // An SOT whose tile-part ends with the comment after it,
                // and no SOD before the next.
                d.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 18, 0, 0]);
                d.extend_from_slice(&[0xFF, 0x64, 0, 4, 0, 1]);
            }
            d.extend_from_slice(&[0xFF, 0x93, 0xFF, 0xD9]);
            let s = scan(&d, 1);
            let count = |code: u16| {
                s.markers
                    .iter()
                    .find(|&&(m, _)| m == code)
                    .map_or(0, |&(_, n)| n)
            };
            assert_eq!(s.tile_parts, repeats);
            assert_eq!(count(SOT), repeats);
            assert_eq!(count(COM), repeats, "{repeats} tile-parts");
        }
    }

    /// A tile-part header segment that runs past its tile-part ends the
    /// header there, and the walk goes on at the next tile-part.
    #[test]
    fn a_header_ends_with_its_tile_part() {
        let base = tiny_codestream();
        let sot = base.len() - 18;
        let mut d = base[..sot].to_vec();
        // A tile-part of 16 bytes whose comment claims four more.
        d.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 16, 0, 0]);
        d.extend_from_slice(&[0xFF, 0x64, 0, 6]);
        d.extend_from_slice(&base[sot..]);
        let s = scan(&d, 1);
        let names: Vec<String> = s.markers.iter().map(|&(m, _)| marker_name(m)).collect();
        assert_eq!(names, ["SOC", "SIZ", "COD", "QCD", "SOT", "SOD", "EOC"]);
        assert_eq!(s.tile_parts, 2);
    }

    /// The count of tile-parts stops at the most it holds, as each
    /// marker's does.
    #[test]
    fn the_count_of_tile_parts_saturates() {
        let mut s = Scan {
            tile_parts: u32::MAX,
            component_styles: vec![None],
            ..Scan::default()
        };
        walk(&tiny_codestream(), 1, &mut s).unwrap();
        assert_eq!(s.tile_parts, u32::MAX);
    }

    /// A tile-part length that leads to no marker stops the walk there,
    /// and the scan says where, in the file's bytes; a codestream cut short
    /// does not stop it.
    #[test]
    fn a_walk_says_where_it_stopped() {
        let base = tiny_codestream();
        let sot = base.len() - 18;
        let mut d = base.clone();
        // A tile-part whose length is three bytes too long, ending inside
        // the SOT marker segment of a tile-part after it.
        d[sot + 9] += 3;
        d.splice(
            base.len() - 2..base.len() - 2,
            base[sot..base.len() - 2].to_vec(),
        );
        let s = scan(&d, 1);
        assert_eq!((s.tile_parts, s.stopped), (1, Some(sot + 19)));
        // In a JP2 file, at the same byte of its codestream box's contents.
        let mut jp2 = JP2_SIGNATURE.to_vec();
        jp2.extend_from_slice(&((d.len() + 8) as u32).to_be_bytes());
        jp2.extend_from_slice(b"jp2c");
        jp2.extend_from_slice(&d);
        assert_eq!(scan(&jp2, 1).stopped, Some(12 + 8 + sot + 19));
        for n in sot..=base.len() {
            assert_eq!(scan(&base[..n], 1).stopped, None, "{n} bytes");
        }
        assert_eq!(scan(&base, 1).stopped, None);
    }

    #[test]
    fn the_sample_holds_its_markers() {
        let s = scan(&tiny_codestream(), 1);
        let names: Vec<String> = s.markers.iter().map(|&(m, _)| marker_name(m)).collect();
        assert_eq!(names, ["SOC", "SIZ", "COD", "QCD", "SOT", "SOD", "EOC"]);
        assert_eq!(s.tile_parts, 1);
        assert_eq!(s.cod.map(|c| c.levels), Some(1));
        assert_eq!(s.component_styles[0].as_ref().map(|c| c.levels), Some(1));
    }
}
