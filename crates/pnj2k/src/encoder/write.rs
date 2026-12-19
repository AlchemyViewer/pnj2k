//! The codestream's marker segments (T.800 Annex A): the main header, the
//! tile-part header, and the packet length segments.

use super::Coded;
use super::params::QuantisationStyle;
use super::plan::Plan;
use crate::Error;
use crate::codestream::{CodingStyle, MAGNITUDE_BOUNDS, RSIZ_HT, block_style, cap_body, cpf_body};

/// What [`Error::LimitExceeded`] calls a tile-part, whose length Psot says
/// in 32 bits (T.800 A.4.2).
pub(crate) const TILE_PART: &str = "the length of a tile-part in bytes";

/// What the main header says beyond the coded blocks.
#[derive(Clone, Debug)]
pub(crate) struct Header<'a> {
    pub(crate) plan: &'a Plan,
    /// Each comment's registration and bytes.
    pub(crate) comments: Vec<(u16, &'a [u8])>,
    pub(crate) layers: u16,
    /// Whether the main header lists every tile-part's length (TLM).
    pub(crate) tlm: bool,
    /// Whether tile-part headers hold the packet headers (PPT).
    pub(crate) ppt: bool,
    /// Whether an HT code-block may hold more than one HT set.
    pub(crate) ht_sets: bool,
}

/// Part 15's capabilities (Ccap15, T.814 Table A.2), as the plan and the
/// coded blocks have them.
fn ccap15(h: &Header<'_>, coded: &Coded) -> u16 {
    let plan = h.plan;
    let ht = |style: u8| style & block_style::HT != 0;
    let mut cap = 0;
    // Bits 14 and 15: every code-block is an HT one, or each
    // tile-component's are all of one kind.
    if !plan.comps.iter().all(|c| ht(c.style.block_style)) {
        cap |= 1 << 15;
    }
    if h.ht_sets {
        cap |= 1 << 13;
    }
    if coded.roi.iter().any(|&shift| shift > 0) {
        cap |= 1 << 12;
    }
    // The main header holds every coding parameter: a tile-part header
    // holds at most the packet headers.
    if h.ppt {
        cap |= 1 << 11;
    }
    if plan
        .comps
        .iter()
        .any(|c| ht(c.style.block_style) && !c.style.reversible)
    {
        cap |= 1 << 5;
    }
    // The least bound that holds every HT band's magnitudes, which lie
    // below two to the band's bit-planes: two to the exponent, or for an
    // irreversible band at an exponent of 31 or less, to the exponent and
    // the band's decomposition level less one, 31 at most (T.814 8.7.3).
    let holds = |b: u32| {
        coded
            .bands
            .iter()
            .filter(|band| ht(band.style))
            .all(|band| {
                let reversible = plan.comps[usize::from(band.comp)].style.reversible;
                let bound = if b > 31 || reversible {
                    b
                } else {
                    (b + u32::from(band.level)).saturating_sub(1).min(31)
                };
                u32::from(band.mb) + u32::from(band.roi) <= bound
            })
    };
    let p = MAGNITUDE_BOUNDS
        .iter()
        .position(|&b| holds(b.into()))
        .unwrap_or(31);
    cap | p as u16
}

fn marker(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(body);
}

/// SPcod or SPcoc: the levels, code-block size and style, the wavelet and,
/// where signalled, the precincts of each resolution.
fn spcod(out: &mut Vec<u8>, style: &CodingStyle, precincts: bool) {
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

/// Writes the main header in SOC, SIZ, COD, COC, QCD, QCC, POC, RGN,
/// CRG, TLM, COM order.
///
/// COD and QCD use the first component's parameters. COC and QCC carry
/// overrides for other components. TLM lengths start at zero for
/// [`patch_tlm`] to fill later.
///
/// Returns each tile-part length's position in `out`, in write order.
/// With `by_tile`, all parts of each tile are written together.
pub(crate) fn main_header(
    out: &mut Vec<u8>,
    h: &Header<'_>,
    coded: &Coded,
    by_tile: bool,
) -> Vec<usize> {
    let plan = h.plan;
    let siz = &plan.siz;
    out.extend_from_slice(&[0xFF, 0x4F]);
    // Each segment's body is written in place, its length after it: an
    // encode's header made no list of its own for any of them.
    segment(out, 0xFF51, |body| {
        body.extend_from_slice(&siz.rsiz.to_be_bytes());
        for v in [
            siz.x1, siz.y1, siz.x0, siz.y0, siz.tw, siz.th, siz.tx0, siz.ty0,
        ] {
            body.extend_from_slice(&v.to_be_bytes());
        }
        body.extend_from_slice(&(siz.components.len() as u16).to_be_bytes());
        for c in &siz.components {
            body.extend_from_slice(&[(c.precision - 1) | u8::from(c.signed) << 7, c.dx, c.dy]);
        }
    });
    if siz.rsiz & RSIZ_HT != 0 {
        marker(out, 0xFF50, &cap_body(ccap15(h, coded)));
        if let Some(num) = plan.cpf {
            marker(out, 0xFF59, &cpf_body(num));
        }
    }
    let first = &plan.comps[0];
    segment(out, 0xFF52, |body| {
        body.push(u8::from(first.precincts) | u8::from(plan.sop) << 1 | u8::from(plan.eph) << 2);
        body.push(progression_byte(plan.progression));
        body.extend_from_slice(&h.layers.to_be_bytes());
        body.push(u8::from(plan.mct));
        spcod(body, &first.style, first.precincts);
    });
    // Ccoc, Cqcc, Crgn and CSpoc take two bytes where Csiz passes 256
    // (Tables A.22, A.31, A.24 and A.32).
    let wide = siz.components.len() > 256;
    let comp_bytes = |body: &mut Vec<u8>, c: usize| {
        if wide {
            body.extend_from_slice(&(c as u16).to_be_bytes());
        } else {
            body.push(c as u8);
        }
    };
    for (c, comp) in plan.comps.iter().enumerate().skip(1) {
        if comp.style != first.style || comp.precincts != first.precincts {
            segment(out, 0xFF53, |body| {
                comp_bytes(body, c);
                body.push(u8::from(comp.precincts));
                spcod(body, &comp.style, comp.precincts);
            });
        }
    }
    // QCD's body, against which each component's is held: a QCC is
    // written where the component's differs, and taken back where not.
    let qcd = out.len() + 4;
    segment(out, 0xFF5C, |body| quantisation(coded, plan, 0, body));
    let qcd = qcd..out.len();
    for c in 1..plan.comps.len() {
        let at = out.len();
        let mut q = 0;
        segment(out, 0xFF5D, |body| {
            comp_bytes(body, c);
            q = body.len();
            quantisation(coded, plan, c, body);
        });
        if out[q..] == out[qcd.clone()] {
            out.truncate(at);
        }
    }
    // A header holds one POC segment (A.6.6); the plan bounds the changes
    // to what its length allows.
    if !plan.pocs.is_empty() {
        segment(out, 0xFF5F, |body| {
            for p in &plan.pocs {
                body.push(p.res_start);
                comp_bytes(body, usize::from(p.comp_start));
                body.extend_from_slice(&p.layer_end.to_be_bytes());
                body.push(p.res_end);
                if wide {
                    body.extend_from_slice(&p.comp_end.to_be_bytes());
                } else {
                    // An 8-bit CEpoc of 0 is 256.
                    body.push(p.comp_end.min(siz.components.len() as u16) as u8);
                }
                body.push(progression_byte(p.progression));
            }
        });
    }
    for (c, &shift) in coded.roi.iter().enumerate() {
        if shift > 0 {
            // Maxshift (Srgn 0) by `shift` bit-planes (A.6.3).
            segment(out, 0xFF5E, |body| {
                comp_bytes(body, c);
                body.extend_from_slice(&[0, shift]);
            });
        }
    }
    if !plan.registration.is_empty() {
        segment(out, 0xFF63, |body| {
            for &(x, y) in &plan.registration {
                body.extend_from_slice(&x.to_be_bytes());
                body.extend_from_slice(&y.to_be_bytes());
            }
        });
    }
    let mut lengths = Vec::new();
    if h.tlm {
        let st = tlm_index_bytes(coded.tiles.len());
        let mut tiles = Vec::new();
        tile_part_order(coded, by_tile, &mut tiles);
        for (z, chunk) in tiles.chunks(tlm_per_segment(st)).enumerate() {
            segment(out, 0xFF55, |body| {
                body.push(z as u8);
                // Stlm: ST, Ttlm's bytes, in bits 4 and 5, and SP set for
                // a 32-bit Ptlm (Table A.34).
                body.push((st as u8) << 4 | 1 << 6);
                for &(t, _) in chunk {
                    if st == 2 {
                        body.extend_from_slice(&(t as u16).to_be_bytes());
                    } else {
                        body.push(t as u8);
                    }
                    lengths.push(body.len());
                    body.extend_from_slice(&[0; 4]);
                }
            });
        }
    }
    for &(registration, text) in &h.comments {
        segment(out, 0xFF64, |body| {
            body.extend_from_slice(&registration.to_be_bytes());
            body.extend_from_slice(text);
        });
    }
    lengths
}

/// Writes marker segment `code` onto `out`, its body written by `body`
/// onto `out` after the segment's length, which is then filled in.
fn segment(out: &mut Vec<u8>, code: u16, body: impl FnOnce(&mut Vec<u8>)) {
    out.extend_from_slice(&code.to_be_bytes());
    let at = out.len();
    out.extend_from_slice(&[0, 0]);
    body(out);
    let len = (out.len() - at) as u16;
    out[at..at + 2].copy_from_slice(&len.to_be_bytes());
}

/// Returns the TLM tile-index width: one byte for up to 255 tiles, two
/// otherwise. One-byte Ttlm indices range from 0 to 254 (T.800 Table A.33).
fn tlm_index_bytes(tiles: usize) -> usize {
    if tiles > 255 { 2 } else { 1 }
}

/// The tile-parts one TLM segment lists, each its tile's index of `st`
/// bytes and its length of four, within the 65,535 its length field allows.
fn tlm_per_segment(st: usize) -> usize {
    (65_535 - 4) / (st + 4)
}

/// Refuses `tile_parts` tile-parts of `tiles` tiles where TLM cannot list
/// them: Ztlm, one byte, indexes at most 256 segments (T.800 A.7.1).
pub(crate) fn tlm_fits(tile_parts: usize, tiles: usize) -> Result<(), Error> {
    let most = 256 * tlm_per_segment(tlm_index_bytes(tiles));
    if tile_parts > most {
        return Err(Error::InvalidParameter(format!(
            "{tile_parts} tile-parts in TLM: its 256 segments list at most {most}"
        )));
    }
    Ok(())
}

/// The PLT segments the packet lengths `lens` take, split as
/// [`tile_header`] splits them: none for a tile-part of no packets, which
/// would leave a segment below the least Lplt allows (T.800 Table A.37).
fn plt_segments(lens: &[u32]) -> usize {
    if lens.is_empty() {
        return 0;
    }
    let (mut segments, mut seg) = (1, 0);
    for &l in lens {
        let n = plt_bytes(l);
        if seg + n > PLT_SEGMENT {
            segments += 1;
            seg = 0;
        }
        seg += n;
    }
    segments
}

/// Tile and tile-part indices in write order, into `order` in place of
/// what it held. By default, all tiles' first parts precede all second
/// parts, and so on, which meets Profile 0's rule that every tile's first
/// part comes first, in tile order. With `by_tile`, each tile's parts are
/// consecutive.
pub(crate) fn tile_part_order(coded: &Coded, by_tile: bool, order: &mut Vec<(usize, usize)>) {
    order.clear();
    if by_tile {
        order.extend(
            coded
                .tiles
                .iter()
                .enumerate()
                .flat_map(|(i, t)| (0..t.parts.len()).map(move |k| (i, k))),
        );
        return;
    }
    let most = coded.tiles.iter().map(|t| t.parts.len()).max().unwrap_or(0);
    order.extend((0..most).flat_map(|k| {
        coded
            .tiles
            .iter()
            .enumerate()
            .filter(move |(_, t)| k < t.parts.len())
            .map(move |(i, _)| (i, k))
    }));
}

/// Writes tile-part lengths `lens` at `at`, where [`main_header`] left
/// room for them.
pub(crate) fn patch_tlm(out: &mut [u8], at: &[usize], lens: &[u32]) {
    for (&a, &l) in at.iter().zip(lens) {
        out[a..a + 4].copy_from_slice(&l.to_be_bytes());
    }
}

fn progression_byte(p: crate::Progression) -> u8 {
    match p {
        crate::Progression::Lrcp => 0,
        crate::Progression::Rlcp => 1,
        crate::Progression::Rpcl => 2,
        crate::Progression::Pcrl => 3,
        crate::Progression::Cprl => 4,
    }
}

/// Component `c`'s Sqcd or Sqcc and its steps, in the order of T.800
/// F.3.1: none for a reversible component; for an irreversible one an
/// exponent and mantissa a subband (expounded), or its LL band's alone
/// (derived), onto `q`. The steps are the first tile's: every tile's bands
/// share them.
fn quantisation(coded: &Coded, plan: &Plan, c: usize, q: &mut Vec<u8>) {
    let guard = coded.guard_bits[c];
    let (_, bands) = coded.comp_bands(0, c);
    if plan.comps[c].style.reversible {
        q.push(guard << 5);
        for b in bands {
            q.push(b.eps << 3);
        }
    } else if plan.comps[c].quant.style == QuantisationStyle::Derived {
        // The LL band's step alone, the others derived from it.
        q.push(guard << 5 | 1);
        q.extend_from_slice(&(u16::from(bands[0].eps) << 11 | bands[0].mant).to_be_bytes());
    } else {
        q.push(guard << 5 | 2);
        for b in bands {
            q.extend_from_slice(&(u16::from(b.eps) << 11 | b.mant).to_be_bytes());
        }
    }
}

/// The bytes SOT, PLT and SOD take, with PLT for `lens` where given.
pub(crate) fn tile_header_len(plt: Option<&[u32]>) -> usize {
    12 + plt.map_or(0, plt_len) + 2
}

/// The most bytes of packet lengths one PLT segment holds, below the
/// 65,532 its length field allows.
const PLT_SEGMENT: usize = 65_000;

/// The bytes the PLT segments for packets of `lens` take, split as
/// [`tile_header`] splits them: a length never spans two segments, so a
/// segment closes before the length that would take it past
/// [`PLT_SEGMENT`]. Each segment adds its marker, length and index.
pub(crate) fn plt_len(lens: &[u32]) -> usize {
    let total: usize = lens.iter().map(|&l| plt_bytes(l)).sum();
    total + 5 * plt_segments(lens)
}

/// The bytes one packet length takes in PLT or PLM (Table A.36): seven
/// bits a byte.
pub(crate) fn plt_bytes(len: u32) -> usize {
    (super::packets::bit_len(len).max(1)).div_ceil(7) as usize
}

/// The most packet header bytes one PPT, PLM or PPM segment holds: its
/// length field less the length's and the index's bytes.
const SEGMENT: usize = 65_535 - 3;

/// The bytes the PPT segments for packet headers of `heads` bytes take,
/// split as [`tile_header`] splits them: a segment ends with a whole
/// packet header, so it closes before the header that would take it past
/// [`SEGMENT`]. Each segment adds its marker, length and index.
pub(crate) fn ppt_len(heads: &[u32]) -> usize {
    if heads.is_empty() {
        return 0;
    }
    let (mut total, mut segments, mut seg) = (0, 1, 0);
    for &h in heads {
        let h = h as usize;
        if seg + h > SEGMENT && seg > 0 {
            segments += 1;
            seg = 0;
        }
        seg += h;
        total += h;
    }
    total + 5 * segments
}

/// SOT for tile `tile`'s tile-part `part` of `parts`, of `body` bytes of
/// packets; PPT, where given, holding its packets' headers, `packed`, each
/// `heads` long, indexed from 0 in this header (Zppt: T.800 A.7.5); PLT
/// where given; and SOD. Or, writing nothing, an error where the tile-part
/// is longer than SOT's length (Psot) can say, or its packet headers need
/// more PPT segments than their index counts, or its packet lengths more
/// PLT segments than theirs (Zplt, one byte: T.800 A.7.3).
pub(crate) fn tile_header(
    out: &mut Vec<u8>,
    (tile, part, parts): (u16, u8, u8),
    ppt: Option<(&[u8], &[u32])>,
    plt: Option<&[u32]>,
    body: usize,
) -> Result<(), Error> {
    // A tile-part of no packets has no lengths to give: a PLT segment of
    // its index alone would be shorter than Table A.37 allows.
    let plt = plt.filter(|lens| !lens.is_empty());
    if plt.is_some_and(|lens| plt_segments(lens) > 256) {
        return Err(Error::InvalidParameter(
            "packet lengths of a tile-part past the 256 PLT segments it holds".into(),
        ));
    }
    let mut segs = Vec::new();
    if let Some((packed, heads)) = ppt {
        // Zppt counts a segment among those of its own tile-part header
        // (T.800 A.7.5), so each header's begin again at 0, as its PLT
        // segments do. T.804's JJ2000 writes them so and reads no other:
        // it holds a header's segments in as many places as the header
        // has. OpenJPEG 2.5.4 instead takes the index as one through the
        // whole tile, and refuses the second header's 0.
        split(
            &mut segs,
            0xFF61,
            packed,
            heads,
            "PPT segments in a tile-part header",
        )?;
    }
    let length = (tile_header_len(plt) + segs.len()).saturating_add(body) as u64;
    let psot = u32::try_from(length).map_err(|_| Error::LimitExceeded {
        what: TILE_PART,
        value: length,
        limit: u32::MAX.into(),
    })?;
    out.extend_from_slice(&[0xFF, 0x90, 0, 10]);
    out.extend_from_slice(&tile.to_be_bytes());
    out.extend_from_slice(&psot.to_be_bytes());
    out.extend_from_slice(&[part, parts]);
    out.extend_from_slice(&segs);
    if let Some(lens) = plt {
        let mut seg = Vec::new();
        let mut index = 0u8;
        let flush = |seg: &mut Vec<u8>, out: &mut Vec<u8>, index: &mut u8| {
            let mut body = vec![*index];
            body.extend_from_slice(seg);
            marker(out, 0xFF58, &body);
            seg.clear();
            // Past the last segment only, which no segment then takes.
            *index = index.wrapping_add(1);
        };
        for &l in lens {
            let n = plt_bytes(l);
            if seg.len() + n > PLT_SEGMENT {
                flush(&mut seg, out, &mut index);
            }
            push_length(&mut seg, l);
        }
        flush(&mut seg, out, &mut index);
    }
    out.extend_from_slice(&[0xFF, 0x93]);
    Ok(())
}

/// A packet length in seven-bit groups, most significant first, each but
/// the last flagged (Table A.36).
fn push_length(seg: &mut Vec<u8>, l: u32) {
    let n = plt_bytes(l);
    for i in (0..n).rev() {
        let group = (l >> (7 * i)) as u8 & 0x7F;
        seg.push(if i > 0 { group | 0x80 } else { group });
    }
}

/// `packed`, packet headers each `heads` long, as segments of `code`, each
/// ending with a whole header and indexed from 0; or an error, naming
/// `what`, past 256 of them or for a header longer than one holds.
fn split(
    out: &mut Vec<u8>,
    code: u16,
    packed: &[u8],
    heads: &[u32],
    what: &str,
) -> Result<(), Error> {
    // No packet, no segment: one of its index alone would be shorter than
    // Table A.39 allows.
    if heads.is_empty() {
        return Ok(());
    }
    let mut index = 0usize;
    let mut body = vec![index as u8];
    let mut at = 0;
    for &h in heads {
        let h = h as usize;
        if h > SEGMENT {
            return Err(Error::InvalidParameter(format!(
                "a packet header of {h} bytes: {what} hold {SEGMENT}"
            )));
        }
        if body.len() - 1 + h > SEGMENT {
            marker(out, code, &body);
            index += 1;
            body = vec![index as u8];
        }
        body.extend_from_slice(&packed[at..at + h]);
        at += h;
    }
    if index > 255 {
        return Err(Error::InvalidParameter(format!(
            "{} {what}: at most 256",
            index + 1
        )));
    }
    marker(out, code, &body);
    Ok(())
}

/// PLM segments holding the packet lengths of every tile-part, `parts` in
/// the order written: each tile-part's bytes of lengths (Nplm) and the
/// lengths, a tile-part never split; or an error where one needs more than
/// the 255 bytes Nplm counts, or the lengths more than 256 segments.
pub(crate) fn plm(out: &mut Vec<u8>, parts: &[Vec<u32>]) -> Result<(), Error> {
    let mut index = 0usize;
    let mut body = vec![0];
    for (i, lens) in parts.iter().enumerate() {
        let mut part = Vec::new();
        for &l in lens {
            push_length(&mut part, l);
        }
        if part.len() > 255 {
            return Err(Error::InvalidParameter(format!(
                "PLM for tile-part {i}, whose packet lengths take {} bytes: Nplm counts 255",
                part.len()
            )));
        }
        if body.len() - 1 + 1 + part.len() > SEGMENT {
            marker(out, 0xFF57, &body);
            index += 1;
            body = vec![index as u8];
        }
        body.push(part.len() as u8);
        body.extend_from_slice(&part);
    }
    if index > 255 {
        return Err(Error::InvalidParameter(format!(
            "{} PLM segments: at most 256",
            index + 1
        )));
    }
    marker(out, 0xFF57, &body);
    Ok(())
}

/// Writes PPM segments containing packet headers from `packed`. `heads`
/// gives each header's length; `parts` gives the number of packet headers
/// in each tile-part, in write order. Each tile-part contributes Nppm and
/// its headers. Segments split between complete packet headers. Returns an
/// error if more than 256 segments are needed.
pub(crate) fn ppm(
    out: &mut Vec<u8>,
    packed: &[u8],
    heads: &[u32],
    parts: &[u32],
) -> Result<(), Error> {
    let mut index = 0usize;
    let mut body = vec![0];
    let (mut at, mut next) = (0, 0);
    for &count in parts {
        let part = &heads[next..next + count as usize];
        next += count as usize;
        let bytes = part.iter().try_fold(0u32, |sum, &h| sum.checked_add(h));
        let bytes = bytes.ok_or_else(|| {
            Error::InvalidParameter(
                "a tile-part's packet headers of 2^32 bytes or more: Nppm says no more (T.800 \
                 A.7.4)"
                    .to_owned(),
            )
        })?;
        // PPM segments split only between complete packet headers (T.800
        // A.7.4). Keep Nppm in the same segment as the first header, if any.
        let first = part.first().map_or(0, |&h| h as usize);
        if body.len() - 1 + 4 + first > SEGMENT {
            marker(out, 0xFF60, &body);
            index += 1;
            body = vec![index as u8];
        }
        body.extend_from_slice(&bytes.to_be_bytes());
        for &h in part {
            let h = h as usize;
            // Leave room for Nppm, even when this is not the first header.
            // The first header in a tile-part must fit beside it.
            if h > SEGMENT - 4 {
                return Err(Error::InvalidParameter(format!(
                    "a packet header of {h} bytes: PPM segments hold {}",
                    SEGMENT - 4
                )));
            }
            if body.len() - 1 + h > SEGMENT {
                marker(out, 0xFF60, &body);
                index += 1;
                body = vec![index as u8];
            }
            body.extend_from_slice(&packed[at..at + h]);
            at += h;
        }
    }
    if index > 255 {
        return Err(Error::InvalidParameter(format!(
            "{} PPM segments: at most 256",
            index + 1
        )));
    }
    marker(out, 0xFF60, &body);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Its bodies run to 2^32 bytes and past, which a 32-bit `usize` cannot
    // name.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn psot_is_the_tile_parts_length_or_the_write_is_refused() {
        let psot = |out: &[u8]| u32::from_be_bytes([out[6], out[7], out[8], out[9]]);
        let one = (0, 0, 1);
        for body in [0usize, (1 << 32) - 16, (1 << 32) - 15] {
            let mut out = Vec::new();
            tile_header(&mut out, one, None, None, body).unwrap();
            assert_eq!(u64::from(psot(&out)), 14 + body as u64, "{body}");
        }
        for body in [(1usize << 32) - 14, 1 << 33, usize::MAX] {
            let mut out = Vec::new();
            assert!(
                tile_header(&mut out, one, None, None, body).is_err(),
                "{body}"
            );
            assert_eq!(out, [] as [u8; 0]);
        }
        // Packet lengths count against it too.
        let lens = [1u32; 100];
        let most = (1usize << 32) - 1 - tile_header_len(Some(&lens));
        tile_header(&mut Vec::new(), one, None, Some(&lens), most).unwrap();
        assert!(tile_header(&mut Vec::new(), one, None, Some(&lens), most + 1).is_err());
    }

    #[test]
    fn packet_lengths_take_the_bytes_counted_for_them() {
        // Three-byte lengths fill a segment to 64,998 bytes, so 43,333 of
        // them take three segments, not the two their bytes would fill.
        for (n, len) in [(1, 1), (43_333, 20_000), (13_001, u32::MAX), (100_000, 127)] {
            let lens = vec![len; n];
            let mut out = Vec::new();
            tile_header(&mut out, (0, 0, 1), None, Some(&lens), 0).unwrap();
            assert_eq!(out.len(), tile_header_len(Some(&lens)), "{n} of {len}");
        }
    }

    /// The marker segments of `code` in `out`, up to SOD: each its index
    /// and the rest of its body.
    fn segments(out: &[u8], code: u16) -> Vec<(u8, &[u8])> {
        let mut found = Vec::new();
        let mut at = 0;
        while at < out.len() {
            let m = u16::from_be_bytes([out[at], out[at + 1]]);
            if m == 0xFF93 {
                break;
            }
            let len = usize::from(u16::from_be_bytes([out[at + 2], out[at + 3]]));
            if m == code {
                found.push((out[at + 4], &out[at + 5..at + 2 + len]));
            }
            at += 2 + if m == 0xFF90 { 10 } else { len };
        }
        found
    }

    /// Packet headers of `heads` bytes, each byte its header's number.
    fn packed(heads: &[u32]) -> Vec<u8> {
        let each = heads.iter().enumerate();
        each.flat_map(|(i, &h)| std::iter::repeat_n(i as u8, h as usize))
            .collect()
    }

    /// Where each of `heads` ends in their bytes taken together.
    fn ends(heads: &[u32]) -> Vec<usize> {
        let mut sum = 0;
        heads
            .iter()
            .map(|&h| {
                sum += h as usize;
                sum
            })
            .collect()
    }

    #[test]
    fn packet_headers_take_the_bytes_counted_for_them() {
        let s = SEGMENT as u32;
        for heads in [
            vec![1],
            vec![s],
            vec![s, 1],
            vec![s - 1, 1, 1],
            vec![30_000; 7],
            vec![1; 200_000],
        ] {
            let at = format!("{} headers, the first {}", heads.len(), heads[0]);
            let packed = packed(&heads);
            let mut out = Vec::new();
            // The second tile-part of its tile: its segments are indexed
            // from 0 all the same (Zppt, T.800 A.7.5).
            let ppt = Some((&*packed, &*heads));
            tile_header(&mut out, (0, 1, 2), ppt, None, 0).unwrap();
            assert_eq!(out.len(), tile_header_len(None) + ppt_len(&heads), "{at}");
            let segs = segments(&out, 0xFF61);
            // Indexed from 0, together the headers, and each ending with a
            // whole one.
            let ends = ends(&heads);
            let mut joined = Vec::new();
            for (i, (z, body)) in segs.iter().enumerate() {
                assert_eq!(usize::from(*z), i, "{at}");
                joined.extend_from_slice(body);
                assert!(ends.contains(&joined.len()), "{at}: segment {i}");
            }
            assert!(joined == packed, "{at}");
        }
    }

    #[test]
    fn ppt_segments_past_their_index_or_a_header_past_one_are_refused() {
        let s = SEGMENT as u32;
        // Headers that each fill a segment: a tile-part header holds 256
        // of them, the last indexed 255, and not one more.
        let fills = vec![s; 257];
        let packed = vec![0u8; 257 * SEGMENT];
        let mut out = Vec::new();
        let most = &packed[..256 * SEGMENT];
        assert_eq!(split(&mut out, 0xFF61, most, &fills[..256], "PPT"), Ok(()));
        let segs = segments(&out, 0xFF61);
        assert_eq!(segs.len(), 256);
        assert!(
            segs.iter()
                .enumerate()
                .all(|(i, (z, _))| usize::from(*z) == i)
        );
        let refused = |r: Result<(), Error>, want: &str| match r {
            Err(Error::InvalidParameter(m)) => assert!(m.contains(want), "{m}"),
            other => panic!("{other:?}"),
        };
        refused(
            split(&mut Vec::new(), 0xFF61, &packed, &fills, "PPT"),
            "257 PPT: at most 256",
        );
        let long = [s + 1];
        let packed = self::packed(&long);
        refused(
            split(&mut Vec::new(), 0xFF61, &packed, &long, "PPT"),
            "a packet header of 65533 bytes",
        );
    }

    #[test]
    fn plm_splits_between_tile_parts() {
        // Tile-parts whose lengths take 255 bytes, Nplm one more: 255 of
        // them fill a segment. And ones whose lengths take 70: 922 of them
        // take 65,462 bytes, and one more 71, a byte past the segment.
        let (part, seventy) = (vec![u32::MAX; 51], vec![u32::MAX; 14]);
        for (part, n, want) in [
            (&part, 1, 1),
            (&part, 255, 1),
            (&part, 256, 2),
            (&part, 600, 3),
            (&seventy, 922, 1),
            (&seventy, 923, 2),
        ] {
            let parts = vec![part.clone(); n];
            let mut out = Vec::new();
            plm(&mut out, &parts).unwrap();
            let segs = segments(&out, 0xFF57);
            assert_eq!(segs.len(), want, "{n} tile-parts");
            let mut read = Vec::new();
            for (i, (z, mut body)) in segs.into_iter().enumerate() {
                assert_eq!(usize::from(z), i);
                while let Some((&nplm, rest)) = body.split_first() {
                    let (lens, rest) = rest.split_at(usize::from(nplm));
                    read.push(lens.to_vec());
                    body = rest;
                }
            }
            let mut one = Vec::new();
            for &l in part {
                push_length(&mut one, l);
            }
            assert_eq!(read, vec![one; n], "{n} tile-parts");
        }
        // 256 segments hold 65,280 tile-parts; one more takes a 257th.
        let parts = vec![part.clone(); 256 * 255];
        plm(&mut Vec::new(), &parts).unwrap();
        let parts = vec![part; 256 * 255 + 1];
        assert_eq!(
            plm(&mut Vec::new(), &parts),
            Err(Error::InvalidParameter(
                "257 PLM segments: at most 256".into()
            ))
        );
    }

    #[test]
    fn ppm_carries_tile_parts_on_across_segments() {
        let s = SEGMENT as u32;
        for (heads, parts) in [
            (vec![30_000; 7], vec![3, 0, 4]),
            (vec![s - 4, 1], vec![1, 1]),
            (vec![s - 5, 1, s - 4], vec![2, 1]),
            (vec![1; 70_000], vec![35_000, 35_000]),
            // Room for the next tile-part's header, but not its Nppm too.
            (vec![s - 6, 1], vec![1, 1]),
        ] {
            let at = format!("{parts:?} tile-parts, the first header {}", heads[0]);
            let packed = packed(&heads);
            let mut out = Vec::new();
            ppm(&mut out, &packed, &heads, &parts).unwrap();
            let segs = segments(&out, 0xFF60);
            let mut joined = Vec::new();
            for (i, (z, body)) in segs.iter().enumerate() {
                assert_eq!(usize::from(*z), i, "{at}");
                joined.extend_from_slice(body);
            }
            // Each tile-part's Nppm, its headers' bytes, then the headers,
            // noting where a segment may end: after a header, or after an
            // Nppm with none, never between an Nppm and its first header.
            let (mut pos, mut next, mut may_end) = (0, 0, Vec::new());
            let mut headers = Vec::new();
            for &count in &parts {
                let part = &heads[next..next + count as usize];
                let bytes: u32 = part.iter().sum();
                assert_eq!(joined[pos..pos + 4], bytes.to_be_bytes(), "{at}");
                pos += 4;
                if part.is_empty() {
                    may_end.push(pos);
                }
                headers.extend_from_slice(&joined[pos..pos + bytes as usize]);
                for &h in part {
                    pos += h as usize;
                    may_end.push(pos);
                }
                next += count as usize;
            }
            assert_eq!(pos, joined.len(), "{at}");
            assert!(headers == packed, "{at}");
            let mut sum = 0;
            for (i, (_, body)) in segs.iter().enumerate() {
                sum += body.len();
                assert!(
                    may_end.contains(&sum),
                    "{at}: segment {i} ends inside a header"
                );
            }
        }
        let refused = |heads: &[u32], want: &str| {
            let packed = packed(heads);
            match ppm(&mut Vec::new(), &packed, heads, &[heads.len() as u32]) {
                Err(Error::InvalidParameter(m)) => assert_eq!(m, want),
                other => panic!("{other:?}"),
            }
        };
        refused(
            &[s - 3],
            "a packet header of 65529 bytes: PPM segments hold 65528",
        );
        // One header of the most a segment holds a segment, after Nppm.
        let most = vec![s - 4; 256];
        let packed = packed(&most);
        ppm(&mut Vec::new(), &packed, &most, &[256]).unwrap();
        refused(&[s - 4; 257], "257 PPM segments: at most 256");
    }
}
