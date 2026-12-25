//! The codestream's marker segments (T.800 Annex A): the main header, the
//! tile-part header, and the packet length segments.

use super::Coded;
use super::params::{EncodeParams, HtSets, Markers, QuantisationStyle};
use super::plan::Plan;
use crate::Error;
use crate::codestream::markers::{
    CAP, COC, COD, COM, CPF, CRG, PLM, PLT, POC, PPM, PPT, QCC, QCD, RGN, SIZ, SOC, SOD, SOT,
};
use crate::codestream::writer::{
    self, SERIES_BYTES, SERIES_SEGMENTS, Series, Split, length_bytes, push_length, segment,
};
use crate::codestream::{MAGNITUDE_BOUNDS, Poc, RSIZ_HT, block_style};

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

impl<'a> Header<'a> {
    /// What an encode of `plan`, made from `params`, into `layers` layers
    /// says.
    pub(crate) fn new(plan: &'a Plan, params: &'a EncodeParams, layers: u16) -> Self {
        Self {
            plan,
            comments: params.comment_list().collect(),
            layers,
            tlm: params.markers.contains(Markers::TLM),
            ppt: params.markers.contains(Markers::PPT),
            ht_sets: layers > 1 && params.ht_sets == HtSets::Multiple,
        }
    }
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
    out.extend_from_slice(&SOC.to_be_bytes());
    // Each segment's body is written in place, its length after it: an
    // encode's header made no list of its own for any of them.
    segment(out, SIZ, |body| writer::siz(body, siz));
    if siz.rsiz & RSIZ_HT != 0 {
        let cap = writer::cap_body(ccap15(h, coded));
        segment(out, CAP, |body| body.extend_from_slice(&cap));
        if let Some(num) = plan.cpf {
            segment(out, CPF, |body| {
                body.extend_from_slice(&writer::cpf_body(num));
            });
        }
    }
    let first = &plan.comps[0];
    segment(out, COD, |body| {
        body.push(u8::from(first.precincts) | u8::from(plan.sop) << 1 | u8::from(plan.eph) << 2);
        body.push(plan.progression.to_u8());
        body.extend_from_slice(&h.layers.to_be_bytes());
        body.push(u8::from(plan.mct));
        writer::spcod(body, &first.style, first.precincts);
    });
    // Ccoc, Cqcc, Crgn and CSpoc take two bytes where Csiz passes 256
    // (Tables A.22, A.31, A.24 and A.32).
    let wide = siz.components.len() > 256;
    for (c, comp) in plan.comps.iter().enumerate().skip(1) {
        if comp.style != first.style || comp.precincts != first.precincts {
            segment(out, COC, |body| {
                writer::component(body, c as u16, wide);
                body.push(u8::from(comp.precincts));
                writer::spcod(body, &comp.style, comp.precincts);
            });
        }
    }
    // QCD's body, against which each component's is held: a QCC is
    // written where the component's differs, and taken back where not.
    let qcd = out.len() + 4;
    segment(out, QCD, |body| quantisation(coded, plan, 0, body));
    let qcd = qcd..out.len();
    for c in 1..plan.comps.len() {
        let at = out.len();
        let mut q = 0;
        segment(out, QCC, |body| {
            writer::component(body, c as u16, wide);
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
        segment(out, POC, |body| {
            for p in &plan.pocs {
                // One byte takes no end past 256, nor needs one.
                let comp_end = if wide {
                    p.comp_end
                } else {
                    p.comp_end.min(siz.components.len() as u16)
                };
                writer::progression(body, &Poc { comp_end, ..*p }, wide);
            }
        });
    }
    for (c, &shift) in coded.roi.iter().enumerate() {
        if shift > 0 {
            segment(out, RGN, |body| writer::rgn(body, c as u16, wide, shift));
        }
    }
    if !plan.registration.is_empty() {
        segment(out, CRG, |body| {
            writer::registration(body, &plan.registration);
        });
    }
    let mut lengths = Vec::new();
    if h.tlm {
        let st = tlm_index_bytes(coded.tiles.len());
        let mut tiles = Vec::new();
        tile_part_order(coded, by_tile, &mut tiles);
        for (z, chunk) in tiles.chunks(writer::tlm_per_segment(st)).enumerate() {
            // Past the marker, Ltlm, Ztlm and Stlm, each tile-part's
            // index and then its length.
            let mut at = out.len() + 6;
            writer::tlm(out, z as u8, st, chunk.iter().map(|&(t, _)| (t as u16, 0)));
            for _ in chunk {
                at += usize::from(st);
                lengths.push(at);
                at += 4;
            }
        }
    }
    for &(registration, text) in &h.comments {
        segment(out, COM, |body| {
            body.extend_from_slice(&registration.to_be_bytes());
            body.extend_from_slice(text);
        });
    }
    lengths
}

/// Returns the TLM tile-index width: one byte for up to 255 tiles, two
/// otherwise. One-byte Ttlm indices range from 0 to 254 (T.800 Table A.33).
fn tlm_index_bytes(tiles: usize) -> u8 {
    if tiles > 255 { 2 } else { 1 }
}

/// Refuses `tile_parts` tile-parts of `tiles` tiles where TLM cannot list
/// them: Ztlm, one byte, indexes at most 256 segments (T.800 A.7.1).
pub(crate) fn tlm_fits(tile_parts: usize, tiles: usize) -> Result<(), Error> {
    let most = SERIES_SEGMENTS * writer::tlm_per_segment(tlm_index_bytes(tiles));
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
    let mut split = Split::new(PLT_SEGMENT);
    for &l in lens {
        split.unit(length_bytes(l));
    }
    split.segments()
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

/// Component `c`'s Sqcd or Sqcc and its steps, in the order of T.800
/// F.3.1: none for a reversible component; for an irreversible one an
/// exponent and mantissa a subband (expounded), or its LL band's alone
/// (derived), onto `q`. The steps are the first tile's: every tile's bands
/// share them.
fn quantisation(coded: &Coded, plan: &Plan, c: usize, q: &mut Vec<u8>) {
    let (_, bands) = coded.comp_bands(0, c);
    let (style, signalled) = if plan.comps[c].style.reversible {
        (0, bands)
    } else if plan.comps[c].quant.style == QuantisationStyle::Derived {
        // The LL band's step alone, the others derived from it.
        (1, &bands[..1])
    } else {
        (2, bands)
    };
    let steps = signalled.iter().map(|b| (b.eps, b.mant));
    writer::sqcd(q, style, coded.guard_bits[c], steps);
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
    let total: usize = lens.iter().map(|&l| length_bytes(l)).sum();
    total + 5 * plt_segments(lens)
}

/// The bytes the PPT segments for packet headers of `heads` bytes take,
/// split as [`tile_header`] splits them: a segment ends with a whole
/// packet header, so it closes before the header that would take it past
/// [`SERIES_BYTES`]. Each segment adds its marker, length and index.
pub(crate) fn ppt_len(heads: &[u32]) -> usize {
    let mut split = Split::new(SERIES_BYTES);
    let mut total = 0;
    for &h in heads {
        split.unit(h as usize);
        total += h as usize;
    }
    total + 5 * split.segments()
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
    if plt.is_some_and(|lens| plt_segments(lens) > SERIES_SEGMENTS) {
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
            PPT,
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
    out.extend_from_slice(&SOT.to_be_bytes());
    out.extend_from_slice(&[0, 10]);
    out.extend_from_slice(&tile.to_be_bytes());
    out.extend_from_slice(&psot.to_be_bytes());
    out.extend_from_slice(&[part, parts]);
    out.extend_from_slice(&segs);
    if let Some(lens) = plt {
        let mut series = Series::new(PLT, PLT_SEGMENT);
        for &l in lens {
            series.unit(out, length_bytes(l));
            push_length(out, l);
        }
        series.end(out);
    }
    out.extend_from_slice(&SOD.to_be_bytes());
    Ok(())
}

/// Refuses a series of `segments` segments, which `what` names, where
/// their index, one byte, cannot tell them apart.
fn counted(segments: usize, what: &str) -> Result<(), Error> {
    if segments > SERIES_SEGMENTS {
        return Err(Error::InvalidParameter(format!(
            "{segments} {what}: at most {SERIES_SEGMENTS}"
        )));
    }
    Ok(())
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
    let mut series = Series::new(code, SERIES_BYTES);
    let mut at = 0;
    for &h in heads {
        let h = h as usize;
        if h > SERIES_BYTES {
            return Err(Error::InvalidParameter(format!(
                "a packet header of {h} bytes: {what} hold {SERIES_BYTES}"
            )));
        }
        series.unit(out, h);
        out.extend_from_slice(&packed[at..at + h]);
        at += h;
    }
    counted(series.end(out), what)
}

/// PLM segments holding the packet lengths of every tile-part, `parts` in
/// the order written: each tile-part's bytes of lengths (Nplm) and the
/// lengths, a tile-part never split; or an error where one needs more than
/// the 255 bytes Nplm counts, or the lengths more than 256 segments.
pub(crate) fn plm(out: &mut Vec<u8>, parts: &[Vec<u32>]) -> Result<(), Error> {
    let mut series = Series::new(PLM, SERIES_BYTES);
    for (i, lens) in parts.iter().enumerate() {
        let bytes: usize = lens.iter().map(|&l| length_bytes(l)).sum();
        let nplm = u8::try_from(bytes).map_err(|_| {
            Error::InvalidParameter(format!(
                "PLM for tile-part {i}, whose packet lengths take {bytes} bytes: Nplm counts 255"
            ))
        })?;
        series.unit(out, 1 + bytes);
        out.push(nplm);
        for &l in lens {
            push_length(out, l);
        }
    }
    counted(series.end(out), "PLM segments")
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
    // Leave room for Nppm beside any header, even one that is not a
    // tile-part's first.
    const MOST: usize = SERIES_BYTES - 4;
    let mut series = Series::new(PPM, SERIES_BYTES);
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
        let nppm = bytes.to_be_bytes();
        let mut lead = &nppm[..];
        if part.is_empty() {
            series.unit(out, lead.len());
            out.extend_from_slice(lead);
        }
        for &h in part {
            let h = h as usize;
            if h > MOST {
                return Err(Error::InvalidParameter(format!(
                    "a packet header of {h} bytes: PPM segments hold {MOST}"
                )));
            }
            series.unit(out, lead.len() + h);
            out.extend_from_slice(lead);
            out.extend_from_slice(&packed[at..at + h]);
            at += h;
            lead = &[];
        }
    }
    counted(series.end(out), "PPM segments")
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
        let s = SERIES_BYTES as u32;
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
        let s = SERIES_BYTES as u32;
        // Headers that each fill a segment: a tile-part header holds 256
        // of them, the last indexed 255, and not one more.
        let fills = vec![s; 257];
        let packed = vec![0u8; 257 * SERIES_BYTES];
        let mut out = Vec::new();
        let most = &packed[..256 * SERIES_BYTES];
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
        let s = SERIES_BYTES as u32;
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
