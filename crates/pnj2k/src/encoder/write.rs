//! The codestream's marker segments (T.800 Annex A): the main header, the
//! tile-part header, and the packet length segments.

use super::Coded;
use super::plan::Plan;
use crate::Error;
use crate::codestream::CodingStyle;

/// What the main header says beyond the coded blocks.
#[derive(Clone, Debug)]
pub(crate) struct Header<'a> {
    pub(crate) plan: &'a Plan,
    /// Each comment's registration and bytes.
    pub(crate) comments: Vec<(u16, &'a [u8])>,
    pub(crate) layers: u16,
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

/// SOC, SIZ, COD, COC, QCD, QCC, POC and COM, in that order: the image, its
/// tiles and components; the coding style of the first component in COD
/// and of each component that differs from it in a COC; the quantisation
/// of the first component in QCD and of each that differs in a QCC; the
/// progression order changes; the comments.
pub(crate) fn main_header(out: &mut Vec<u8>, h: &Header<'_>, coded: &Coded) {
    let plan = h.plan;
    let siz = &plan.siz;
    out.extend_from_slice(&[0xFF, 0x4F]);
    let mut body = Vec::with_capacity(38 + 3 * siz.components.len());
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
    marker(out, 0xFF51, &body);
    let first = &plan.comps[0];
    body.clear();
    body.push(u8::from(first.precincts) | u8::from(plan.sop) << 1 | u8::from(plan.eph) << 2);
    body.push(progression_byte(plan.progression));
    body.extend_from_slice(&h.layers.to_be_bytes());
    body.push(u8::from(plan.mct));
    spcod(&mut body, &first.style, first.precincts);
    marker(out, 0xFF52, &body);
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
            body.clear();
            comp_bytes(&mut body, c);
            body.push(u8::from(comp.precincts));
            spcod(&mut body, &comp.style, comp.precincts);
            marker(out, 0xFF53, &body);
        }
    }
    let qcd = quantisation(coded, plan, 0);
    marker(out, 0xFF5C, &qcd);
    for c in 1..plan.comps.len() {
        let q = quantisation(coded, plan, c);
        if q != qcd {
            body.clear();
            comp_bytes(&mut body, c);
            body.extend_from_slice(&q);
            marker(out, 0xFF5D, &body);
        }
    }
    // A POC segment holds as many changes as its length allows.
    let entry = if wide { 9 } else { 7 };
    for chunk in plan.pocs.chunks((65_535 - 2) / entry) {
        body.clear();
        for p in chunk {
            body.push(p.res_start);
            comp_bytes(&mut body, usize::from(p.comp_start));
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
        marker(out, 0xFF5F, &body);
    }
    for &(registration, text) in &h.comments {
        let mut com = Vec::with_capacity(2 + text.len());
        com.extend_from_slice(&registration.to_be_bytes());
        com.extend_from_slice(text);
        marker(out, 0xFF64, &com);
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
/// F.3.1: none for a reversible component, an exponent and mantissa a
/// subband for an irreversible one (expounded). The steps are the first
/// tile's: every tile's bands share them.
fn quantisation(coded: &Coded, plan: &Plan, c: usize) -> Vec<u8> {
    let guard = coded.guard_bits[c];
    let (_, bands) = coded.comp_bands(0, c);
    let mut q = Vec::with_capacity(1 + 2 * bands.len());
    if plan.comps[c].style.reversible {
        q.push(guard << 5);
        for b in bands {
            q.push(b.eps << 3);
        }
    } else {
        q.push(guard << 5 | 2);
        for b in bands {
            q.extend_from_slice(&(u16::from(b.eps) << 11 | b.mant).to_be_bytes());
        }
    }
    q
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
    let mut total = 0;
    let mut segments = 1;
    let mut seg = 0;
    for &l in lens {
        let n = plt_bytes(l);
        if seg + n > PLT_SEGMENT {
            segments += 1;
            seg = 0;
        }
        seg += n;
        total += n;
    }
    total + 5 * segments
}

fn plt_bytes(len: u32) -> usize {
    (super::packets::bit_len(len).max(1)).div_ceil(7) as usize
}

/// SOT for tile `tile`'s tile-part `part` of `parts`, of `body` bytes of
/// packets, PLT where given, and SOD; or, writing nothing, an error where
/// the tile-part is longer than SOT's length (Psot) can say.
pub(crate) fn tile_header(
    out: &mut Vec<u8>,
    (tile, part, parts): (u16, u8, u8),
    plt: Option<&[u32]>,
    body: usize,
) -> Result<(), Error> {
    let psot = tile_header_len(plt)
        .checked_add(body)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(Error::InvalidRequest(
            "coded data longer than a tile-part holds",
        ))?;
    out.extend_from_slice(&[0xFF, 0x90, 0, 10]);
    out.extend_from_slice(&tile.to_be_bytes());
    out.extend_from_slice(&psot.to_be_bytes());
    out.extend_from_slice(&[part, parts]);
    if let Some(lens) = plt {
        let mut seg = Vec::new();
        let mut index = 0u8;
        let flush = |seg: &mut Vec<u8>, out: &mut Vec<u8>, index: &mut u8| {
            let mut body = vec![*index];
            body.extend_from_slice(seg);
            marker(out, 0xFF58, &body);
            seg.clear();
            *index = index.wrapping_add(1);
        };
        for &l in lens {
            let n = plt_bytes(l);
            if seg.len() + n > PLT_SEGMENT {
                flush(&mut seg, out, &mut index);
            }
            for i in (0..n).rev() {
                let group = (l >> (7 * i)) as u8 & 0x7F;
                seg.push(if i > 0 { group | 0x80 } else { group });
            }
        }
        flush(&mut seg, out, &mut index);
    }
    out.extend_from_slice(&[0xFF, 0x93]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psot_is_the_tile_parts_length_or_the_write_is_refused() {
        let psot = |out: &[u8]| u32::from_be_bytes([out[6], out[7], out[8], out[9]]);
        let one = (0, 0, 1);
        for body in [0usize, (1 << 32) - 16, (1 << 32) - 15] {
            let mut out = Vec::new();
            tile_header(&mut out, one, None, body).unwrap();
            assert_eq!(u64::from(psot(&out)), 14 + body as u64, "{body}");
        }
        for body in [(1usize << 32) - 14, 1 << 33, usize::MAX] {
            let mut out = Vec::new();
            assert!(tile_header(&mut out, one, None, body).is_err(), "{body}");
            assert!(out.is_empty());
        }
        // Packet lengths count against it too.
        let lens = [1u32; 100];
        let most = (1usize << 32) - 1 - tile_header_len(Some(&lens));
        assert!(tile_header(&mut Vec::new(), one, Some(&lens), most).is_ok());
        assert!(tile_header(&mut Vec::new(), one, Some(&lens), most + 1).is_err());
    }

    #[test]
    fn packet_lengths_take_the_bytes_counted_for_them() {
        // Three-byte lengths fill a segment to 64,998 bytes, so 43,333 of
        // them take three segments, not the two their bytes would fill.
        for (n, len) in [(1, 1), (43_333, 20_000), (13_001, u32::MAX), (100_000, 127)] {
            let lens = vec![len; n];
            let mut out = Vec::new();
            tile_header(&mut out, (0, 0, 1), Some(&lens), 0).unwrap();
            assert_eq!(out.len(), tile_header_len(Some(&lens)), "{n} of {len}");
        }
    }
}
