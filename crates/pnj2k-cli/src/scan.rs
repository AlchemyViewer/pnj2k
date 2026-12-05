//! A walk over a codestream's marker segments, for what `info` reports
//! beyond the library's summary ([`pnj2k::Info`], which gives the main
//! header's coding style): the main header's quantisation and the
//! decomposition levels its COC marker segments give components, and the
//! packet markers a tile-part header's coding style turns on. The markers
//! and the tile-parts it counts are the library's own
//! ([`pnj2k::Codestream::markers`]).
//!
//! It runs only on data the library has parsed, reads every byte through a
//! bounds check, steps over the codes 0xFF30 to 0xFF3F, which carry no
//! segment (T.800 A.1.3), and follows the lengths the headers give. It
//! stops where they lead to no marker, where the library searches on: a
//! main header's QCD or COC past such damage goes unread, the walk says it
//! did not read the main header whole, and `info` calls the quantisation
//! unknown, as it does the levels of a component the walk read no COC for
//! where the library met one, rather than give the defaults of a [`Scan`]
//! that found none; past damage in the main header or a tile-part, only packet
//! markers a later tile-part's coding style turns on go unseen. A
//! tile-part header segment that runs past its tile-part ends the header
//! there, as the library ends it; one that cannot be read ends the walk's
//! reading of the header; either way the walk goes on at the next
//! tile-part, as the library does.

use std::ops::Range;

use pnj2k::encode::BlockStyle;

const SOC: u16 = 0xFF4F;
const COD: u16 = 0xFF52;
const COC: u16 = 0xFF53;
const QCD: u16 = 0xFF5C;
const SOT: u16 = 0xFF90;
const SOD: u16 = 0xFF93;
const EOC: u16 = 0xFFD9;

/// The first twelve bytes of a JP2 file: its signature box.
const JP2_SIGNATURE: &[u8; 12] = b"\x00\x00\x00\x0cjP  \r\n\x87\n";

/// The code-block style flags (T.800 Table A.19), with the names `info`
/// gives them and `encode --block-style` takes.
pub(crate) const BLOCK_STYLES: [(BlockStyle, &str); 7] = [
    (BlockStyle::BYPASS, "bypass"),
    (BlockStyle::RESET, "reset"),
    (BlockStyle::TERMINATE_ALL, "termall"),
    (BlockStyle::VERTICALLY_CAUSAL, "vcausal"),
    (BlockStyle::PREDICTABLE, "pterm"),
    (BlockStyle::SEGMENTATION, "segmark"),
    (BlockStyle::HT, "ht"),
];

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
    /// Whether the walk read the main header to its end, the first SOT
    /// marker or an EOC marker, and so every COC and QCD it holds.
    pub(crate) whole_main_header: bool,
    /// Each component's decomposition levels where a COC marker segment
    /// in the main header gives them.
    pub(crate) component_levels: Vec<Option<u8>>,
    /// The main header's quantisation.
    pub(crate) quantisation: Option<Quantisation>,
    /// Whether a tile-part header's coding style puts SOP markers before
    /// packets.
    pub(crate) sop: bool,
    /// Whether a tile-part header's coding style puts EPH markers after
    /// packet headers.
    pub(crate) eph: bool,
}

impl Scan {
    /// Reads a main header marker segment's body.
    fn main_segment(&mut self, marker: u16, body: &[u8], components: usize) {
        match marker {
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
                // Scoc, then SPcoc, whose first field is the levels.
                if let (Some(&levels), Some(slot)) =
                    (rest.get(1), self.component_levels.get_mut(index))
                {
                    *slot = Some(levels);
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
}

/// Walks the codestream in `data`, a raw codestream or a JP2 file, whose
/// image has `components` components.
pub(crate) fn scan(data: &[u8], components: usize) -> Scan {
    let mut s = Scan {
        component_levels: vec![None; components],
        ..Scan::default()
    };
    if let Some(d) = codestream_range(data).and_then(|range| data.get(range)) {
        walk(d, components, &mut s);
    }
    s
}

/// Walks the codestream `d` into `s`, stopping where a length, or a
/// tile-part's, leads to bytes that are not a marker, where a marker
/// segment's length is below 2, or where the data runs out.
fn walk(d: &[u8], components: usize, s: &mut Scan) {
    if u16_at(d, 0) != Some(SOC) {
        return;
    }
    let mut pos = 2;
    // The main header, up to the first tile-part.
    loop {
        let Some(marker) = u16_at(d, pos) else {
            return;
        };
        match marker {
            SOT => {
                s.whole_main_header = true;
                break;
            }
            EOC => {
                s.whole_main_header = true;
                return;
            }
            _ if lengthless(marker) => {
                pos += 2;
                continue;
            }
            _ => {}
        }
        let Some((body, next)) = segment(d, pos) else {
            return;
        };
        s.main_segment(marker, body, components);
        pos = next;
    }
    // Tile-parts, each followed to the next by its length.
    loop {
        let sot = pos;
        if u16_at(d, pos) != Some(SOT) {
            return;
        }
        let Some((body, next)) = segment(d, pos) else {
            return;
        };
        let Some(psot) = u32_at(body, 2) else {
            return;
        };
        pos = next;
        // Psot counts from the SOT marker's first byte (T.800 A.4.2); a
        // length of zero runs to the end of the data.
        let end = match psot {
            0 => d.len(),
            p => match usize::try_from(p).ok().and_then(|p| sot.checked_add(p)) {
                Some(end) => end,
                None => return,
            },
        };
        // The tile-part's header, no further than the tile-part: a header
        // that runs past its length ends there, as the library ends it, so
        // that tile-parts whose lengths overlap are each walked through
        // their own bytes and no segment is read once for every tile-part
        // before it.
        while pos < end {
            let Some(marker) = u16_at(d, pos) else {
                return;
            };
            if marker == SOD {
                break;
            }
            if lengthless(marker) {
                pos += 2;
                continue;
            }
            let Some((body, next)) = segment(d, pos).filter(|&(_, next)| next <= end) else {
                break;
            };
            // Scod: its second and third bits ask for SOP and EPH.
            if let (COD, Some(&scod)) = (marker, body.first()) {
                s.sop |= scod & 0x02 != 0;
                s.eph |= scod & 0x04 != 0;
            }
            pos = next;
        }
        if psot == 0 {
            // The last tile-part, running to the end of the data.
            return;
        }
        pos = end;
    }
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

/// The tiny codestream the C API's tests read too.
#[cfg(test)]
#[path = "../../pnj2k-capi/ctest/tiny.rs"]
mod tiny;

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny codestream: an 8x8 greyscale image whose packets are all empty,
    /// so that it decodes to mid-grey, with no comment.
    fn tiny_codestream() -> Vec<u8> {
        tiny::tiny_codestream(1, None)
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
    /// segments after it.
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
        assert!(s.whole_main_header);
        assert!(s.quantisation.is_some());
    }

    /// A coding style in a tile-part header turns its packet markers on
    /// for `info`, as the main header's does.
    #[test]
    fn a_tile_part_coding_style_gives_packet_markers() {
        let base = tiny_codestream();
        let sot = base.len() - 18;
        let mut d = base[..sot].to_vec();
        // A tile-part header COD with SOP and EPH (Scod 0x06).
        let cod = [0xFF, 0x52, 0, 12, 0x06, 0, 0, 1, 0, 1, 4, 4, 0, 1];
        d.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 30, 0, 1]);
        d.extend_from_slice(&cod);
        d.extend_from_slice(&[0xFF, 0x93, 0, 0, 0xFF, 0xD9]);
        let s = scan(&d, 1);
        assert!(s.sop && s.eph);
        assert!(!scan(&base, 1).sop);
    }

    /// The sample's main header is read whole, its QCD with it, and has
    /// no COC.
    #[test]
    fn the_sample_holds_its_quantisation() {
        let s = scan(&tiny_codestream(), 1);
        assert!(s.whole_main_header);
        assert!(s.quantisation.is_some());
        assert_eq!(s.component_levels, [None]);
    }

    /// A COC in the main header gives its component's levels and leaves
    /// the other components' to COD; a walk that stops before the end of
    /// the main header says so, and keeps what it read before.
    #[test]
    fn a_coc_gives_its_components_levels() {
        let base = tiny_codestream();
        let mut d = base.clone();
        // Component 1 of 2, Scoc 0, three levels, then the rest of SPcoc.
        d.splice(45..45, [0xFF, 0x53, 0, 9, 1, 0, 3, 4, 4, 0, 1]);
        let s = scan(&d, 2);
        assert!(s.whole_main_header);
        assert_eq!(s.component_levels, [None, Some(3)]);
        // A length that leads past the data stops the walk at COD.
        d.truncate(45 + 11 + 4);
        let s = scan(&d, 2);
        assert!(!s.whole_main_header);
        assert_eq!(s.component_levels, [None, Some(3)]);
        assert!(s.quantisation.is_none());
    }
}
