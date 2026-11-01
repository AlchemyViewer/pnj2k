//! The codestream's marker segments (T.800 Annex A): the main header, the
//! tile-part header, and the packet length segments.

use super::Coded;
use crate::Error;
use crate::codestream::block_style;

/// What the main header says beyond the coded blocks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Header<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) reversible: bool,
    pub(crate) mct: bool,
    pub(crate) comment: Option<&'a [u8]>,
}

fn marker(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    out.extend_from_slice(body);
}

/// SOC, SIZ, COD, QCD and COM: one tile the image's size, 8-bit unsigned
/// components, LRCP, 64x64 code-blocks with no style flags but bypass where
/// the blocks were coded with it, default precincts.
pub(crate) fn main_header(out: &mut Vec<u8>, h: &Header<'_>, coded: &Coded, layers: u16) {
    out.extend_from_slice(&[0xFF, 0x4F]);
    let mut siz = Vec::with_capacity(38 + 3 * usize::from(coded.comps));
    siz.extend_from_slice(&0u16.to_be_bytes());
    for v in [h.width, h.height, 0, 0, h.width, h.height, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&coded.comps.to_be_bytes());
    for _ in 0..coded.comps {
        siz.extend_from_slice(&[7, 1, 1]);
    }
    marker(out, 0xFF51, &siz);
    let xcb = super::BLOCK_SHIFT as u8 - 2;
    let cod = [
        0,
        0,
        (layers >> 8) as u8,
        layers as u8,
        u8::from(h.mct),
        coded.levels,
        xcb,
        xcb,
        if coded.bypass { block_style::BYPASS } else { 0 },
        u8::from(h.reversible),
    ];
    marker(out, 0xFF52, &cod);
    let mut qcd = Vec::new();
    // The bands of any component in order; every component has the same.
    let bands: Vec<_> = (0..=usize::from(coded.levels))
        .flat_map(|r| coded.res(0, r).1.iter().copied())
        .collect();
    if h.reversible {
        qcd.push(coded.guard_bits << 5);
        for b in &bands {
            qcd.push(b.eps << 3);
        }
    } else {
        qcd.push(coded.guard_bits << 5 | 2);
        for b in &bands {
            qcd.extend_from_slice(&(u16::from(b.eps) << 11 | b.mant).to_be_bytes());
        }
    }
    marker(out, 0xFF5C, &qcd);
    if let Some(text) = h.comment {
        let mut com = Vec::with_capacity(2 + text.len());
        com.extend_from_slice(&1u16.to_be_bytes());
        com.extend_from_slice(text);
        marker(out, 0xFF64, &com);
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

/// SOT for one tile-part of `body` bytes of packets, PLT where given, and
/// SOD; or, writing nothing, an error where the tile-part is longer than
/// SOT's length (Psot) can say.
pub(crate) fn tile_header(
    out: &mut Vec<u8>,
    plt: Option<&[u32]>,
    body: usize,
) -> Result<(), Error> {
    let psot = tile_header_len(plt)
        .checked_add(body)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(Error::InvalidRequest(
            "coded data longer than a tile-part holds",
        ))?;
    out.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    out.extend_from_slice(&psot.to_be_bytes());
    out.extend_from_slice(&[0, 1]);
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
        for body in [0usize, (1 << 32) - 16, (1 << 32) - 15] {
            let mut out = Vec::new();
            tile_header(&mut out, None, body).unwrap();
            assert_eq!(u64::from(psot(&out)), 14 + body as u64, "{body}");
        }
        for body in [(1usize << 32) - 14, 1 << 33, usize::MAX] {
            let mut out = Vec::new();
            assert!(tile_header(&mut out, None, body).is_err(), "{body}");
            assert!(out.is_empty());
        }
        // Packet lengths count against it too.
        let lens = [1u32; 100];
        let most = (1usize << 32) - 1 - tile_header_len(Some(&lens));
        assert!(tile_header(&mut Vec::new(), Some(&lens), most).is_ok());
        assert!(tile_header(&mut Vec::new(), Some(&lens), most + 1).is_err());
    }

    #[test]
    fn packet_lengths_take_the_bytes_counted_for_them() {
        // Three-byte lengths fill a segment to 64,998 bytes, so 43,333 of
        // them take three segments, not the two their bytes would fill.
        for (n, len) in [(1, 1), (43_333, 20_000), (13_001, u32::MAX), (100_000, 127)] {
            let lens = vec![len; n];
            let mut out = Vec::new();
            tile_header(&mut out, Some(&lens), 0).unwrap();
            assert_eq!(out.len(), tile_header_len(Some(&lens)), "{n} of {len}");
        }
    }
}
