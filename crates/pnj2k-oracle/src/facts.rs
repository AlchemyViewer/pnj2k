//! What a codestream's headers say, read without decoding it.
//!
//! [`read`] walks the main header and every tile-part header it can reach
//! through the tile-parts' lengths, and notes what the sampler and the
//! timing runs sort files by and what is unusual about them.

use crate::JP2_SIGNATURE;

const SOC: u16 = 0xff4f;
const SOT: u16 = 0xff90;
const SOD: u16 = 0xff93;
const EOC: u16 = 0xffd9;
const SIZ: u16 = 0xff51;
const COD: u16 = 0xff52;
const COC: u16 = 0xff53;
const QCD: u16 = 0xff5c;
const QCC: u16 = 0xff5d;
const RGN: u16 = 0xff5e;
const POC: u16 = 0xff5f;

/// Marker segments Part 1 defines in a main or tile-part header: CAP, SIZ,
/// COD, COC, TLM, PRF, PLM, PLT, CPF, QCD, QCC, RGN, POC, PPM, PPT, CRG and
/// COM.
const KNOWN: [u16; 17] = [
    0xff50, 0xff51, 0xff52, 0xff53, 0xff55, 0xff56, 0xff57, 0xff58, 0xff59, 0xff5c, 0xff5d, 0xff5e,
    0xff5f, 0xff60, 0xff61, 0xff63, 0xff64,
];

/// What a codestream's headers say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// Image width on the reference grid, less its offset.
    pub width: u32,
    /// Image height on the reference grid, less its offset.
    pub height: u32,
    /// Number of components.
    pub components: u16,
    /// The largest component precision, in bits.
    pub precision: u8,
    /// Whether any component is signed.
    pub signed: bool,
    /// Whether any component is subsampled.
    pub subsampled: bool,
    /// Number of tiles.
    pub tiles: u32,
    /// Decomposition levels in the main header's COD.
    pub levels: u8,
    /// The fewest decomposition levels any COD or COC gives a component,
    /// in the main header or a tile-part header: the most a decode can
    /// discard.
    pub min_levels: u8,
    /// Quality layers.
    pub layers: u16,
    /// Progression order: 0 LRCP, 1 RLCP, 2 RPCL, 3 PCRL, 4 CPRL.
    pub progression: u8,
    /// Whether a multiple component transform is used.
    pub mct: bool,
    /// Code-block width and height exponents, as COD writes them.
    pub block: (u8, u8),
    /// Code-block style flags.
    pub block_style: u8,
    /// Wavelet: 0 is the irreversible 9/7, 1 the reversible 5/3.
    pub wavelet: u8,
    /// Whether COD carries precinct sizes.
    pub precincts: bool,
    /// Whether a tile-part header carries COD, COC, QCD, QCC, RGN or POC.
    pub tile_part_coding: bool,
    /// Marker segments outside Part 1's set, in the order found.
    pub unknown_markers: Vec<u16>,
    /// Number of tile-parts reached.
    pub tile_parts: u32,
    /// Whether a tile-part's length runs past the end of the data.
    pub psot_past_end: bool,
    /// Whether the walk ended on EOC.
    pub eoc: bool,
    /// Bytes after EOC.
    pub trailing: usize,
    /// Whether the data is a JP2 file rather than a raw codestream.
    pub jp2: bool,
}

impl Facts {
    /// The longer side, in pixels.
    #[must_use]
    pub fn longest_side(&self) -> u32 {
        self.width.max(self.height)
    }
}

/// Reads the headers of a raw codestream or of the first codestream in a
/// JP2 file, or gives `None` where no main header with SIZ and COD can be
/// read.
#[must_use]
pub fn read(data: &[u8]) -> Option<Facts> {
    let (codestream, jp2) = if data.starts_with(JP2_SIGNATURE) {
        (jp2_codestream(data)?, true)
    } else {
        (data, false)
    };
    let mut facts = walk(codestream)?;
    facts.jp2 = jp2;
    Some(facts)
}

/// The contents of the first contiguous codestream box.
fn jp2_codestream(data: &[u8]) -> Option<&[u8]> {
    let mut pos = 0;
    while pos + 8 <= data.len() {
        let length = u64::from(u32_at(data, pos)?);
        let kind = &data[pos + 4..pos + 8];
        let (header, length) = match length {
            0 => (8, (data.len() - pos) as u64),
            1 => (
                16,
                u64::from_be_bytes(data.get(pos + 8..pos + 16)?.try_into().ok()?),
            ),
            n => (8, n),
        };
        let end = usize::try_from((pos as u64).checked_add(length)?)
            .ok()?
            .min(data.len());
        if end < pos + header {
            return None;
        }
        if kind == b"jp2c" {
            return Some(&data[pos + header..end]);
        }
        pos = end;
    }
    None
}

fn walk(cs: &[u8]) -> Option<Facts> {
    if u16_at(cs, 0)? != SOC {
        return None;
    }
    let mut facts = Facts {
        min_levels: u8::MAX,
        ..Facts::default()
    };
    let mut have_siz = false;
    let mut have_cod = false;
    let mut pos = 2;
    loop {
        let marker = u16_at(cs, pos)?;
        if marker == SOT {
            break;
        }
        pos = segment(cs, pos, &mut facts, |id, body, facts| match id {
            SIZ => have_siz = siz(body, facts).is_some(),
            COD => have_cod = cod(body, facts).is_some(),
            COC => coc_levels(body, facts),
            _ => {}
        })?;
    }
    if !(have_siz && have_cod) {
        return None;
    }
    tile_parts(cs, pos, &mut facts);
    Some(facts)
}

/// Steps over the marker segment at `pos`, handing a known one's body to
/// `seen` and noting an unknown one, and returns where the next begins.
fn segment(
    cs: &[u8],
    pos: usize,
    facts: &mut Facts,
    mut seen: impl FnMut(u16, &[u8], &mut Facts),
) -> Option<usize> {
    let marker = u16_at(cs, pos)?;
    if (0xff30..=0xff3f).contains(&marker) {
        return Some(pos + 2);
    }
    let length = usize::from(u16_at(cs, pos + 2)?);
    let body = cs.get(pos + 4..pos + 2 + length.max(2))?;
    if KNOWN.contains(&marker) {
        seen(marker, body, facts);
    } else {
        facts.unknown_markers.push(marker);
    }
    Some(pos + 2 + length)
}

fn tile_parts(cs: &[u8], mut pos: usize, facts: &mut Facts) {
    while let Some(marker) = u16_at(cs, pos) {
        if marker == EOC {
            facts.eoc = true;
            facts.trailing = cs.len() - (pos + 2);
            return;
        }
        if marker != SOT {
            return;
        }
        let Some(psot) = u32_at(cs, pos + 6) else {
            return;
        };
        facts.tile_parts += 1;
        let end = if psot == 0 {
            cs.len()
        } else {
            pos.saturating_add(psot as usize)
        };
        if end > cs.len() {
            facts.psot_past_end = true;
        }
        let mut at = pos + 12;
        while let Some(m) = u16_at(cs, at) {
            if m == SOD {
                break;
            }
            let Some(next) = segment(cs, at, facts, |id, body, facts| {
                if matches!(id, COD | COC | QCD | QCC | RGN | POC) {
                    facts.tile_part_coding = true;
                }
                match id {
                    COD => {
                        if let Some(&levels) = body.get(5) {
                            facts.min_levels = facts.min_levels.min(levels);
                        }
                    }
                    COC => coc_levels(body, facts),
                    _ => {}
                }
            }) else {
                return;
            };
            at = next;
        }
        if psot == 0 || end > cs.len() {
            return;
        }
        pos = end;
    }
}

fn siz(body: &[u8], facts: &mut Facts) -> Option<()> {
    let xsiz = u32_at(body, 2)?;
    let ysiz = u32_at(body, 6)?;
    let xosiz = u32_at(body, 10)?;
    let yosiz = u32_at(body, 14)?;
    let xtsiz = u32_at(body, 18)?;
    let ytsiz = u32_at(body, 22)?;
    let xtosiz = u32_at(body, 26)?;
    let ytosiz = u32_at(body, 30)?;
    let csiz = u16_at(body, 34)?;
    facts.width = xsiz.checked_sub(xosiz)?;
    facts.height = ysiz.checked_sub(yosiz)?;
    facts.components = csiz;
    let across = xsiz.checked_sub(xtosiz)?.div_ceil(xtsiz.max(1));
    let down = ysiz.checked_sub(ytosiz)?.div_ceil(ytsiz.max(1));
    facts.tiles = across.saturating_mul(down);
    for c in 0..usize::from(csiz) {
        let ssiz = *body.get(36 + 3 * c)?;
        facts.precision = facts.precision.max((ssiz & 0x7f) + 1);
        facts.signed |= ssiz & 0x80 != 0;
        facts.subsampled |= body.get(37 + 3 * c..39 + 3 * c)? != [1, 1];
    }
    Some(())
}

fn cod(body: &[u8], facts: &mut Facts) -> Option<()> {
    let scod = *body.first()?;
    facts.precincts = scod & 1 != 0;
    facts.progression = *body.get(1)?;
    facts.layers = u16_at(body, 2)?;
    facts.mct = *body.get(4)? != 0;
    facts.levels = *body.get(5)?;
    facts.min_levels = facts.min_levels.min(facts.levels);
    facts.block = (*body.get(6)?, *body.get(7)?);
    facts.block_style = *body.get(8)?;
    facts.wavelet = *body.get(9)?;
    Some(())
}

/// Lowers the fewest levels to a COC's, whose component index takes two
/// bytes where there are more than 256 components.
fn coc_levels(body: &[u8], facts: &mut Facts) {
    let index = if facts.components > 256 { 2 } else { 1 };
    if let Some(&levels) = body.get(index + 1) {
        facts.min_levels = facts.min_levels.min(levels);
    }
}

fn u16_at(data: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(pos..pos + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(pos..pos + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-tile, three-component 64x32 codestream's headers, one empty
    /// tile-part, and EOC.
    fn codestream(tile_part_qcc: bool) -> Vec<u8> {
        let mut cs = vec![0xff, 0x4f];
        // SIZ
        cs.extend([0xff, 0x51, 0, 47, 0, 0]);
        for v in [64u32, 32, 0, 0, 64, 32, 0, 0] {
            cs.extend(v.to_be_bytes());
        }
        cs.extend([0, 3]);
        for _ in 0..3 {
            cs.extend([7, 1, 1]);
        }
        // COD: LRCP, 5 layers, MCT, 5 levels, 64x64 blocks, 9/7
        cs.extend([0xff, 0x52, 0, 12, 0, 0, 0, 5, 1, 5, 4, 4, 0, 0]);
        // An unknown segment with a length.
        cs.extend([0xff, 0x7a, 0, 4, 9, 9]);
        let header = if tile_part_qcc {
            vec![0xff, 0x5d, 0, 5, 0, 0, 0x40]
        } else {
            vec![]
        };
        let psot = (12 + header.len() + 2) as u32;
        cs.extend([0xff, 0x90, 0, 10, 0, 0]);
        cs.extend(psot.to_be_bytes());
        cs.extend([0, 1]);
        cs.extend(header);
        cs.extend([0xff, 0x93]);
        cs.extend([0xff, 0xd9]);
        cs
    }

    #[test]
    fn reads_the_main_header() {
        let f = read(&codestream(false)).unwrap();
        assert_eq!((f.width, f.height, f.components), (64, 32, 3));
        assert_eq!((f.precision, f.signed, f.subsampled), (8, false, false));
        assert_eq!((f.tiles, f.levels, f.min_levels, f.layers), (1, 5, 5, 5));
        assert_eq!((f.progression, f.mct, f.wavelet), (0, true, 0));
        assert_eq!((f.block, f.block_style), ((4, 4), 0));
        assert_eq!(f.unknown_markers, [0xff7a]);
    }

    #[test]
    fn a_coc_with_fewer_levels_limits_the_discard() {
        let mut cs = codestream(false);
        let qcd_at = cs.windows(2).position(|w| w == [0xff, 0x7a]).unwrap();
        // COC for component 1: Scoc 0, 3 levels, 64x64 blocks, 9/7.
        let coc = [0xff, 0x53, 0, 9, 1, 0, 3, 4, 4, 0, 0];
        cs.splice(qcd_at..qcd_at, coc);
        let f = read(&cs).unwrap();
        assert_eq!((f.levels, f.min_levels), (5, 3));
    }

    #[test]
    fn walks_tile_parts_to_eoc() {
        let f = read(&codestream(false)).unwrap();
        assert_eq!(f.tile_parts, 1);
        assert!(f.eoc && !f.psot_past_end && !f.tile_part_coding);
        assert_eq!(f.trailing, 0);
    }

    #[test]
    fn notes_tile_part_coding_and_trailing_bytes() {
        let mut cs = codestream(true);
        cs.extend([1, 2, 3]);
        let f = read(&cs).unwrap();
        assert!(f.tile_part_coding);
        assert_eq!(f.trailing, 3);
    }

    #[test]
    fn notes_a_tile_part_longer_than_the_data() {
        let mut cs = codestream(false);
        let sot = cs.windows(2).position(|w| w == [0xff, 0x90]).unwrap();
        cs[sot + 6..sot + 10].copy_from_slice(&1000u32.to_be_bytes());
        let f = read(&cs).unwrap();
        assert!(f.psot_past_end && !f.eoc);
    }

    #[test]
    fn finds_the_codestream_in_a_jp2_file() {
        let cs = codestream(false);
        let mut file = JP2_SIGNATURE.to_vec();
        file.extend((8 + cs.len() as u32).to_be_bytes());
        file.extend(b"jp2c");
        file.extend(&cs);
        let f = read(&file).unwrap();
        assert!(f.jp2);
        assert_eq!((f.width, f.height), (64, 32));
    }

    #[test]
    fn refuses_what_is_not_a_codestream() {
        assert_eq!(read(b"\xff\xd8\xff\xe0"), None);
        assert_eq!(read(&codestream(false)[..20]), None);
    }
}
