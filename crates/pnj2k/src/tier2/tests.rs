use super::*;
use crate::tile::Orient;

/// A range near the top of `usize` is measured without wrapping, as on
/// a target whose `usize` is 32 bits.
#[test]
fn ranges_near_the_end_of_usize_do_not_wrap() {
    let top = usize::MAX;
    assert!(!fits(top - 2, 5, top - 1));
    assert!(fits(top - 2, 1, top - 1));
    assert!(!fits(top - 1, 0, top - 2));
    assert!(fits(3, 0, 3));
}

#[test]
fn segments_follow_table_d9() {
    assert_eq!(segment_end(0, 0), u32::MAX);
    assert_eq!(segment_end(block_style::TERMALL, 7), 8);
    let b = block_style::BYPASS;
    assert_eq!(segment_end(b, 0), 10);
    assert_eq!(segment_end(b, 9), 10);
    assert_eq!(segment_end(b, 10), 12);
    assert_eq!(segment_end(b, 11), 12);
    assert_eq!(segment_end(b, 12), 13);
    assert_eq!(segment_end(b, 13), 15);
    assert_eq!(segment_end(b | block_style::TERMALL, 13), 14);
}

fn segment(b: &mut Vec<u8>, code: u16, body: &[u8]) {
    b.extend_from_slice(&code.to_be_bytes());
    b.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    b.extend_from_slice(body);
}

/// A tile of 65,535 layers whose packet headers PPT holds, the first of
/// them unreadable: reading stops there rather than reading the same
/// header again for every later packet.
#[test]
fn an_unreadable_ppt_header_ends_the_tile() {
    use crate::{Codestream, Mode};
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, 0, 0xFF, 0xFF, 0, 0, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    // The header: non-empty, the block included, then zero bit-planes
    // that never end.
    let mut ppt = vec![0, 0b1100_0000];
    ppt.extend_from_slice(&[0; 40]);
    let mut part = Vec::new();
    segment(&mut part, 0xFF61, &ppt);
    part.extend_from_slice(&[0xFF, 0x93, 0, 0, 0, 0]);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&((12 + part.len()) as u32).to_be_bytes());
    b.extend_from_slice(&[0, 1]);
    b.extend_from_slice(&part);
    b.extend_from_slice(&[0xFF, 0xD9]);

    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let p = cs.tile_params(0);
    assert_eq!(p.layers, 0xFFFF);
    let rect = cs.siz.tile_rect(0);
    let mut tile = Tile::default();
    tile.layout(&cs, rect, p).unwrap();
    let mut s = Scratch::default();
    let mut w = Warnings::new(Mode::Lenient);
    let keep = Keep {
        resolutions: &[Some(0)],
        layers: u16::MAX,
        stop: None,
    };
    read(
        &cs,
        &b,
        0,
        rect,
        p,
        &mut tile,
        &keep,
        &[0],
        &mut w,
        &mut s,
        None,
    )
    .unwrap();
    assert!(s.packets <= 2, "{} packets read", s.packets);
    assert!(w.into_vec().contains(&Warning::BadPacketHeader { tile: 0 }));
}

/// The main header of an 8x8 image of `components` components, one tile
/// and one code-block per component, in two layers with no levels, its
/// coding style `scod`.
fn main_header(components: u8, scod: u8) -> Vec<u8> {
    header(components, scod, 2, 0)
}

/// The same, in `layers` layers, its code-blocks of style `style`.
fn header(components: u8, scod: u8, layers: u16, style: u8) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, components]);
    for _ in 0..components {
        siz.extend_from_slice(&[7, 1, 1]);
    }
    segment(&mut b, 0xFF51, &siz);
    let l = layers.to_be_bytes();
    segment(&mut b, 0xFF52, &[scod, 0, l[0], l[1], 0, 0, 4, 4, style, 1]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    b
}

/// Appends tile-part `index` of `count` of tile 0, its length claiming
/// `missing` bytes more than `header` and `body` hold.
fn tile_part(b: &mut Vec<u8>, index: u8, count: u8, header: &[u8], body: &[u8], missing: u32) {
    let len = 12 + header.len() as u32 + 2 + body.len() as u32 + missing;
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0]);
    b.extend_from_slice(&len.to_be_bytes());
    b.extend_from_slice(&[index, count]);
    b.extend_from_slice(header);
    b.extend_from_slice(&[0xFF, 0x93]);
    b.extend_from_slice(body);
}

/// Packet header bits, with a zero bit stuffed after every 0xFF byte
/// (T.800 B.10.1).
#[derive(Default)]
struct HeaderBits {
    out: Vec<u8>,
    byte: u8,
    n: u8,
}

impl HeaderBits {
    fn room(&self) -> u8 {
        if self.out.last() == Some(&0xFF) { 7 } else { 8 }
    }

    fn bits(&mut self, v: u32, n: u32) -> &mut Self {
        for i in (0..n).rev() {
            self.byte = self.byte << 1 | (v >> i & 1) as u8;
            self.n += 1;
            if self.n == self.room() {
                self.out.push(self.byte);
                self.byte = 0;
                self.n = 0;
            }
        }
        self
    }

    fn finish(&mut self) -> Vec<u8> {
        if self.n > 0 {
            self.out.push(self.byte << (self.room() - self.n));
        } else if self.out.last() == Some(&0xFF) {
            self.out.push(0);
        }
        std::mem::take(self).out
    }
}

/// What a read of tile 0's packets gave: each contribution's bytes,
/// passes and layer, and the warnings.
type Read = (Vec<(usize, u32, u16, u16)>, Vec<Warning>);

fn contributions(tile: &Tile) -> Vec<(usize, u32, u16, u16)> {
    let c = tile.contributions.iter();
    c.map(|c| (c.start, c.len, c.passes, c.layer)).collect()
}

/// Reads tile 0's packets from `data` into `tile`, every component,
/// resolution and layer kept, resumably with `resume`. The tile is laid
/// out first where it has not been.
fn read_tile(
    data: &[u8],
    tile: &mut Tile,
    w: &mut Warnings,
    s: &mut Scratch,
    resume: Option<&mut Resume>,
) -> Result<(), Error> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    read_parsed(&cs, data, tile, w, s, resume)
}

/// Reads tile 0's packets from `data`, parsed as `cs`, as
/// [`read_tile`] does.
fn read_parsed(
    cs: &crate::Codestream,
    data: &[u8],
    tile: &mut Tile,
    w: &mut Warnings,
    s: &mut Scratch,
    resume: Option<&mut Resume>,
) -> Result<(), Error> {
    let (p, rect) = (cs.tile_params(0), cs.siz.tile_rect(0));
    if tile.comps.is_empty() {
        tile.layout(cs, rect, p)?;
    }
    let resolutions: Vec<_> = p.comps.iter().map(|c| Some(c.style.levels)).collect();
    let styles: Vec<_> = p.comps.iter().map(|c| c.style.block_style).collect();
    let keep = Keep {
        resolutions: &resolutions,
        layers: u16::MAX,
        stop: None,
    };
    read(cs, data, 0, rect, p, tile, &keep, &styles, w, s, resume)
}

/// What a read of tile 0's packets gave: each contribution's
/// bytes, passes and layer, and whether the data's end cut it, and the
/// warnings.
type Kept = (Vec<(usize, u32, u16, u16, bool)>, Vec<Warning>);

/// Reads tile 0's packets from `data`, resumed in `state` where given,
/// and afresh otherwise, keeping whether each contribution was cut.
fn keeping_cuts(data: &[u8], state: Option<(&mut Tile, &mut Scratch, &mut Resume)>) -> Kept {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let mut w = Warnings::new(Mode::Lenient);
    let (mut own, mut s) = (Tile::default(), Scratch::default());
    let (tile, s, resume) = match state {
        Some((tile, s, resume)) => (tile, s, Some(resume)),
        None => (&mut own, &mut s, None),
    };
    read_parsed(&cs, data, tile, &mut w, s, resume).unwrap();
    let c = tile.contributions.iter();
    let kept = c
        .map(|c| (c.start, c.len, c.passes, c.layer, c.cut))
        .collect();
    (kept, w.into_vec())
}

/// Reads tile 0's packets from `data` afresh.
fn fresh(data: &[u8]) -> Read {
    let mut tile = Tile::default();
    let mut w = Warnings::new(crate::Mode::Lenient);
    read_tile(data, &mut tile, &mut w, &mut Scratch::default(), None).unwrap();
    (contributions(&tile), w.into_vec())
}

/// Reads tile 0's packets from each of `prefixes` of `data` in turn,
/// resumably, and from the whole of `data` afresh.
fn resumed_and_fresh(data: &[u8], prefixes: &[usize]) -> (Read, Read) {
    let mut s = Scratch::default();
    let mut tile = Tile::default();
    let mut resume = Resume::default();
    let mut w = Warnings::new(crate::Mode::Lenient);
    for &len in prefixes.iter().chain([&data.len()]) {
        let r = Some(&mut resume);
        read_tile(&data[..len], &mut tile, &mut w, &mut s, r).unwrap();
    }
    ((contributions(&tile), w.into_vec()), fresh(data))
}

/// Reads tile 0's packets from `data` for a decode that discards
/// `reduce` levels, stopping where such a decode does or, without
/// `stop`, reading on to the end; gives what it read and how many
/// packets.
fn reduced(data: &[u8], reduce: u8, stop: bool) -> (Read, usize) {
    let cs = crate::Codestream::parse(data, crate::Mode::Lenient).unwrap();
    let (p, rect) = (cs.tile_params(0), cs.siz.tile_rect(0));
    let mut tile = Tile::default();
    tile.layout(&cs, rect, p).unwrap();
    let resolutions: Vec<_> = p
        .comps
        .iter()
        .map(|c| Some(c.style.levels - reduce))
        .collect();
    let styles: Vec<_> = p.comps.iter().map(|c| c.style.block_style).collect();
    let keep = Keep {
        resolutions: &resolutions,
        layers: u16::MAX,
        stop: stop.then_some(reduce),
    };
    let mut w = Warnings::new(crate::Mode::Lenient);
    let mut s = Scratch::default();
    read(
        &cs, data, 0, rect, p, &mut tile, &keep, &styles, &mut w, &mut s, None,
    )
    .unwrap();
    ((contributions(&tile), w.into_vec()), s.packets)
}

/// A read for a decode that discards levels stops at the packet after
/// the last of every component's resolutions it keeps, having kept
/// what a read of every packet keeps. Three components, four
/// resolutions and three layers, one precinct each, make 36 packets:
/// in LRCP the read passes over the last layer's resolutions above
/// those kept, and in RPCL over those resolutions whole.
#[test]
fn a_reduced_read_stops_after_the_last_packet_it_keeps() {
    use crate::encode::Layer;
    let pixels: Vec<u8> = (0..64 * 64 * 3).map(|i| (i * 7 % 251) as u8).collect();
    let image = crate::ImageRef::new(&pixels, 64, 64, 64 * 3, 3);
    let layers = [Layer::Bytes(800), Layer::Bytes(2000), Layer::All];
    for (progression, read) in [
        (crate::Progression::Lrcp, [36, 33, 30, 27]),
        (crate::Progression::Rpcl, [36, 27, 18, 9]),
    ] {
        let params = crate::EncodeParams::builder()
            .levels(3)
            .layers(&layers)
            .progression(progression)
            .build()
            .unwrap();
        let data = crate::Encoder::new(params).encode(&image).unwrap();
        for (reduce, packets) in (0u8..).zip(read) {
            let (whole, all) = reduced(&data, reduce, false);
            let (stopped, taken) = reduced(&data, reduce, true);
            assert_eq!(all, 36, "{progression:?}");
            assert_eq!(taken, packets, "{progression:?}, reduce {reduce}");
            assert_eq!(stopped, whole, "{progression:?}, reduce {reduce}");
        }
    }
}

/// Reading resumed prefix by prefix gives at every prefix what a fresh
/// read of it gives. A longer prefix puts back every tag-tree change a
/// cut packet made, as the reader logs them where it decodes inclusion
/// in a precinct of one code-block and of several and where it decodes
/// zero bit-planes: three logs that this holds to one outcome. Here
/// subbands of one code-block and of four, in three layers.
#[test]
fn reading_resumed_at_every_prefix_reads_as_afresh() {
    use crate::encode::Layer;
    let pixels: Vec<u8> = (0..32 * 32).map(|i| ((i * 37) % 251) as u8).collect();
    let image = crate::ImageRef::new(&pixels, 32, 32, 32, 1);
    let layers = [Layer::Bytes(120), Layer::Bytes(300), Layer::All];
    let params = crate::EncodeParams::builder()
        .levels(2)
        .code_blocks(8, 8)
        .layers(&layers)
        .build()
        .unwrap();
    let data = crate::Encoder::new(params).encode(&image).unwrap();
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let first = cs.tile_parts[0].data_start;
    let mut s = Scratch::default();
    let mut tile = Tile::default();
    let mut resume = Resume::default();
    let mut w = Warnings::new(Mode::Lenient);
    for len in first..=data.len() {
        let r = Some(&mut resume);
        read_tile(&data[..len], &mut tile, &mut w, &mut s, r).unwrap();
        let resumed = (contributions(&tile), w.since(0).to_vec());
        assert_eq!(resumed, fresh(&data[..len]), "{len} bytes");
    }
}

/// A code-block takes no contribution past the passes its bit-planes
/// allow, 25 here (Mb is 9), though each layer's header gives it 164
/// passes of no bytes, each a codeword segment of its own; its headers
/// are warned of.
#[test]
fn passes_past_the_bit_planes_close_the_block() {
    let mut b = header(1, 0, 4, block_style::TERMALL);
    let mut body = Vec::new();
    for layer in 0..4 {
        let mut h = HeaderBits::default();
        // Non-empty, the block included, no zero bit-planes when first.
        h.bits(1, 1).bits(1, 1);
        if layer == 0 {
            h.bits(1, 1);
        }
        // 164 passes, no length-bits increment, each of no bytes.
        h.bits(0xFFFF, 16).bits(0, 1);
        for _ in 0..164 {
            h.bits(0, 3);
        }
        body.extend(h.finish());
    }
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (contributions, warnings) = fresh(&b);
    assert_eq!(contributions.len(), 25);
    assert_eq!(warnings, [Warning::TooManyPasses { tile: 0 }]);
}

/// Zero bit-planes as many as Mb, 9 here, leave a code-block no pass:
/// one its header gives it is warned of, and takes no contribution.
#[test]
fn zero_bit_planes_that_reach_mb_leave_no_pass() {
    for (zero, warned) in [(8, false), (9, true)] {
        let mut b = header(1, 0, 1, 0);
        let mut h = HeaderBits::default();
        // Non-empty, the block included, its zero bit-planes, then one
        // pass, no length-bits increment, and no bytes.
        h.bits(1, 1).bits(1, 1).bits(0, zero).bits(1, 1);
        h.bits(0, 1).bits(0, 1).bits(0, 3);
        tile_part(&mut b, 0, 1, &[], &h.finish(), 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (contributions, warnings) = fresh(&b);
        assert_eq!(contributions.len(), usize::from(!warned), "{zero}");
        let expected: &[Warning] = if warned {
            &[Warning::TooManyPasses { tile: 0 }]
        } else {
            &[]
        };
        assert_eq!(warnings, expected, "{zero}");
    }
}

/// An RGN shift of 255, which T.800 Table A.26 allows outside Profiles
/// 0 and 1, has a code-block code Mb + 255 bit-planes, 264 here (Annex
/// H), so that its zero bit-planes (B.10.5) run past 255. They are read
/// whole, and the tile read on; only as many as 264 or more, which
/// leave no plane, give its pass no contribution, and are warned of.
#[test]
fn zero_bit_planes_run_past_255_under_a_region_shift() {
    use crate::{Codestream, DecodeRequest, Decoder, Mode};
    for zero in [254u16, 255, 262, 263, 264, 292] {
        let mut b = header(1, 0, 1, 0);
        segment(&mut b, 0xFF5E, &[0, 0, 255]);
        let mut h = HeaderBits::default();
        // Non-empty, the block included, its zero bit-planes, then one
        // pass, no length-bits increment, and no bytes.
        h.bits(1, 1).bits(1, 1);
        for _ in 0..zero {
            h.bits(0, 1);
        }
        h.bits(1, 1).bits(0, 1).bits(0, 1).bits(0, 3);
        tile_part(&mut b, 0, 1, &[], &h.finish(), 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (tile, warnings) = fresh_tile(&b);
        let cb = tile.blocks[0];
        let planes = zero < 9 + 255;
        assert_eq!((cb.included, cb.zero_planes), (true, zero));
        assert_eq!(cb.passes, u32::from(planes), "{zero}");
        let expected: &[Warning] = if planes {
            &[]
        } else {
            &[Warning::TooManyPasses { tile: 0 }]
        };
        assert_eq!(warnings, expected, "{zero}");
        let cs = Codestream::parse(&b, Mode::Strict).unwrap();
        let decoded = Decoder::new().decode_planes(&cs, &b, &DecodeRequest::new());
        assert_eq!(decoded.is_ok(), planes, "{zero}");
    }
}

/// A header damaged in a tile-part the data cuts short ends the
/// tile-part for every longer prefix too: reading resumed on a longer
/// one does not carry on from where the shorter one ended.
#[test]
fn a_damaged_header_ends_a_cut_tile_part_for_longer_prefixes() {
    let mut b = main_header(1, 0);
    // The first layer's header: non-empty, the block included with no
    // zero bit-planes and one pass, then a length-bits increment cut by
    // a byte after 0xFF with its most significant bit set (B.10.1).
    let damaged = DAMAGED;
    // Read as the second layer's: one pass of four bytes.
    let next = [0x90, 0x12, 0x34, 0x56, 0x78];
    let body = [&damaged[..], &next].concat();
    tile_part(&mut b, 0, 1, &[], &body, 100);
    let (resumed, fresh) = resumed_and_fresh(&b, &[b.len() - next.len()]);
    assert_eq!(fresh, (vec![], vec![Warning::BadPacketHeader { tile: 0 }]));
    assert_eq!(resumed, fresh);
}

/// Where the data ends inside a packet whose later packets' headers PPT
/// holds, reading resumed goes on through them as a fresh read does:
/// here past the contribution it cuts, whose two bytes are kept, to a
/// contribution of no bytes, which the data holds whole.
#[test]
fn reading_goes_on_past_a_cut_packet() {
    let mut b = main_header(2, 0);
    // The first component's first-layer header: one pass of four bytes;
    // the second's: one pass of none; the second layer's: empty.
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE4, 0xE0, 0, 0]);
    tile_part(&mut b, 0, 1, &ppt, &[0x11, 0x22], 100);
    let (resumed, fresh) = resumed_and_fresh(&b, &[b.len() - 1]);
    let kept = vec![(b.len() - 2, 2, 1, 0), (b.len(), 0, 1, 0)];
    assert_eq!(fresh, (kept, vec![]));
    assert_eq!(resumed, fresh);
}

/// What a packet the data cuts short warned of holds for that prefix,
/// as it does for a fresh read of it.
#[test]
fn a_cut_packet_keeps_its_warnings() {
    // Each packet header followed by an EPH marker.
    let mut b = main_header(1, 0x04);
    // The first layer's header: one pass of four bytes, and no EPH.
    tile_part(&mut b, 0, 1, &[], &[0xE4, 0x11, 0x22], 100);
    let (resumed, fresh) = resumed_and_fresh(&b, &[b.len() - 1]);
    let cut = vec![(b.len() - 2, 2, 1, 0)];
    assert_eq!(fresh, (cut, vec![Warning::MissingEph { tile: 0 }]));
    assert_eq!(resumed, fresh);
}

/// The headers of a tile of two tile-parts, each tile-part's PPT
/// segment indexed `first` and `second`, and the first prefix to read
/// it from: up to the second tile-part.
fn ppt_in_two_parts(first: u8, second: u8) -> (Vec<u8>, usize) {
    let mut b = main_header(1, 0);
    // The first layer's header: the block included with no zero
    // bit-planes, one pass of four bytes; the second's: one more pass
    // of four bytes.
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[first, 0xE4]);
    tile_part(&mut b, 0, 2, &ppt, &[0x11, 0x22, 0x33, 0x44], 0);
    let cut = b.len();
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[second, 0xC8]);
    tile_part(&mut b, 1, 2, &ppt, &[0x55, 0x66, 0x77, 0x08], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    (b, cut)
}

/// Packet headers PPT holds run on across a tile's tile-parts: reading
/// resumed once the next tile-part arrives carries on from the header
/// after the last one read, not from the first.
#[test]
fn ppt_headers_resume_where_they_stopped() {
    let (b, cut) = ppt_in_two_parts(0, 1);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(fresh.0.len(), 2);
    assert_eq!(fresh.1, []);
    assert_eq!(resumed, fresh);
}

/// PPT segments of one tile-part header go in the order of their
/// index, which can differ from the order a growing prefix brings them
/// in: reading resumed then reads the tile again.
#[test]
fn an_earlier_ppt_segment_reads_the_tile_again() {
    let mut b = main_header(1, 0);
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE4]);
    tile_part(&mut b, 0, 2, &ppt, &[0x11, 0x22, 0x33, 0x44], 0);
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[1, 0x00]);
    let cut = b.len() + 12 + ppt.len();
    segment(&mut ppt, 0xFF61, &[0, 0xC8]);
    tile_part(&mut b, 1, 2, &ppt, &[0x55, 0x66, 0x77, 0x08], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(fresh.0.len(), 2);
    assert_eq!(resumed, fresh);
}

/// A PPT marker segment appears in the header of the tile-part whose
/// data holds the packets whose headers it holds, or of an earlier one
/// of the tile (T.800 A.7.5). Strict mode refuses one in a later
/// tile-part's header, naming it; lenient mode reads it as before, with
/// no warning. Here a tile of two layers in two tile-parts, a layer
/// each: the headers in each tile-part's own header, both in the first
/// one's, and both in the second one's, which comes after the first
/// layer's data. No prefix of the first two warns in strict mode.
#[test]
fn a_ppt_segment_after_its_packets_data_fails_strict_mode() {
    let two = |first: &[&[u8]], second: &[&[u8]]| {
        let mut b = main_header(1, 0);
        let mut ppt = Vec::new();
        for &body in first {
            segment(&mut ppt, 0xFF61, body);
        }
        tile_part(&mut b, 0, 2, &ppt, &[0x11, 0x22, 0x33, 0x44], 0);
        let at = b.len() + 12;
        let mut ppt = Vec::new();
        for &body in second {
            segment(&mut ppt, 0xFF61, body);
        }
        tile_part(&mut b, 1, 2, &ppt, &[0x55, 0x66, 0x77, 0x08], 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        (b, at)
    };
    let (own, _) = two(&[&[0, 0xE4]], &[&[0, 0xC8]]);
    let (first, _) = two(&[&[0, 0xE4], &[1, 0xC8]], &[]);
    let (late, at) = two(&[], &[&[0, 0xE4], &[1, 0xC8]]);
    for data in [&own, &first] {
        let (tile, warnings) = read_in(data, Mode::Strict).unwrap();
        assert_eq!((passes(&tile), warnings), (vec![2], vec![]));
        let sot = main_header(1, 0).len();
        for len in sot + 14..data.len() {
            let prefix = &data[..len];
            assert!(read_in(prefix, Mode::Strict).is_ok(), "{len} bytes");
        }
    }
    let (tile, warnings) = read_in(&late, Mode::Lenient).unwrap();
    assert_eq!((passes(&tile), warnings), (vec![2], vec![]));
    let misplaced = Warning::MisplacedMarker {
        code: 0xFF61,
        offset: at,
    };
    let strict = read_in(&late, Mode::Strict).map(|_| ());
    assert_eq!(strict, Err(Error::Strict(misplaced)));
}

/// A one-layer header with PPM marker segments holding `chunks`, each
/// a tile-part's packet headers (T.800 A.7.4).
fn ppm_header(chunks: &[&[u8]]) -> Vec<u8> {
    let mut b = header(1, 0, 1, 0);
    let mut ppm = vec![0];
    for chunk in chunks {
        ppm.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
        ppm.extend_from_slice(chunk);
    }
    segment(&mut b, 0xFF60, &ppm);
    b
}

/// Under PPM, a tile whose first tile-part holds no packets, so has no
/// packet headers (Nppm is 0), still reads its headers from PPM.
#[test]
fn ppm_headers_follow_an_empty_first_tile_part() {
    // One pass of four bytes.
    let body = [0x11, 0x22, 0x33, 0x44];
    let mut one = ppm_header(&[&[0xE4]]);
    tile_part(&mut one, 0, 1, &[], &body, 0);
    one.extend_from_slice(&[0xFF, 0xD9]);
    let mut two = ppm_header(&[&[], &[0xE4]]);
    tile_part(&mut two, 0, 2, &[], &[], 0);
    tile_part(&mut two, 1, 2, &[], &body, 0);
    two.extend_from_slice(&[0xFF, 0xD9]);
    let shape = |(c, w): Read| (c.iter().map(|c| (c.1, c.2)).collect::<Vec<_>>(), w);
    assert_eq!(shape(fresh(&one)), (vec![(4, 1)], vec![]));
    assert_eq!(shape(fresh(&two)), shape(fresh(&one)));
}

/// PPM gives every tile-part in the codestream its entry, in order: one
/// skipped for naming no tile takes its own, not the next one's.
#[test]
fn a_skipped_tile_part_takes_its_ppm_entry() {
    let mut b = ppm_header(&[&[0x00], &[0xE4]]);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 7, 0, 0, 0, 14, 0, 1, 0xFF, 0x93]);
    tile_part(&mut b, 0, 1, &[], &[0x11, 0x22, 0x33, 0x44], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (contributions, warnings) = fresh(&b);
    assert_eq!(contributions.len(), 1);
    assert_eq!(warnings, []);
}

/// PPT's indices count within one tile-part header (T.800 A.7.5): a
/// later tile-part's segment indexed 0 follows the earlier tile-part's,
/// as it would were all in the first.
#[test]
fn ppt_indices_count_within_each_header() {
    // One component, two levels: the first resolution's header empty,
    // the second's one pass of two bytes to its HL block, the third's
    // one pass of one byte to its HL block.
    let headers: [&[u8]; 3] = [&[0x00], &[0xE2, 0x00], &[0xE1, 0x00]];
    let ppt = |z: u8, h: &[u8]| {
        let mut b = Vec::new();
        segment(&mut b, 0xFF61, &[&[z], h].concat());
        b
    };
    let build = |second: &[u8]| {
        let mut b = vec![0xFF, 0x4F];
        let mut siz = vec![0, 0];
        for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
            siz.extend_from_slice(&v.to_be_bytes());
        }
        siz.extend_from_slice(&[0, 1, 7, 1, 1]);
        segment(&mut b, 0xFF51, &siz);
        segment(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 2, 4, 4, 0, 1]);
        let mut qcd = vec![0x20, 8 << 3];
        qcd.extend_from_slice(&[9 << 3, 9 << 3, 10 << 3].repeat(2));
        segment(&mut b, 0xFF5C, &qcd);
        let first = [ppt(0, headers[0]), ppt(1, headers[1])].concat();
        let first = if second.is_empty() {
            [first, ppt(2, headers[2])].concat()
        } else {
            first
        };
        tile_part(&mut b, 0, 2, &first, &[0, 0], 0);
        tile_part(&mut b, 1, 2, second, &[0], 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    };
    let shape = |(c, w): Read| -> (Vec<(u32, u16, u16)>, Vec<Warning>) {
        (c.iter().map(|&(_, l, p, y)| (l, p, y)).collect(), w)
    };
    let all_in_first = shape(fresh(&build(&[])));
    assert_eq!(all_in_first, (vec![(2, 1, 0), (1, 1, 0)], vec![]));
    assert_eq!(shape(fresh(&build(&ppt(0, headers[2])))), all_in_first);
}

/// A later tile-part bringing the tile's first PPT segment moves its
/// packet headers there: reading resumed then reads the tile again.
#[test]
fn a_first_ppt_segment_reads_the_tile_again() {
    let mut b = main_header(1, 0);
    tile_part(&mut b, 0, 2, &[], &[0xE4, 0x11, 0x22, 0x33, 0x44], 0);
    let cut = b.len();
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xC8]);
    tile_part(&mut b, 1, 2, &ppt, &[0x55, 0x66, 0x77, 0x08], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(resumed, fresh);
}

/// A packet header PPT holds can run on into a later tile-part's PPT
/// segment: one the packed headers cut short is read again once that
/// tile-part arrives.
#[test]
fn a_ppt_header_cut_short_is_read_again() {
    let mut b = main_header(1, 0);
    // The first layer's header, split between the two segments: one
    // pass of four bytes, its length a bit longer than the default;
    // then the second layer's, empty.
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE9]);
    let first = b.len() + 12;
    tile_part(&mut b, 0, 2, &ppt, &[0x11, 0x22, 0x33, 0x44], 0);
    let cut = b.len();
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[1, 0, 0]);
    tile_part(&mut b, 1, 2, &ppt, &[], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(fresh.0.len(), 1);
    // The first segment ends inside the header (T.800 A.7.5).
    let split = Warning::PackedHeaderSplit {
        code: 0xFF61,
        offset: first,
    };
    assert_eq!(fresh.1, [split]);
    assert_eq!(resumed, fresh);
}

/// PPT headers can run on past a tile-part's data, their packets'
/// bodies in the tile-part after it: a packet read before that
/// tile-part arrives is read again from it once it does.
#[test]
fn ppt_packets_past_a_tile_part_are_read_again() {
    let mut b = main_header(1, 0);
    // Both layers' headers, one pass of four bytes each, in the first
    // tile-part; the second layer's bytes in the second.
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE4, 0xC8]);
    tile_part(&mut b, 0, 2, &ppt, &[0x11, 0x22, 0x33, 0x44], 0);
    let cut = b.len();
    tile_part(&mut b, 1, 2, &[], &[0x55, 0x66, 0x77, 0x08], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(fresh.0.len(), 2);
    assert_eq!(fresh.1, []);
    assert_eq!(resumed, fresh);
}

/// Two layers with an EPH marker after each header: the first layer's
/// packet empty, the second's one pass of four bytes. Gives the data
/// and where the first header ends.
fn eph_after_an_empty_packet() -> (Vec<u8>, usize) {
    let mut b = main_header(1, 0x04);
    // The second header: the block included at the second layer, no
    // zero bit-planes, one pass of four bytes.
    let body = [
        0x00, 0xFF, 0x92, 0xB2, 0x00, 0xFF, 0x92, 0x81, 0x42, 0x24, 0x18,
    ];
    tile_part(&mut b, 0, 1, &[], &body, 0);
    let first = b.len() - body.len() + 1;
    b.extend_from_slice(&[0xFF, 0xD9]);
    (b, first)
}

/// Reading resumed past an EPH marker the shorter prefix had not
/// reached reads as a fresh read of the whole: the packet before it is
/// read again, not taken as whole with the marker missing.
#[test]
fn an_eph_a_prefix_cuts_is_read_again() {
    let (b, first) = eph_after_an_empty_packet();
    let (resumed, fresh) = resumed_and_fresh(&b, &[first, first + 1]);
    assert_eq!(fresh.0.len(), 1);
    assert_eq!(fresh.1, []);
    assert_eq!(resumed, fresh);
}

/// Data that ends before an EPH marker is truncation, not a missing
/// marker.
#[test]
fn an_eph_the_data_has_not_reached_is_not_missing() {
    let (b, first) = eph_after_an_empty_packet();
    for len in [first, first + 1] {
        assert_eq!(fresh(&b[..len]), (vec![], vec![]), "{len} bytes");
    }
}

/// The PPT form: the first layer's header ends the first tile-part's
/// segment and its EPH marker begins the second's.
#[test]
fn an_eph_in_the_next_ppt_segment_is_read_again() {
    let mut b = main_header(1, 0x04);
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE4]);
    let first = b.len() + 12;
    tile_part(&mut b, 0, 2, &ppt, &[0x81, 0x42, 0x24, 0x18], 0);
    let cut = b.len();
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xFF, 0x92, 0xC8, 0xFF, 0x92]);
    tile_part(&mut b, 1, 2, &ppt, &[0x13, 0x57, 0x9B, 0x2E], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(fresh(&b[..cut]), (vec![], vec![]));
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(fresh.0.len(), 2);
    // The EPH marker goes together with its header (T.800 B.10), which
    // the first segment does not end with.
    let split = Warning::PackedHeaderSplit {
        code: 0xFF61,
        offset: first,
    };
    assert_eq!(fresh.1, [split]);
    assert_eq!(resumed, fresh);
}

/// The packed headers of a tile-part of two layers: the first layer's
/// header, two bytes, one pass of four bytes with its length a bit
/// longer than the default; the second layer's, empty; each followed
/// by an EPH marker where `eph`. They lie in PPM marker segments where
/// `ppm`, and otherwise in the tile-part's PPT segments, a segment
/// ending after each of `cuts` bytes of them. Gives the data and where
/// each segment starts.
fn packed_in_segments(ppm: bool, eph: bool, cuts: &[usize]) -> (Vec<u8>, Vec<usize>) {
    let eph_marker: &[u8] = if eph { &EPH } else { &[] };
    let headers = [&[0xE9, 0x00], eph_marker, &[0x00], eph_marker].concat();
    let mut b = main_header(1, if eph { 0x04 } else { 0 });
    let (code, at) = if ppm {
        (0xFF60, b.len())
    } else {
        (0xFF61, b.len() + 12)
    };
    let (mut segments, mut starts) = (Vec::new(), Vec::new());
    let mut from = 0;
    for (z, &to) in cuts.iter().chain([&headers.len()]).enumerate() {
        let mut body = vec![z as u8];
        if ppm && z == 0 {
            body.extend_from_slice(&(headers.len() as u32).to_be_bytes());
        }
        body.extend_from_slice(&headers[from..to]);
        starts.push(at + segments.len());
        segment(&mut segments, code, &body);
        from = to;
    }
    let body = [0x11, 0x22, 0x33, 0x44];
    if ppm {
        b.extend_from_slice(&segments);
        tile_part(&mut b, 0, 1, &[], &body, 0);
    } else {
        tile_part(&mut b, 0, 1, &segments, &body, 0);
    }
    b.extend_from_slice(&[0xFF, 0xD9]);
    (b, starts)
}

/// Every PPM or PPT marker segment ends with a completed packet header
/// (T.800 A.7.4, A.7.5), its EPH marker with it (B.10): each that ends
/// inside one is warned of, by where it starts, and the header is read
/// across its end all the same. Segments that end between headers
/// warn of nothing.
#[test]
fn packed_segments_end_with_whole_headers() {
    for ppm in [true, false] {
        for (eph, cuts, cut) in [
            (false, &[][..], &[][..]),
            // Between the headers.
            (false, &[2], &[]),
            (true, &[4], &[]),
            // Inside the first header, or between it and its EPH
            // marker, or inside that.
            (false, &[1], &[0]),
            (true, &[1], &[0]),
            (true, &[2], &[0]),
            (true, &[3], &[0]),
            // A segment of the header's middle alone ends inside it
            // too; the one after ends where the header does.
            (true, &[1, 3], &[0, 1]),
            (true, &[1, 4, 5], &[0, 2]),
        ] {
            let (b, starts) = packed_in_segments(ppm, eph, cuts);
            let code = if ppm { 0xFF60 } else { 0xFF61 };
            let warnings: Vec<_> = cut
                .iter()
                .map(|&i: &usize| Warning::PackedHeaderSplit {
                    code,
                    offset: starts[i],
                })
                .collect();
            let what = format!("PPM {ppm}, EPH {eph}, cut after {cuts:?}");
            let body = b.len() - 6;
            assert_eq!(fresh(&b), (vec![(body, 4, 1, 0)], warnings), "{what}");
        }
    }
}

/// Strict mode fails on a packed segment that ends inside a packet
/// header, as a decode reads it, though the codestream's headers parse;
/// lenient mode decodes it as it would the headers whole.
#[test]
fn a_packed_segment_cut_inside_a_header_fails_strict_mode() {
    use crate::{Codestream, DecodeRequest, Decoder, Error, Mode};
    for ppm in [true, false] {
        let (whole, _) = packed_in_segments(ppm, true, &[]);
        let (split, starts) = packed_in_segments(ppm, true, &[2]);
        let want = Warning::PackedHeaderSplit {
            code: if ppm { 0xFF60 } else { 0xFF61 },
            offset: starts[0],
        };
        let decode = |data: &[u8], mode| {
            let cs = Codestream::parse(data, mode)?;
            assert_eq!(cs.warnings(), []);
            Decoder::new().decode(&cs, data, &DecodeRequest::new())
        };
        assert_eq!(
            decode(&split, Mode::Strict).err(),
            Some(Error::Strict(want.clone())),
            "PPM {ppm}"
        );
        let lenient = decode(&split, Mode::Lenient).unwrap();
        assert_eq!(lenient.warnings(), [want], "PPM {ppm}");
        let image = decode(&whole, Mode::Strict).unwrap();
        assert_eq!(lenient.as_u8(), image.as_u8(), "PPM {ppm}");
    }
}

/// An SOP marker segment the data cuts short is truncation: the packet
/// after it is read once the rest arrives.
#[test]
fn an_sop_a_prefix_cuts_is_read_again() {
    let mut b = header(1, 0x02, 1, 0);
    let body = [
        0xFF, 0x91, 0x00, 0x04, 0x00, 0x00, 0xE4, 0x11, 0x22, 0x33, 0x44,
    ];
    tile_part(&mut b, 0, 1, &[], &body, 0);
    let start = b.len() - body.len();
    b.extend_from_slice(&[0xFF, 0xD9]);
    for len in start + 1..start + 6 {
        assert_eq!(fresh(&b[..len]), (vec![], vec![]), "{len} bytes");
    }
    let prefixes: Vec<usize> = (start + 1..start + 6).collect();
    let (resumed, fresh) = resumed_and_fresh(&b, &prefixes);
    assert_eq!(fresh.0.len(), 1);
    assert_eq!(resumed, fresh);
}

/// The data of a packet whose header PPM or PPT holds is its SOP
/// marker segment, if any, and its bodies (T.800 A.8.1): an empty one
/// needs none of it. A prefix that ends inside such a packet's SOP
/// marker segment holds the packet as one that ends before it does,
/// and reach does not fall as the prefix grows into the segment. Here
/// three layers: four bytes, an empty packet, then two bytes.
#[test]
fn an_empty_packet_with_its_header_packed_needs_no_sop() {
    let headers: [&[u8]; 3] = [&[0xE4], &[0x00], &[0xC4]];
    for ppm in [false, true] {
        let mut b = if ppm {
            let mut b = header(1, 0x02, 3, 0);
            let mut body = vec![0, 0, 0, 0, 3];
            body.extend(headers.concat());
            segment(&mut b, 0xFF60, &body);
            b
        } else {
            header(1, 0x02, 3, 0)
        };
        let mut ppt = Vec::new();
        if !ppm {
            segment(
                &mut ppt,
                0xFF61,
                &[[0].as_slice(), &headers.concat()].concat(),
            );
        }
        let data = [sop(0), vec![0x11; 4], sop(1), sop(2), vec![0x22; 2]].concat();
        tile_part(&mut b, 0, 1, &ppt, &data, 0);
        let start = b.len() - data.len();
        b.extend_from_slice(&[0xFF, 0xD9]);
        // Layers read whole of each prefix, from the end of the first
        // packet to the last's.
        let layers = |len: usize| {
            let (tile, warnings) = fresh_tile(&b[..len]);
            assert_eq!(warnings, [], "PPM {ppm}, {len} bytes");
            tile.precincts[0].complete
        };
        let first = start + 10;
        for len in first..start + 16 {
            assert_eq!(layers(len), 2, "PPM {ppm}, {len} bytes");
        }
        for len in start + 16..b.len() - 2 {
            assert_eq!(layers(len), 2, "PPM {ppm}, {len} bytes");
        }
        assert_eq!(layers(b.len()), 3, "PPM {ppm}");
        let prefixes: Vec<usize> = (first..b.len()).collect();
        let (resumed, fresh) = resumed_and_fresh(&b, &prefixes);
        assert_eq!(fresh.0.len(), 2, "PPM {ppm}");
        assert_eq!(resumed, fresh, "PPM {ppm}");
    }
}

/// Each layer's end (`Codestream::layer_ends`) is the shortest prefix
/// whose reach holds the layer, where PPM or PPT holds the headers of
/// packets of no bodies in tile-parts after a tile's first: under PPM
/// such a packet is read only once its tile-part's header is, and
/// under PPT once the segment that holds its header is whole. Two
/// tiles of three layers, LRCP over tile-parts by resolution, so that
/// each layer's last packets lie in tile-parts of their own; and one
/// tile of two layers, RLCP over tile-parts by resolution, so that each
/// tile-part's PPT segment holds its resolution's header of layer 0
/// and then that of layer 1, and a small first layer leaves the
/// highest resolution's packet of layer 0 empty: its header ends
/// inside its segment, with PLT and without.
#[test]
fn layer_ends_count_the_tile_parts_of_packets_packed_apart() {
    use crate::encode::{Layer, Markers, TileParts, Tiles};
    use crate::{EncodeParams, Encoder, ImageRef, Mode, Progression};
    let lrcp = [Layer::Bytes(160), Layer::Bytes(600), Layer::All];
    let rlcp = [Layer::Bytes(150), Layer::All];
    let cases = [
        (Markers::PPM, &lrcp[..]),
        (Markers::PPT, &lrcp),
        (Markers::PPM | Markers::SOP, &lrcp),
        (Markers::PPT, &rlcp),
        (Markers::PPT | Markers::PLT, &rlcp),
        (Markers::PPM, &rlcp),
    ];
    for (markers, layers) in cases {
        let one = layers.len() == 2;
        let (w, h) = if one { (64u32, 64u32) } else { (64, 32) };
        let px: Vec<u8> = if one {
            (0..w * h)
                .map(|i| ((i * 37 + i / 64 * 11) % 251) as u8)
                .collect()
        } else {
            (0..w * h).map(|i| (i * 37 % 251) as u8).collect()
        };
        let builder = EncodeParams::builder()
            .levels(2)
            .layers(layers)
            .tile_parts(TileParts::Resolutions)
            .markers(markers);
        let params = if one {
            builder.reversible(true).progression(Progression::Rlcp)
        } else {
            builder.tiles(Tiles::new(32, 32))
        };
        let image = ImageRef::new(&px, w, h, w as usize, 1);
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap();
        let held = |n: usize| {
            let prefix = &bytes[..n];
            Codestream::parse(prefix, Mode::Lenient)
                .and_then(|cs| cs.reach(prefix))
                .ok()
                .and_then(|r| r.layers(0))
                .unwrap_or(0)
        };
        let case = format!("{markers:?}, {} layers", layers.len());
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let ends = cs.layer_ends(&bytes).unwrap();
        assert_eq!(ends.len(), layers.len(), "{case}");
        let mut from = 0;
        for (i, &end) in ends.iter().enumerate() {
            let layer = i as u16 + 1;
            assert!(held(end as usize) >= layer, "{case}: layer {layer}");
            let shortest = (from..=bytes.len()).find(|&n| held(n) >= layer).unwrap();
            assert_eq!(end as usize, shortest, "{case}: layer {layer}");
            from = shortest;
        }
    }
}

/// A tile-part whose length is 0 runs to EOC (T.800 A.4.2): a prefix
/// that ends inside its packet data before EOC is truncation, and
/// the tile-part's end stays open as the prefix grows.
#[test]
fn a_tile_part_of_no_length_cut_short_is_truncation() {
    use crate::{Codestream, Mode};
    let mut b = header(1, 0, 1, 0);
    b.extend_from_slice(&[0xFF, 0x90, 0, 10, 0, 0, 0, 0, 0, 0, 0, 1, 0xFF, 0x93]);
    b.extend_from_slice(&[0xE4, 0x11, 0x22, 0x33, 0x44]);
    let cut = b.len() - 2;
    b.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(fresh(&b[..cut]), (vec![(cut - 2, 2, 1, 0)], vec![]));
    let ends: Vec<usize> = [cut, cut + 1]
        .iter()
        .map(|&len| {
            let cs = Codestream::parse(&b[..len], Mode::Lenient).unwrap();
            cs.tile_parts[0].claimed_end
        })
        .collect();
    assert_eq!(ends[0], ends[1]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut, cut + 1]);
    assert_eq!(fresh.0.len(), 1);
    assert_eq!(resumed, fresh);
}

/// PPT headers whose packets' bodies lie in a tile-part the data has
/// not reached are truncation, not damage.
#[test]
fn ppt_bodies_not_yet_arrived_are_truncation() {
    let mut b = main_header(1, 0);
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE4, 0xC8]);
    tile_part(&mut b, 0, 2, &ppt, &[0x11, 0x22, 0x33, 0x44], 0);
    let (contributions, warnings) = fresh(&b);
    assert_eq!((contributions.len(), warnings), (1, vec![]));
}

/// Reads tile 0's packets from `data` afresh, giving the tile.
fn fresh_tile(data: &[u8]) -> (Tile, Vec<Warning>) {
    let mut tile = Tile::default();
    let mut w = Warnings::new(crate::Mode::Lenient);
    read_tile(data, &mut tile, &mut w, &mut Scratch::default(), None).unwrap();
    (tile, w.into_vec())
}

/// The passes each code-block's contributions hold.
fn passes(tile: &Tile) -> Vec<u32> {
    tile.blocks.iter().map(|b| b.passes).collect()
}

/// An SOP marker segment for packet `n`.
fn sop(n: u16) -> Vec<u8> {
    let n = n.to_be_bytes();
    vec![0xFF, 0x91, 0, 4, n[0], n[1]]
}

/// A header that breaks B.10.1's bit stuffing: a code-block's entry,
/// its length-bits increment running into a byte after 0xFF with its
/// most significant bit set.
const DAMAGED: [u8; 5] = [0xEF, 0xFF, 0x80, 0xFF, 0x7F];

/// A packet of one pass of four bytes, `fill` each.
fn packet(fill: u8) -> Vec<u8> {
    vec![0xE4, fill, fill, fill, fill]
}

/// Three components, one packet each, in two tile-parts: the first
/// holds component 0's packet, then component 1's, the second component
/// 2's. With `sop`, an SOP marker segment begins each packet.
fn three_components(sop_used: bool, first: &[u8]) -> Vec<u8> {
    let mark = |n| if sop_used { sop(n) } else { vec![] };
    let mut b = header(3, if sop_used { 0x02 } else { 0 }, 1, 0);
    let tp0 = [mark(0), first.to_vec(), mark(1), packet(0x13)].concat();
    tile_part(&mut b, 0, 2, &[], &tp0, 0);
    tile_part(&mut b, 1, 2, &[], &[mark(2), packet(0x2A)].concat(), 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// Reads tile 0's packets from `data` afresh in `mode`.
fn read_in(data: &[u8], mode: Mode) -> Result<(Tile, Vec<Warning>), Error> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let mut tile = Tile::default();
    let mut w = Warnings::new(mode);
    read_parsed(&cs, data, &mut tile, &mut w, &mut Scratch::default(), None)?;
    Ok((tile, w.into_vec()))
}

/// An SOP marker segment's length is 4 (T.800 Table A.40), and its
/// packet number counts the tile's packets from 0, modulo 65,536
/// (A.8.1). Strict mode refuses either broken; lenient mode reads past
/// them, as before, with no warning.
#[test]
fn strict_mode_holds_sop_segments_to_their_length_and_number() {
    let good = three_components(true, &packet(0x11));
    let (tile, warnings) = read_in(&good, Mode::Strict).unwrap();
    assert_eq!((passes(&tile), warnings), (vec![1, 1, 1], vec![]));
    // The second packet's SOP marker segment.
    let at = good.len() - 2 - 11 - (12 + 2) - 11;
    assert_eq!(good[at..at + 6], sop(1));
    let mut number = good.clone();
    number[at + 5] = 7;
    let mut length = good.clone();
    length[at + 3] = 5;
    for (data, want) in [
        (
            number,
            Warning::InvalidSegment {
                code: 0xFF91,
                offset: at,
            },
        ),
        (
            length,
            Warning::BadSegmentLength {
                code: 0xFF91,
                offset: at,
            },
        ),
    ] {
        let lenient = read_in(&data, Mode::Lenient).unwrap();
        assert_eq!(
            (passes(&lenient.0), lenient.1),
            (vec![1, 1, 1], vec![]),
            "{want}"
        );
        let strict = read_in(&data, Mode::Strict).map(|_| ());
        assert_eq!(strict, Err(Error::Strict(want.clone())), "{want}");
    }
}

/// A tile's tile-parts hold its packets (T.800 B.11): bytes past the
/// last a codestream whole holds of them are no packet's, and warned
/// of where the first lies, read over in lenient mode and refused in
/// strict. Here four bytes after the tile's last packet, its
/// tile-part's length counting them; a tile-part after the one whose
/// PPT segment holds every header, its bodies with none; and a
/// tile-part with more data than its PPM headers take, in one layer and
/// in two, the second's packet dropped. A prefix that ends there may
/// yet bring the packets, and is not warned of; reading resumed from
/// it once the codestream is whole warns as afresh.
#[test]
fn bytes_past_a_tiles_packets_are_warned_of() {
    let junk = [0x12, 0x34, 0x56, 0x78];
    let mut after = header(1, 0, 1, 0);
    tile_part(
        &mut after,
        0,
        1,
        &[],
        &[packet(0x11), junk.to_vec()].concat(),
        0,
    );
    let first = after.len() - 4;
    after.extend_from_slice(&[0xFF, 0xD9]);
    // The headers of both layers in the first tile-part's PPT, its
    // bodies in the second's data, and none for the third.
    let mut ppt = main_header(1, 0);
    let mut segment_ppt = Vec::new();
    segment(&mut segment_ppt, 0xFF61, &[0, 0xE4, 0x00]);
    tile_part(&mut ppt, 0, 3, &segment_ppt, &[], 0);
    tile_part(&mut ppt, 1, 3, &[], &[0x11; 4], 0);
    tile_part(&mut ppt, 2, 3, &[], &junk, 0);
    let second = ppt.len() - 4;
    ppt.extend_from_slice(&[0xFF, 0xD9]);
    // One header, of four bytes, for a tile-part of eight.
    let mut ppm = ppm_header(&[&[0xE4]]);
    tile_part(&mut ppm, 0, 1, &[], &[[0x11; 4], junk].concat(), 0);
    let third = ppm.len() - 4;
    ppm.extend_from_slice(&[0xFF, 0xD9]);
    // The same in two layers: the PPM headers run out before the walk
    // does, and B.11 drops the second layer's packet.
    let mut dropped = header(1, 0, 2, 0);
    segment(&mut dropped, 0xFF60, &[0, 0, 0, 0, 1, 0xE4]);
    tile_part(&mut dropped, 0, 1, &[], &[[0x11; 4], junk].concat(), 0);
    let fourth = dropped.len() - 4;
    dropped.extend_from_slice(&[0xFF, 0xD9]);
    let cases = [
        (after, first),
        (ppt, second),
        (ppm, third),
        (dropped, fourth),
    ];
    for (data, offset) in cases {
        let want = Warning::TrailingPacketData { offset };
        let (tile, warnings) = read_in(&data, Mode::Lenient).unwrap();
        assert_eq!(tile.contributions.len(), 1, "{want}");
        assert_eq!(warnings, std::slice::from_ref(&want));
        let strict = read_in(&data, Mode::Strict).map(|_| ());
        assert_eq!(strict, Err(Error::Strict(want.clone())));
        // Cut before EOC, the codestream may hold more of the tile.
        let cut = &data[..data.len() - 2];
        assert_eq!(
            read_in(cut, Mode::Strict).map(|(_, w)| w),
            Ok(vec![]),
            "{want}"
        );
        // Read resumably from that prefix on, as afresh.
        let (resumed, fresh) = resumed_and_fresh(&data, &[cut.len()]);
        assert_eq!(fresh.1, std::slice::from_ref(&want));
        assert_eq!(resumed, fresh, "{want}");
    }
}

/// Damage ends the tile where packets carry no SOP marker segments:
/// the packets after it, in its tile-part or a later one, are not read
/// as other packets' bytes.
#[test]
fn damage_ends_the_tile() {
    let (tile, warnings) = fresh_tile(&three_components(false, &packet(0x11)));
    assert_eq!((passes(&tile), warnings), (vec![1, 1, 1], vec![]));
    let (tile, warnings) = fresh_tile(&three_components(false, &DAMAGED));
    assert_eq!(passes(&tile), [0, 0, 0]);
    assert_eq!(warnings, [Warning::BadPacketHeader { tile: 0 }]);
}

/// With SOP marker segments, reading takes up again at a later
/// tile-part from the packet its first SOP numbers.
#[test]
fn damage_resumes_at_a_later_tile_parts_sop() {
    let (tile, warnings) = fresh_tile(&three_components(true, &packet(0x11)));
    assert_eq!((passes(&tile), warnings), (vec![1, 1, 1], vec![]));
    let b = three_components(true, &DAMAGED);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(passes(&tile), [0, 0, 1]);
    assert_eq!(warnings, [Warning::BadPacketHeader { tile: 0 }]);
    // Read resumably up to the second tile-part, then past it.
    let second = b.len() - 2 - 14 - 6 - 5;
    let (resumed, fresh) = resumed_and_fresh(&b, &[second, second + 15, second + 17]);
    assert_eq!(resumed, fresh);
}

/// An SOP marker segment numbering a packet further on than the bytes
/// passed over since the damage could hold is not taken up at: the walk
/// does not pass over tens of thousands of packets for it.
#[test]
fn a_far_sop_is_not_taken_up_at() {
    let mut b = header(1, 0x02, 0xFFFF, 0);
    tile_part(&mut b, 0, 2, &[], &[sop(0), DAMAGED.to_vec()].concat(), 0);
    tile_part(&mut b, 1, 2, &[], &[sop(60000), packet(0x2A)].concat(), 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let mut tile = Tile::default();
    let mut w = Warnings::new(crate::Mode::Lenient);
    let mut s = Scratch::default();
    read_tile(&b, &mut tile, &mut w, &mut s, None).unwrap();
    assert!(s.packets <= 3, "{} packets", s.packets);
    assert_eq!(w.into_vec(), [Warning::BadPacketHeader { tile: 0 }]);
}

/// A precinct whose packet was damaged or passed over has its later
/// packets' headers coded against a state that is not known: they are
/// not read, even at a tile-part an SOP marker segment resumes at.
#[test]
fn a_precinct_past_damage_is_not_read_again() {
    let mut b = header(1, 0x02, 2, 0);
    tile_part(&mut b, 0, 2, &[], &[sop(0), DAMAGED.to_vec()].concat(), 0);
    // The second layer: one more pass of four bytes, though read as the
    // block had never been included, two passes of eight.
    let next = [sop(1), vec![0xC8, 1, 2, 3, 4, 5, 6, 7, 8]].concat();
    tile_part(&mut b, 1, 2, &[], &next, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(passes(&tile), [0]);
    assert_eq!(warnings, [Warning::BadPacketHeader { tile: 0 }]);
}

/// Two layers of one code-block, each of one pass of four bytes, in
/// one tile-part whose length says its data ends `cut` bytes into the
/// second packet; `scod` 0x02 begins each packet with an SOP marker
/// segment and 0x04 ends each header with an EPH marker, under
/// code-block style `style`. Gives the codestream, with EOC, and where
/// its tile-part ends.
fn cut_in_the_second_packet(scod: u8, cut: usize, style: u8) -> (Vec<u8>, usize) {
    let sop_used = scod & 0x02 != 0;
    let eph: &[u8] = if scod & 0x04 != 0 { &EPH } else { &[] };
    let mark = |n| if sop_used { sop(n) } else { vec![] };
    let first = [mark(0), vec![0xE4], eph.to_vec(), vec![0x11; 4]].concat();
    // The second layer's header: one more pass, of four bytes.
    let second = [mark(1), vec![0xC8], eph.to_vec(), vec![0x22; 4]].concat();
    let mut b = header(1, scod, 2, style);
    tile_part(
        &mut b,
        0,
        1,
        &[],
        &[first, second[..cut].to_vec()].concat(),
        0,
    );
    let end = b.len();
    b.extend_from_slice(&[0xFF, 0xD9]);
    (b, end)
}

/// T.800 B.11 lets a tile's last packet be cut short, the tile-part's
/// length saying where: the data of the tile's last tile-part, whole,
/// may end inside a packet's SOP marker segment, header, EPH marker or
/// bodies. That is truncation, not damage. The packets before it are
/// read, of the cut one only the bytes of its bodies the tile-part
/// holds, and nothing is warned of, in the codestream whole as in a
/// prefix of it.
#[test]
fn a_tile_cut_short_as_b11_allows_is_truncation() {
    // A header of two bytes: the block's two more passes, of eight.
    let mut h = HeaderBits::default();
    h.bits(1, 1).bits(1, 1).bits(0b10, 2).bits(0, 1).bits(8, 4);
    let long = h.finish();
    assert_eq!(long.len(), 2);
    for (scod, cut) in [
        // In the bodies, or where they begin.
        (0, 3),
        (0, 1),
        // Inside the EPH marker, or where it begins.
        (0x04, 2),
        (0x04, 1),
        // Inside the SOP marker segment.
        (0x02, 1),
        (0x02, 3),
        (0x02, 5),
        (0x06, 6),
    ] {
        let (b, end) = cut_in_the_second_packet(scod, cut, 0);
        let what = format!("SPcod {scod:#04x}, {cut} bytes of the second packet");
        let (contributions, warnings) = fresh(&b);
        // Cut three bytes in, two of the bodies are held.
        let held = 1 + usize::from((scod, cut) == (0, 3));
        assert_eq!(contributions.len(), held, "{what}");
        assert_eq!(warnings, [], "{what}");
        assert_eq!(fresh(&b[..end]), (contributions, warnings), "{what}");
        let (resumed, fresh) = resumed_and_fresh(&b, &[end - 1, end]);
        assert_eq!(resumed, fresh, "{what}");
    }
    // Inside a header.
    let mut b = header(1, 0, 2, 0);
    tile_part(
        &mut b,
        0,
        1,
        &[],
        &[packet(0x11), long[..1].to_vec()].concat(),
        0,
    );
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (contributions, warnings) = fresh(&b);
    assert_eq!((contributions.len(), warnings), (1, vec![]));
}

/// A read keeps the bytes the data holds of a contribution it cuts
/// short, marked as cut, where the packet's header is whole and some
/// of its bodies are present ([`Cut`]), and no later contribution: at
/// every prefix of two packets of one code-block, each one pass of
/// four bytes, as at none other. Resumed prefix by prefix, the read
/// gives what a fresh one does: a longer prefix reads the cut packet
/// again and puts its cut contribution back. So it does in a
/// tile-component of both kinds of code-block (T.814 Table A.4), where
/// the length of three bits tells the block for one of T.800's passes.
#[test]
fn a_contribution_the_data_cuts_is_kept() {
    for style in [0, block_style::HT | block_style::MIXED] {
        let (b, _) = cut_in_the_second_packet(0, 5, style);
        let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
        let first = cs.tile_parts[0].data_start;
        let (mut tile, mut s, mut resume) =
            (Tile::default(), Scratch::default(), Resume::default());
        for len in first..=b.len() {
            // Each packet a header byte, then its four bytes of bodies.
            let mut want = Vec::new();
            for (layer, header) in [(0u16, first), (1, first + 5)] {
                let bodies = header + 1;
                if len >= bodies + 4 {
                    want.push((bodies, 4, 1, layer, false));
                    continue;
                }
                if len > bodies {
                    want.push((bodies, (len - bodies) as u32, 1, layer, true));
                }
                break;
            }
            let (kept, warnings) = keeping_cuts(&b[..len], None);
            assert_eq!(kept, want, "style {style:#x}, {len} bytes");
            let state = Some((&mut tile, &mut s, &mut resume));
            assert_eq!(
                keeping_cuts(&b[..len], state),
                (want, warnings),
                "style {style:#x}, {len} bytes, resumed"
            );
        }
    }
}

/// The tile's last packet that its tile-part's length cuts short, as
/// T.800 B.11 allows, keeps the bytes of its bodies the tile-part
/// holds, in the codestream whole as in a prefix.
#[test]
fn a_tile_cut_short_as_b11_allows_keeps_its_cut_contribution() {
    // The second packet cut one byte into its bodies, after a header
    // of one byte and, with 0x04, an EPH marker.
    for (scod, cut) in [(0, 2), (0x04, 4)] {
        let (b, end) = cut_in_the_second_packet(scod, cut, 0);
        let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
        let first = cs.tile_parts[0].data_start;
        let eph = if scod & 0x04 != 0 { 2 } else { 0 };
        // Each packet's header, EPH and bodies, one after another.
        let bodies = first + 1 + eph;
        let want = vec![
            (bodies, 4, 1, 0, false),
            (bodies + 4 + 1 + eph, 1, 1, 1, true),
        ];
        assert_eq!(
            keeping_cuts(&b, None),
            (want.clone(), vec![]),
            "SPcod {scod:#04x}"
        );
        assert_eq!(
            keeping_cuts(&b[..end], None),
            (want, vec![]),
            "SPcod {scod:#04x}"
        );
    }
}

/// On real codestreams, a code-block a prefix cuts decodes to the
/// coefficients the whole codestream gives it after as many passes:
/// those the whole file's decoder makes with the rest of the codeword
/// after them, each contribution's bytes whole and every later one's
/// following them. Every texture of `PNJ2K_CORPUS` is cut every 32
/// bytes of its first 8 KiB after the main header, and at 40 lengths
/// spread over the rest; each prefix's first tile cut inside a
/// contribution is checked, through both decoders.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS"]
fn cut_blocks_of_real_prefixes_decode_as_the_whole_codestream_does() {
    use crate::tier1::{self, Faults};
    let dir = std::path::PathBuf::from(std::env::var_os("PNJ2K_CORPUS").expect("PNJ2K_CORPUS"));
    let manifest = std::fs::read_to_string(dir.join("manifest.tsv")).unwrap();
    let files: Vec<&str> = manifest
        .lines()
        .skip(1)
        .filter_map(|l| l.split('\t').next())
        .collect();
    let (mut checked, mut failures) = (0usize, Vec::new());
    for file in files {
        let data = std::fs::read(dir.join(file)).unwrap();
        let whole_cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let start = whole_cs.tile_parts[0].data_start;
        let mut whole = Tile::default();
        let mut w = Warnings::new(Mode::Lenient);
        read_parsed(
            &whole_cs,
            &data,
            &mut whole,
            &mut w,
            &mut Scratch::default(),
            None,
        )
        .unwrap();
        let p = whole_cs.tile_params(0);
        let rest = data.len().saturating_sub(start + 8192);
        let lengths = (start..data.len().min(start + 8192))
            .step_by(32)
            .chain((0..40).map(|i| start + 8192 + rest * i / 40));
        let mut t1 = tier1::Decoder::default();
        for len in lengths.filter(|&l| l < data.len()) {
            let prefix = &data[..len];
            let Ok(cs) = Codestream::parse(prefix, Mode::Lenient) else {
                continue;
            };
            let mut tile = Tile::default();
            let mut w = Warnings::new(Mode::Lenient);
            read_parsed(
                &cs,
                prefix,
                &mut tile,
                &mut w,
                &mut Scratch::default(),
                None,
            )
            .unwrap();
            // The block the prefix cuts, if any, and its subband.
            let cut = tile
                .blocks
                .iter()
                .position(|cb| cb.last != NONE && tile.contributions[cb.last as usize].cut);
            let Some(bi) = cut else { continue };
            let (c, band) = (0..p.comps.len())
                .flat_map(|c| {
                    let tc = &tile.comps[c];
                    let res = tc.res as usize..=(tc.res + u32::from(tc.levels)) as usize;
                    tile.resolutions[res]
                        .iter()
                        .flat_map(|r| r.bands..r.bands + u32::from(r.band_count))
                        .map(move |b| (c, b))
                })
                .map(|(c, b)| (c, tile.bands[b as usize]))
                .find(|(_, b)| {
                    let first = b.blocks as usize;
                    (first..first + (b.bw * b.bh) as usize).contains(&bi)
                })
                .unwrap();
            let cb = tile.blocks[bi];
            let planes = crate::pipeline::block_planes(&band, &cb, 0).unwrap();
            let style = p.comps[c].style.block_style;
            let blk = |contributions| tier1::Block {
                width: cb.rect.width(),
                height: cb.rect.height(),
                orient: band.orient,
                style,
                planes,
                top: planes + u32::from(cb.zero_planes),
                contributions,
                strict: None,
            };
            let held: Vec<_> = tile.block_contributions(&cb).copied().collect();
            let kept = t1.decided_passes(prefix, &blk(&held));
            // The whole file's contributions to the block: the same
            // passes, the rest of the codeword after them.
            let mut left = kept;
            let all: Vec<_> = whole
                .block_contributions(&whole.blocks[bi])
                .map(|&c| {
                    let passes = u32::from(c.passes).min(left);
                    left -= passes;
                    Contribution {
                        passes: passes as u16,
                        ..c
                    }
                })
                .collect();
            let want = {
                t1.decode(&data, &blk(&all));
                let (w, h) = (cb.rect.width() as usize, cb.rect.height() as usize);
                (0..h)
                    .flat_map(|y| (0..w).map(move |x| (x, y)))
                    .map(|(x, y)| t1.coefficient(x, y))
                    .collect::<Vec<_>>()
            };
            for generic in [false, true] {
                let faults = if generic {
                    t1.decode_generic(prefix, &blk(&held))
                } else {
                    t1.decode(prefix, &blk(&held))
                };
                let (w, h) = (cb.rect.width() as usize, cb.rect.height() as usize);
                let got: Vec<_> = (0..h)
                    .flat_map(|y| (0..w).map(move |x| (x, y)))
                    .map(|(x, y)| t1.coefficient(x, y))
                    .collect();
                let alike = |a: &[(u64, bool)], b: &[(u64, bool)]| {
                    a.iter()
                        .zip(b)
                        .all(|(a, b)| a.0 == b.0 && (a.0 == 0 || a.1 == b.1))
                };
                if !alike(&got, &want) || faults != Faults::default() {
                    failures.push(format!(
                        "{file} at {len} bytes, block {bi}, {kept} passes kept, generic {generic}"
                    ));
                }
            }
            checked += 1;
        }
    }
    eprintln!("{checked} cut blocks checked");
    assert!(checked > 0, "no prefix cut a block");
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// A packet cut short where a later tile-part of its tile follows is
/// damage: B.11 lets only the tile's last packet be cut short. While
/// the data ends before that tile-part, the packet may yet be the last,
/// and a longer prefix that brings the tile-part reads it again.
#[test]
fn a_packet_cut_short_before_a_later_tile_part_is_damage() {
    let mut b = header(1, 0, 2, 0);
    tile_part(&mut b, 0, 2, &[], &packet(0x11)[..3], 0);
    let cut = b.len();
    tile_part(&mut b, 1, 2, &[], &[0xC8, 0x22, 0x22, 0x22, 0x22], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let damage = vec![Warning::BadPacketHeader { tile: 0 }];
    assert_eq!(fresh(&b), (vec![], damage));
    // The prefix's packet is truncation, and the bytes it holds of the
    // contribution it cuts are kept; the damaged one keeps none.
    let (held, warnings) = keeping_cuts(&b[..cut], None);
    assert!(matches!(held[..], [(_, 2, 1, 0, true)]), "{held:?}");
    assert_eq!(warnings, []);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(resumed, fresh);
}

/// A POC marker segment of `volumes`, each every resolution and
/// component to `layers` layers in LRCP.
fn poc(b: &mut Vec<u8>, volumes: usize, layers: u16) {
    let l = layers.to_be_bytes();
    let entry = [0, 0, l[0], l[1], 33, 1, 0];
    segment(b, 0xFF5F, &entry.repeat(volumes));
}

/// T.800 A.6.6 allows one POC marker segment in a header: a second, in
/// the main header or a tile-part's, is misplaced and ignored.
#[test]
fn a_second_poc_segment_in_a_header_is_misplaced() {
    use crate::{Codestream, Error, Mode};
    let mut b = header(1, 0, 1, 0);
    poc(&mut b, 1, 1);
    let second = b.len();
    poc(&mut b, 1, 1);
    tile_part(&mut b, 0, 1, &[], &[0x00], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let misplaced = Warning::MisplacedMarker {
        code: 0xFF5F,
        offset: second,
    };
    assert_eq!(cs.warnings(), std::slice::from_ref(&misplaced));
    assert_eq!(cs.tile_params(0).pocs.len(), 1);
    assert_eq!(
        Codestream::parse(&b, Mode::Strict).unwrap_err(),
        Error::Strict(misplaced)
    );

    let mut b = header(1, 0, 1, 0);
    let mut pocs = Vec::new();
    poc(&mut pocs, 1, 1);
    let second = b.len() + 12 + pocs.len();
    poc(&mut pocs, 1, 1);
    tile_part(&mut b, 0, 1, &pocs, &[0x00], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let cs = Codestream::parse(&b, Mode::Lenient).unwrap();
    let misplaced = Warning::MisplacedMarker {
        code: 0xFF5F,
        offset: second,
    };
    assert_eq!(cs.warnings(), [misplaced]);
    assert_eq!(cs.tile_params(0).pocs.len(), 1);
}

/// A tile's walk takes at most `max_progression_volumes` progression
/// volumes, and warns where its POC segments give more, which fails
/// strict mode: here the volume past the limit would hold the tile's
/// one packet. A full POC segment, 9,361 volumes, is walked under the
/// default.
#[test]
fn volumes_past_the_limit_are_warned_of_and_not_walked() {
    use crate::{Codestream, Limits, Mode};
    let build = |empty: usize| {
        let mut b = header(1, 0, 1, 0);
        // Volumes of a component the image lacks give no packet.
        let mut body = [0, 1, 0, 1, 33, 2, 0].repeat(empty);
        body.extend_from_slice(&[0, 0, 0, 1, 33, 1, 0]);
        segment(&mut b, 0xFF5F, &body);
        tile_part(&mut b, 0, 1, &[], &packet(0x11), 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        b
    };
    let read_with = |data: &[u8], mode: Mode, max: u32| {
        let limits = Limits::default().max_progression_volumes(max);
        let cs =
            Codestream::parse(data, crate::ParseOptions::new().mode(mode).limits(limits)).unwrap();
        let mut tile = Tile::default();
        let mut w = Warnings::new(mode);
        read_parsed(&cs, data, &mut tile, &mut w, &mut Scratch::default(), None)
            .map(|()| (contributions(&tile), w.into_vec()))
    };
    let past = Warning::TooManyVolumes { tile: 0 };
    // The most progressions one POC segment holds, 9,361.
    let walked = fresh(&build(9360));
    assert_eq!((walked.0.len(), walked.1), (1, vec![]));
    let default = Limits::default().max_progression_volumes;
    read_with(&build(9360), Mode::Strict, default).unwrap();
    let raised = read_with(&build(3), Mode::Lenient, 4).unwrap();
    assert_eq!((raised.0.len(), raised.1), (1, vec![]));
    let lowered = read_with(&build(3), Mode::Lenient, 3).unwrap();
    assert_eq!(lowered, (vec![], vec![past.clone()]));
    let strict = read_with(&build(3), Mode::Strict, 3);
    assert_eq!(strict, Err(Error::Strict(past)));
    read_with(&build(3), Mode::Strict, 4).unwrap();
}

/// T.803 A.1.11 lets a decoder above Cclass 0 skip packets only for its
/// other limits, and each of a tile's tile-part headers may hold a POC
/// segment of up to 9,361 volumes (T.800 A.6.6). A tile of three
/// tile-parts, each bringing a full segment whose first volume gives
/// the next layer's packet (the rest repeat it, and a packet already
/// included is not included again), is walked whole under the default
/// limits: strict mode reads every packet and decodes it. A limit of
/// one segment's volumes, the default before, leaves the later two
/// packets unread.
#[test]
fn full_poc_segments_in_several_tile_parts_are_walked_whole() {
    use crate::{Codestream, DecodeRequest, Decoder, Limits, Mode};
    let most = 9361;
    assert_eq!(Limits::default().max_progression_volumes, 255 * most);
    let mut b = header(1, 0, 3, 0);
    let bodies = [
        packet(0x11),
        vec![0xC8, 0x22, 0x22, 0x22, 0x22],
        vec![0xC8, 0x33, 0x33, 0x33, 0x33],
    ];
    for (i, body) in (0u8..).zip(&bodies) {
        let mut pocs = Vec::new();
        poc(&mut pocs, most as usize, u16::from(i) + 1);
        // Each segment as long as Lpoc allows.
        assert_eq!(pocs.len(), 4 + 7 * most as usize);
        tile_part(&mut b, i, 3, &pocs, body, 0);
    }
    b.extend_from_slice(&[0xFF, 0xD9]);
    let read = |mode: Mode, limits: Limits| {
        let cs =
            Codestream::parse(&b, crate::ParseOptions::new().mode(mode).limits(limits)).unwrap();
        assert_eq!(cs.tile_params(0).pocs.len(), 3 * most as usize);
        let mut tile = Tile::default();
        let mut w = Warnings::new(mode);
        read_parsed(&cs, &b, &mut tile, &mut w, &mut Scratch::default(), None)?;
        let layers: Vec<u16> = contributions(&tile).iter().map(|c| c.3).collect();
        Ok((layers, w.into_vec()))
    };
    let whole = read(Mode::Strict, Limits::default());
    assert_eq!(whole, Ok((vec![0, 1, 2], vec![])));
    let cs = Codestream::parse(&b, Mode::Strict).unwrap();
    let image = Decoder::new()
        .decode(&cs, &b, &DecodeRequest::new())
        .unwrap();
    assert_eq!(image.warnings(), []);

    let past = Warning::TooManyVolumes { tile: 0 };
    let one = Limits::default().max_progression_volumes(most);
    assert_eq!(read(Mode::Lenient, one), Ok((vec![0], vec![past.clone()])));
    assert_eq!(read(Mode::Strict, one), Err(Error::Strict(past)));
}

/// A 16x8 image of two components, the second sampled `dx` apart
/// across and `dy` down, in one layer with no levels, its COD giving
/// progression `order` and a POC, where `volumes` names any, those
/// volumes: each its first component, the component it ends before and
/// its order. Every packet is empty.
fn sampled(dx: u8, dy: u8, order: u8, volumes: &[(u8, u8, u8)]) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [16u32, 8, 0, 0, 16, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 2, 7, 1, 1, 7, dx, dy]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, &[0, order, 0, 1, 0, 0, 4, 4, 0, 1]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    if !volumes.is_empty() {
        let mut body = Vec::new();
        for &(first, end, order) in volumes {
            body.extend_from_slice(&[0, first, 0, 1, 33, end, order]);
        }
        segment(&mut b, 0xFF5F, &body);
    }
    tile_part(&mut b, 0, 1, &[], &[0, 0], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// T.800 B.12.1.3 has XRsiz and YRsiz powers of two for each component
/// RPCL orders ("must"), and B.12.1.4 for PCRL ("shall"): a tile whose
/// packets follow either over a component sampled otherwise is warned
/// of, which fails strict mode and a strict transcode, and read all the
/// same; a lenient transcode writes the packets in CPRL order, which
/// allows any sampling.
/// The order is COD's where no POC gives volumes, and otherwise each
/// volume's over its components. CPRL (B.12.1.5) has no such rule.
#[test]
fn position_orders_need_sampling_by_powers_of_two() {
    use crate::transcoder::{Repairs, TranscodeParams, Transcoder};
    use crate::{Codestream, DecodeRequest, Decoder, Mode};
    let (lrcp, rlcp, rpcl, pcrl, cprl) = (0, 1, 2, 3, 4);
    let warned = Warning::ProgressionSampling { tile: 0 };
    for (dx, dy, order, volumes, warns) in [
        (3, 1, rpcl, &[][..], true),
        (1, 3, rpcl, &[], true),
        (3, 1, pcrl, &[], true),
        (6, 1, pcrl, &[], true),
        (3, 3, cprl, &[], false),
        (3, 3, lrcp, &[], false),
        (3, 3, rlcp, &[], false),
        (2, 4, rpcl, &[], false),
        (2, 4, pcrl, &[], false),
        // A volume over the second component, or both.
        (3, 1, lrcp, &[(0, 1, lrcp), (1, 2, pcrl)], true),
        (3, 1, lrcp, &[(0, 2, rpcl)], true),
        // A CEpoc of 0 is 256, past the last component.
        (3, 1, lrcp, &[(0, 0, rpcl)], true),
        // Over the first alone, or under a POC that sets COD's aside.
        (3, 1, lrcp, &[(0, 1, rpcl), (1, 2, cprl)], false),
        (3, 1, rpcl, &[(0, 2, lrcp)], false),
    ] {
        let b = sampled(dx, dy, order, volumes);
        let what = format!("{dx}x{dy}, order {order}, volumes {volumes:?}");
        let decode = |mode| {
            let cs = Codestream::parse(&b, mode).unwrap();
            assert_eq!(cs.warnings(), [], "{what}");
            Decoder::new().decode_planes(&cs, &b, &DecodeRequest::new())
        };
        let lenient = decode(Mode::Lenient).unwrap();
        let strict = decode(Mode::Strict);
        // A strict transcode refuses what strict mode refuses; a lenient
        // one repairs it.
        let transcode = |mode| {
            let cs = Codestream::parse(&b, mode).unwrap();
            Transcoder::new(TranscodeParams::new()).transcode_into(&cs, &b, &mut Vec::new())
        };
        let repaired = transcode(Mode::Lenient).unwrap_or_else(|e| panic!("{what}: {e}"));
        let refused = transcode(Mode::Strict);
        if warns {
            assert_eq!(lenient.warnings(), std::slice::from_ref(&warned), "{what}");
            assert_eq!(strict.err(), Some(Error::Strict(warned.clone())), "{what}");
            assert_eq!(refused.err(), Some(Error::Strict(warned.clone())), "{what}");
            let repairs = Repairs::PROGRESSION_SAMPLING | Repairs::HEADERS;
            assert_eq!(repaired.repairs, repairs, "{what}");
        } else {
            assert_eq!(lenient.warnings(), [], "{what}");
            assert_eq!(strict.unwrap().warnings(), [], "{what}");
            refused.unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(repaired.repairs, Repairs::NONE, "{what}");
        }
    }
}

/// PPT's headers run through the tile: where they run out before its
/// packets do in a codestream whole, reading on at a later tile-part
/// carries on where they ran out, so a codestream extended over the
/// same data again reads no header twice.
#[test]
fn ppt_headers_run_out_once() {
    let mut b = header(1, 0, 3, 0);
    // The first layer's header: the block included, no zero bit-planes,
    // one pass of one byte; the second layer's empty; none for the third,
    // which runs out of headers with bytes of its tile-part still left.
    let mut ppt = Vec::new();
    segment(&mut ppt, 0xFF61, &[0, 0xE1, 0x00]);
    tile_part(&mut b, 0, 2, &ppt, &[0x80, 0, 0], 0);
    tile_part(&mut b, 1, 2, &[], &[], 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[b.len()]);
    assert_eq!(fresh.0.len(), 1);
    assert_eq!(resumed, fresh);
}

/// A longer prefix must count newly arrived bytes of a damaged tile-part
/// when deciding whether a later SOP permits resynchronisation. The
/// result must match a fresh read of that prefix. Here the 21st packet's
/// SOP is 18 packets ahead, beyond the cut prefix's 8 damaged bytes but
/// within the complete tile-part's 48.
#[test]
fn a_longer_prefix_counts_the_damaged_tile_parts_bytes() {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [8u32, 8, 0, 0, 8, 8, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    // SOP marker segments, and a precinct for each sample: 64 packets
    // in one layer, each of a precinct of its own.
    segment(&mut b, 0xFF52, &[0x03, 0, 0, 1, 0, 0, 4, 4, 0, 1, 0x00]);
    segment(&mut b, 0xFF5C, &[0x40, 8 << 3]);
    let sop = |n: u16| {
        let mut v = vec![0xFF, 0x91, 0, 4];
        v.extend_from_slice(&n.to_be_bytes());
        v
    };
    // The first packet empty, the second's header damaged, then bytes
    // passed over.
    let mut first = sop(0);
    first.push(0);
    first.extend(sop(1));
    first.extend_from_slice(&[0xFF, 0xA0]);
    first.extend_from_slice(&[0; 40]);
    tile_part(&mut b, 0, 2, &[], &first, 0);
    let cut = b.len() - 40;
    // Reading takes up at the 21st packet: its block included, one pass
    // of one byte.
    let mut second = sop(20);
    second.extend_from_slice(&[0xE1, 0x80]);
    tile_part(&mut b, 1, 2, &[], &second, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (resumed, fresh) = resumed_and_fresh(&b, &[cut]);
    assert_eq!(fresh.0.len(), 1);
    assert_eq!(resumed, fresh);
}

/// The main header of a `width` by `height` image of one 8-bit
/// component in one tile, with COD and QCD bodies.
fn image(width: u32, height: u32, cod: &[u8], qcd: &[u8]) -> Vec<u8> {
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [width, height, 0, 0, width, height, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&[0, 1, 7, 1, 1]);
    segment(&mut b, 0xFF51, &siz);
    segment(&mut b, 0xFF52, cod);
    segment(&mut b, 0xFF5C, qcd);
    b
}

/// Each contribution of `cb`: its bytes, passes and layer.
fn given(tile: &Tile, cb: &CodeBlock) -> Vec<(u32, u16, u16)> {
    let c = tile.block_contributions(cb);
    c.map(|c| (c.len, c.passes, c.layer)).collect()
}

/// The two packet headers of T.800 Table B.5, for a subband of 3 by 2
/// code-blocks in two layers: each code-block's first layer, zero
/// bit-planes, passes, length bits and bytes as the table gives them.
#[test]
fn headers_read_as_table_b5() {
    let mut b = image(12, 8, &[0, 0, 0, 2, 0, 0, 0, 0, 0, 1], &[0x40, 8 << 3]);
    let mut h = HeaderBits::default();
    h.bits(1, 1);
    h.bits(0b111, 3).bits(0b00_0111, 6).bits(0b1100, 4);
    h.bits(0, 1).bits(0b0100, 4);
    h.bits(1, 1).bits(0b01, 2).bits(0b10, 2);
    h.bits(0b10, 2).bits(0b00100, 5);
    h.bits(0, 1).bits(0, 1).bits(0, 1);
    let first = h.finish();
    assert_eq!(first, [0xF1, 0xF0, 0x96, 0x88, 0x00]);
    let mut h = HeaderBits::default();
    h.bits(1, 1);
    h.bits(1, 1).bits(0b1100, 4).bits(0, 1).bits(0b1010, 4);
    h.bits(0, 1);
    h.bits(0b10, 2);
    h.bits(0, 1);
    h.bits(1, 1).bits(1, 1).bits(0, 1).bits(0, 1).bits(0b001, 3);
    h.bits(1, 1).bits(0b00011, 5).bits(0, 1).bits(0, 1);
    h.bits(0b010, 3);
    let second = h.finish();
    assert_eq!(second, [0xF1, 0x49, 0x86, 0x31, 0x00]);
    let body = [first, vec![0x11; 4 + 4], second, vec![0x22; 10 + 1 + 2]].concat();
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, []);
    assert_eq!(tile.blocks.len(), 6);
    let block = |x: usize, y: usize| tile.blocks[y * 3 + x];
    let state = |x, y| {
        let cb = block(x, y);
        (cb.included, cb.zero_planes, cb.lblock, given(&tile, &cb))
    };
    assert_eq!(state(0, 0), (true, 3, 3, vec![(4, 3, 0), (10, 3, 1)]));
    assert_eq!(state(1, 0), (true, 4, 4, vec![(4, 2, 0)]));
    assert_eq!(state(2, 0), (false, 0, 3, vec![]));
    assert_eq!(state(0, 1), (false, 0, 3, vec![]));
    assert_eq!(state(1, 1), (true, 3, 3, vec![(1, 1, 1)]));
    assert_eq!(state(2, 1), (true, 6, 3, vec![(2, 1, 1)]));
    // Each code-block's bytes follow the last's, in raster order.
    let starts = |x, y| -> Vec<usize> {
        let c = tile.block_contributions(&block(x, y));
        c.map(|c| c.start).collect()
    };
    let data = b.len() - 2 - body.len();
    assert_eq!(starts(0, 0), [data + 5, data + 18]);
    assert_eq!(starts(1, 0), [data + 9]);
    assert_eq!(starts(1, 1), [data + 28]);
    assert_eq!(starts(2, 1), [data + 29]);
}

/// The code-block of T.800 B.10.7.1 NOTE 1: 6, 31, 44 and 134 bytes
/// of 1, 9, 2 and 5 passes in successive layers, its length bits
/// growing by two and then by one, from 3 to 6 (Equation B-19).
#[test]
fn lengths_read_as_the_note_of_b10_7_1() {
    let mut b = header(1, 0, 4, 0);
    let mut body = Vec::new();
    let mut h = HeaderBits::default();
    // Non-empty, the block included, no zero bit-planes, one pass.
    h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0, 1);
    h.bits(0, 1).bits(0b110, 3);
    body.extend(h.finish());
    body.extend_from_slice(&[0x11; 6]);
    // Non-empty, the block included, nine passes.
    h.bits(1, 1).bits(1, 1).bits(0b1111_00011, 9);
    h.bits(0, 1).bits(0b01_1111, 6);
    body.extend(h.finish());
    body.extend_from_slice(&[0x22; 31]);
    // Two passes.
    h.bits(1, 1).bits(1, 1).bits(0b10, 2);
    h.bits(0b110, 3).bits(0b10_1100, 6);
    body.extend(h.finish());
    body.extend_from_slice(&[0x33; 44]);
    // Five passes.
    h.bits(1, 1).bits(1, 1).bits(0b1110, 4);
    h.bits(0b10, 2).bits(0b1000_0110, 8);
    body.extend(h.finish());
    body.extend_from_slice(&[0x44; 134]);
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, []);
    let cb = tile.blocks[0];
    assert_eq!(
        given(&tile, &cb),
        [(6, 1, 0), (31, 9, 1), (44, 2, 2), (134, 5, 3)]
    );
    assert_eq!(cb.lblock, 6);
}

/// T.800 B.10.7.1 raises Lblock by every 1 before a 0, and its NOTE 2
/// lets a length be written in more bits than it needs, any number:
/// past 32, a length's bits are read as high bits that are zero and a
/// 32-bit value. Here a 4-byte contribution with Lblock raised to 32,
/// 33, 40, 100 and 1000, alone, in a TERMALL code-block beside one of 2
/// bytes (two passes, each its own segment), and as an HT code-block's
/// cleanup pass; and Part 1's passes in one length read across two
/// fields in a tile-component of both kinds, and there an HT cleanup
/// pass's length past 32 bits.
#[test]
fn lengths_may_take_more_than_32_bits() {
    use crate::{Codestream, DecodeRequest, Decoder, Mode};
    let read = |style: u8, lblock: u32, passes: &[u32]| {
        let mut b = header(1, 0, 1, style);
        let mut h = HeaderBits::default();
        // Non-empty, the block included with no zero bit-planes.
        h.bits(1, 1).bits(1, 1).bits(1, 1);
        if passes.len() == 1 {
            h.bits(0, 1);
        } else {
            h.bits(0b10, 2);
        }
        for _ in 3..lblock {
            h.bits(1, 1);
        }
        h.bits(0, 1);
        for &len in passes {
            for _ in 32..lblock {
                h.bits(0, 1);
            }
            h.bits(len, lblock.min(32));
        }
        let mut body = h.finish();
        body.extend((1..=passes.iter().sum::<u32>()).map(|v| v as u8));
        tile_part(&mut b, 0, 1, &[], &body, 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (tile, warnings) = fresh_tile(&b);
        let cb = tile.blocks[0];
        // Strict mode takes the Part 1 ones whole; HT code-blocks need a
        // CAP marker segment there, and bytes an HT one decodes.
        let strict = style & block_style::HT == 0 && {
            let cs = Codestream::parse(&b, Mode::Strict).unwrap();
            let req = DecodeRequest::new();
            Decoder::new().decode_planes(&cs, &b, &req).is_ok()
        };
        (given(&tile, &cb), cb.lblock, warnings, strict)
    };
    for lblock in [32, 33, 40, 100, 1000] {
        let l = lblock as u16;
        assert_eq!(
            read(0, lblock, &[4]),
            (vec![(4, 1, 0)], l, vec![], true),
            "{lblock}"
        );
        let termall = read(block_style::TERMALL, lblock, &[4, 2]);
        assert_eq!(
            termall,
            (vec![(4, 1, 0), (2, 1, 0)], l, vec![], true),
            "{lblock}"
        );
        let ht = read(block_style::HT, lblock, &[4]);
        assert_eq!(ht, (vec![(4, 1, 0)], l, vec![], false), "{lblock}");
    }
    // In a tile-component of both kinds of code-block (T.814 A.4), two
    // passes in one length of Lblock bits and one more: those of the
    // pass that would be an HT code-block's cleanup pass, a length no
    // HT code-block's begins with (1, or a first bit of 1), and the
    // rest. In 41 bits it is Part 1's 3 bytes; in 33 whose first is 1,
    // 2^32 bytes, which is damage.
    for (lblock, low, more, want) in [(40, 1, 1, Some(3)), (32, 1 << 31, 0, None)] {
        let mut b = header(1, 0, 1, block_style::HT | block_style::MIXED);
        let mut h = HeaderBits::default();
        h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0b10, 2);
        for _ in 3..lblock {
            h.bits(1, 1);
        }
        h.bits(0, 1);
        for _ in 32..lblock {
            h.bits(0, 1);
        }
        h.bits(low, 32).bits(more, 1);
        let mut body = h.finish();
        body.extend_from_slice(&[1, 2, 3]);
        tile_part(&mut b, 0, 1, &[], &body, 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (tile, warnings) = fresh_tile(&b);
        let cb = tile.blocks[0];
        match want {
            Some(len) => {
                assert_eq!(given(&tile, &cb), [(len, 2, 0)]);
                assert_eq!((cb.kind, warnings), (Kind::Part1, vec![]));
            }
            None => assert_eq!(warnings, [Warning::BadPacketHeader { tile: 0 }]),
        }
    }
    // There, two passes whose first field, of more than 32 bits, begins
    // with a 0, as every such length that fits 32 bits does, and holds
    // more than 1: an HT code-block's cleanup pass of 200 bytes, its
    // refinement pass in a field of its own (T.814 A.4), and not
    // T.800's two passes in one length of a bit more. The 200 takes
    // bits past those that shifting a 32-bit length by Lblock's 32 or
    // more could test.
    for lblock in [33, 40, 100] {
        let mut b = header(1, 0, 1, block_style::HT | block_style::MIXED);
        let mut h = HeaderBits::default();
        h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0b10, 2);
        for _ in 3..lblock {
            h.bits(1, 1);
        }
        h.bits(0, 1);
        for len in [200, 3] {
            for _ in 32..lblock {
                h.bits(0, 1);
            }
            h.bits(len, 32);
        }
        let mut body = h.finish();
        body.extend((0..203).map(|v| v as u8));
        tile_part(&mut b, 0, 1, &[], &body, 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (tile, warnings) = fresh_tile(&b);
        let cb = tile.blocks[0];
        assert_eq!(given(&tile, &cb), [(200, 1, 0), (3, 1, 0)], "{lblock}");
        assert_eq!((cb.kind, warnings), (Kind::Ht, vec![]), "{lblock}");
    }
}

/// A length of more than 32 bits whose bits above the last 32 are not
/// all zero is longer than any tile-part holds, and damage; so is
/// Lblock raised past 65,535, the most it is held to.
#[test]
fn a_length_past_32_bits_must_fit_them() {
    for (lblock, high) in [(33, 1), (40, 0x80), (u32::from(u16::MAX) + 1, 0)] {
        let mut b = header(1, 0, 1, 0);
        let mut h = HeaderBits::default();
        h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0, 1);
        for _ in 3..lblock {
            h.bits(1, 1);
        }
        h.bits(0, 1);
        h.bits(high, lblock.saturating_sub(32).min(32)).bits(4, 32);
        let mut body = h.finish();
        body.extend_from_slice(&[1, 2, 3, 4]);
        tile_part(&mut b, 0, 1, &[], &body, 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (tile, warnings) = fresh_tile(&b);
        assert_eq!(given(&tile, &tile.blocks[0]), [], "{lblock}");
        assert_eq!(warnings, [Warning::BadPacketHeader { tile: 0 }], "{lblock}");
    }
}

/// The packet of the NOTE of T.800 B.10.7.2, under selective bypass:
/// after nine passes, the tenth to the fourteenth in codeword segments
/// of 1, 2, 1 and 1 passes and 6, 75, 134 and 192 bytes, the length
/// bits raised once from 3 to 8.
#[test]
fn segment_lengths_read_as_the_note_of_b10_7_2() {
    let mut b = header(1, 0, 2, block_style::BYPASS);
    let mut body = Vec::new();
    let mut h = HeaderBits::default();
    // Non-empty, the block included, no zero bit-planes, nine passes
    // of five bytes.
    h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0b1111_00011, 9);
    h.bits(0, 1).bits(5, 6);
    body.extend(h.finish());
    body.extend_from_slice(&[0x11; 5]);
    // Non-empty, the block included, five passes.
    h.bits(1, 1).bits(1, 1).bits(0b1110, 4);
    h.bits(0b11_1110, 6);
    h.bits(0b0000_0110, 8);
    h.bits(0b0_0100_1011, 9);
    h.bits(0b1000_0110, 8);
    h.bits(0b1100_0000, 8);
    body.extend(h.finish());
    body.extend_from_slice(&[0x22; 6 + 75 + 134 + 192]);
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, []);
    let cb = tile.blocks[0];
    assert_eq!(
        given(&tile, &cb),
        [(5, 9, 0), (6, 1, 1), (75, 2, 1), (134, 1, 1), (192, 1, 1)]
    );
    assert_eq!(cb.lblock, 8);
    let starts: Vec<bool> = tile
        .block_contributions(&cb)
        .map(|c| c.new_segment)
        .collect();
    assert_eq!(starts, [true, false, true, true, true]);
}

/// A precinct that holds no code-block still has a packet in every
/// layer (T.800 B.6, B.9): a 5 by 1 image's third precinct of 2 by 2
/// at the higher resolution holds its last sample, which is low-pass.
/// Its packets passed over, the second layer's would be read from the
/// wrong bytes.
#[test]
fn a_precinct_of_no_code_blocks_has_its_packets() {
    let cod = [1, 0, 0, 2, 0, 1, 4, 4, 0, 1, 0xFF, 0x11];
    let qcd = [0x40, 8 << 3, 9 << 3, 9 << 3, 10 << 3];
    let mut b = image(5, 1, &cod, &qcd);
    let body = [
        // The first layer. The lowest resolution: one pass of one byte.
        &[0xE1, 0x11][..],
        // The first HL code-block: two passes of one byte.
        &[0xF0, 0x40, 0x22],
        // The second: three passes of one byte.
        &[0xF8, 0x10, 0x33],
        // The precinct of no code-blocks.
        &[0x00],
        // The second layer: one more pass of one byte.
        &[0xC2, 0x44],
        // The first HL code-block: one more pass of one byte.
        &[0xC2, 0x55],
        // The second: two more passes of one byte.
        &[0xE0, 0x80, 0x66],
        &[0x00],
    ]
    .concat();
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, []);
    let res = tile.comp_resolutions(0)[1];
    assert_eq!((res.pw, res.ph), (3, 1));
    let last = tile.res_precincts(&res)[2];
    for band in 0..3 {
        let pb = tile.precinct_bands[last.bands as usize + band];
        assert_eq!((pb.bx0, pb.bx1), (0, 0));
    }
    let all: Vec<_> = tile.blocks.iter().map(|cb| given(&tile, cb)).collect();
    assert_eq!(
        all,
        [
            [(1, 1, 0), (1, 1, 1)],
            [(1, 2, 0), (1, 1, 1)],
            [(1, 3, 0), (1, 2, 1)],
        ]
    );
}

/// A packet's subbands go HL, LH, HH (T.800 B.10.8), in its header
/// and its bytes alike: one, two and three passes of as many bytes.
#[test]
fn a_packet_orders_its_subbands_hl_lh_hh() {
    let cod = [0, 0, 0, 1, 0, 1, 4, 4, 0, 1];
    let qcd = [0x40, 8 << 3, 9 << 3, 9 << 3, 10 << 3];
    let mut b = image(8, 8, &cod, &qcd);
    let mut h = HeaderBits::default();
    h.bits(1, 1);
    // Each: the block included, no zero bit-planes, its passes, no
    // more length bits, its bytes.
    h.bits(1, 1).bits(1, 1).bits(0, 1).bits(0, 1).bits(1, 3);
    h.bits(1, 1).bits(1, 1).bits(0b10, 2).bits(0, 1).bits(2, 4);
    h.bits(1, 1).bits(1, 1).bits(0b1100, 4);
    h.bits(0, 1).bits(3, 4);
    let body = [&[0xE1, 0x11][..], &h.finish(), &[0x22; 6]].concat();
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, []);
    let data = b.len() - 2 - 6;
    let got: Vec<_> = tile
        .res_bands(&tile.comp_resolutions(0)[1])
        .iter()
        .map(|band| {
            let cb = tile.band_blocks(band)[0];
            let c = tile.block_contributions(&cb).next().unwrap();
            (band.orient, cb.passes, c.start - data, c.len)
        })
        .collect();
    assert_eq!(
        got,
        [
            (Orient::Hl, 1, 0, 1),
            (Orient::Lh, 2, 1, 2),
            (Orient::Hh, 3, 3, 3),
        ]
    );
}

#[test]
fn contributions_join_their_segments() {
    let mut tile = Tile::default();
    tile.blocks.push(CodeBlock::default());
    let b = block_style::BYPASS;
    add(&mut tile, 0, b, 4, 0..3, 0, false);
    add(&mut tile, 0, b, 6, 3..9, 1, false);
    add(&mut tile, 0, b, 2, 9..10, 2, false);
    add(&mut tile, 0, b, 1, 10..12, 3, false);
    let cb = tile.blocks[0];
    let shape: Vec<(u16, bool)> = tile
        .block_contributions(&cb)
        .map(|c| (c.passes, c.new_segment))
        .collect();
    assert_eq!(shape, [(4, true), (6, false), (2, true), (1, true)]);
    let ranges: Vec<_> = tile
        .block_contributions(&cb)
        .map(super::super::tile::Contribution::range)
        .collect();
    assert_eq!(ranges, [0..3, 3..9, 9..10, 10..12]);
    assert_eq!(cb.passes, 13);
}

/// An HT code-block over four layers (T.814 Annex B): two placeholder
/// passes; a third, the first cleanup pass and a significance
/// propagation pass; the refinement pass and an empty cleanup pass;
/// and an empty significance propagation pass. The cleanup pass's
/// segment takes the placeholders before it in its packet, and its
/// length their bit; the refinement pass goes on the segment of the
/// pass before it.
#[test]
fn ht_segments_read_as_t814_annex_b_lays_them_out() {
    let mut b = header(1, 0, 4, block_style::HT);
    let mut body = Vec::new();
    let mut h = HeaderBits::default();
    // Non-empty, the block included, no zero bit-planes, two passes:
    // neither can be a cleanup pass but the first, so a length of
    // three bits for it, zero, and one more for the two together.
    h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0b10, 2);
    h.bits(0, 1).bits(0, 3).bits(0, 1);
    body.extend(h.finish());
    // Three passes: the second can be a cleanup pass, so two passes of
    // five bytes in four bits, and one of two bytes in three.
    h.bits(1, 1).bits(1, 1).bits(0b1100, 4);
    h.bits(0, 1).bits(5, 4).bits(2, 3);
    body.extend(h.finish());
    body.extend_from_slice(&[0x11; 5 + 2]);
    // Two passes, each a segment's last: three bytes and none.
    h.bits(1, 1).bits(1, 1).bits(0b10, 2);
    h.bits(0, 1).bits(3, 3).bits(0, 3);
    body.extend(h.finish());
    body.extend_from_slice(&[0x22; 3]);
    // One pass of no bytes.
    h.bits(1, 1).bits(1, 1).bits(0, 1);
    h.bits(0, 1).bits(0, 3);
    body.extend(h.finish());
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, []);
    let cb = tile.blocks[0];
    assert_eq!(
        given(&tile, &cb),
        [
            (0, 2, 0),
            (5, 2, 1),
            (2, 1, 1),
            (3, 1, 2),
            (0, 1, 2),
            (0, 1, 3)
        ]
    );
    let begins: Vec<bool> = tile
        .block_contributions(&cb)
        .map(|c| c.new_segment)
        .collect();
    assert_eq!(begins, [true, false, true, false, true, true]);
    assert_eq!((cb.passes, cb.lblock, cb.kind), (8, 3, Kind::Ht));
    assert_eq!(cb.segment_passes, 0);
}

/// Before an HT code-block's first cleanup pass, bytes in passes of
/// which none can be one are damage: here the second pass, after a
/// placeholder.
#[test]
fn ht_bytes_before_a_cleanup_pass_are_damage() {
    let mut b = header(1, 0, 2, block_style::HT);
    let mut body = Vec::new();
    let mut h = HeaderBits::default();
    h.bits(1, 1).bits(1, 1).bits(1, 1).bits(0, 1);
    h.bits(0, 1).bits(0, 3);
    body.extend(h.finish());
    h.bits(1, 1).bits(1, 1).bits(0, 1);
    h.bits(0, 1).bits(4, 3);
    body.extend(h.finish());
    body.extend_from_slice(&[0x11; 4]);
    tile_part(&mut b, 0, 1, &[], &body, 0);
    b.extend_from_slice(&[0xFF, 0xD9]);
    let (tile, warnings) = fresh_tile(&b);
    assert_eq!(warnings, [Warning::BadPacketHeader { tile: 0 }]);
    assert_eq!(given(&tile, &tile.blocks[0]), [(0, 1, 0)]);
}

/// In a tile-component of both kinds of code-block (T.814 Table A.4),
/// a code-block's first segment of bytes tells its kind: an HT
/// code-block's ends with a cleanup pass and holds more than one byte,
/// in a length of more than three bits that begins with a 0. Any other
/// is of T.800's passes, the packet's in one length, as are the
/// segments after it; an HT code-block's lie as its passes do.
///
/// T.800's code-block may have such a length too. Where the cleanup
/// pass is the packet's last, the header reads the same for both, and
/// the bytes tell: an HT cleanup segment's last two give a length
/// within it (T.814 7.1.1), and bytes that give none are T.800's.
/// Bytes that do leave the code-block of either kind while every
/// packet's passes are an HT code-block's in one segment; once a
/// packet's are in two it is the HT code-block it was read as.
#[test]
fn a_segment_of_bytes_tells_a_mixed_code_blocks_kind() {
    // A packet: its header's bits after those that include the block,
    // each a value and how many bits hold it, and its body.
    type Packet<'a> = (&'a [(u32, u32)], Vec<u8>);
    let mixed = block_style::HT | block_style::MIXED;
    // Bytes an HT cleanup segment may be, their last two giving a
    // length of 2, and bytes none is, giving one of 273.
    let cleanup = |n: usize| {
        let mut bytes = vec![0u8; n];
        bytes[n - 2] = 2;
        bytes
    };
    let other = |n: usize| vec![0x11u8; n];
    let read_as = |style: u8, packets: &[Packet<'_>]| {
        let mut b = header(1, 0, packets.len() as u16, style);
        let mut body = Vec::new();
        for (i, (bits, bytes)) in packets.iter().enumerate() {
            let mut h = HeaderBits::default();
            h.bits(1, 1).bits(1, 1);
            if i == 0 {
                h.bits(1, 1);
            }
            for &(v, n) in *bits {
                h.bits(v, n);
            }
            body.extend(h.finish());
            body.extend_from_slice(bytes);
        }
        tile_part(&mut b, 0, 1, &[], &body, 0);
        b.extend_from_slice(&[0xFF, 0xD9]);
        let (tile, warnings) = fresh_tile(&b);
        assert_eq!(warnings, []);
        let cb = tile.blocks[0];
        let begins: Vec<bool> = tile
            .block_contributions(&cb)
            .map(|c| c.new_segment)
            .collect();
        (given(&tile, &cb), begins, cb.kind, cb.lblock)
    };
    let read = |packets: &[Packet<'_>]| read_as(mixed, packets);
    // One pass, a length of four bits that begins with a 0: an HT
    // cleanup pass. Its two refinement passes share a segment, in a
    // length of five bits. T.800's passes read the same, one length a
    // packet.
    assert_eq!(
        read(&[
            (&[(0, 1), (0b10, 2), (5, 4)], cleanup(5)),
            (&[(0b10, 2), (0, 1), (3, 5)], other(3))
        ]),
        (
            vec![(5, 1, 0), (3, 2, 1)],
            vec![true, true],
            Kind::Either,
            4
        )
    );
    // The same lengths over bytes no cleanup segment ends with: of
    // T.800's passes, the two after them on their segment.
    assert_eq!(
        read(&[
            (&[(0, 1), (0b10, 2), (5, 4)], other(5)),
            (&[(0b10, 2), (0, 1), (3, 5)], other(3))
        ]),
        (
            vec![(5, 1, 0), (3, 2, 1)],
            vec![true, false],
            Kind::Part1,
            4
        )
    );
    // Three passes after it are an HT code-block's in two segments,
    // the refinement passes' and the next cleanup pass's: five bits
    // and four, where T.800's three are in five.
    assert_eq!(
        read(&[
            (&[(0, 1), (0b10, 2), (5, 4)], cleanup(5)),
            (&[(0b1100, 4), (0, 1), (3, 5), (2, 4)], other(5))
        ]),
        (
            vec![(5, 1, 0), (3, 2, 1), (2, 1, 1)],
            vec![true, true, true],
            Kind::Ht,
            4
        )
    );
    // And T.800's three, read as such where the first bytes told it
    // for one of T.800's: one length of five bits, of 9 bytes here,
    // which an HT code-block's two lengths would have read as 4 and
    // as many as the next four bits said.
    assert_eq!(
        read(&[
            (&[(0, 1), (0b10, 2), (5, 4)], other(5)),
            (&[(0b1100, 4), (0, 1), (9, 5)], other(9))
        ]),
        (
            vec![(5, 1, 0), (9, 3, 1)],
            vec![true, false],
            Kind::Part1,
            4
        )
    );
    // A length of three bits is no HT code-block's: T.800's passes,
    // and the two after them go on their segment.
    assert_eq!(
        read(&[
            (&[(0, 1), (0, 1), (5, 3)], cleanup(5)),
            (&[(0b10, 2), (0, 1), (6, 4)], other(6))
        ]),
        (
            vec![(5, 1, 0), (6, 2, 1)],
            vec![true, false],
            Kind::Part1,
            3
        )
    );
    // Where every code-block is an HT one (Table A.3), the same bits
    // are a cleanup pass's, whatever the bytes.
    assert_eq!(
        read_as(block_style::HT, &[(&[(0, 1), (0, 1), (5, 3)], other(5))]),
        (vec![(5, 1, 0)], vec![true], Kind::Ht, 3)
    );
    // Nor is a length that begins with a 1, here four passes' in six
    // bits, or one of a single byte.
    assert_eq!(
        read(&[(&[(0b1101, 4), (0b10, 2), (37, 6)], cleanup(37))]),
        (vec![(37, 4, 0)], vec![true], Kind::Part1, 4)
    );
    assert_eq!(
        read(&[(&[(0, 1), (0b10, 2), (1, 4)], other(1))]),
        (vec![(1, 1, 0)], vec![true], Kind::Part1, 4)
    );
    // Three passes: an HT code-block's are a cleanup pass in four bits
    // and two refinement passes in five, and T.800's all three in
    // five, the first four of them those the HT reading took. The two
    // readings part in the header's bits, and it is read as the HT
    // code-block its length says, whatever its bytes.
    assert_eq!(
        read(&[(&[(0b1100, 4), (0b10, 2), (5, 4), (3, 5)], other(8))]),
        (vec![(5, 1, 0), (3, 2, 0)], vec![true, true], Kind::Ht, 4)
    );
    assert_eq!(
        read(&[(&[(0b1100, 4), (0b10, 2), (0b10101, 5)], other(21))]),
        (vec![(21, 3, 0)], vec![true], Kind::Part1, 4)
    );
    // Passes of no bytes tell nothing, and are counted as T.800's
    // until bytes come: here two, then a third placeholder and an HT
    // cleanup pass, or T.800's passes that go on their segment.
    assert_eq!(
        read(&[
            (&[(0b10, 2), (0, 1), (0, 4)], Vec::new()),
            (&[(0b10, 2), (0b10, 2), (6, 5)], cleanup(6))
        ]),
        (
            vec![(0, 2, 0), (6, 2, 1)],
            vec![true, false],
            Kind::Either,
            4
        )
    );
    assert_eq!(
        read(&[
            (&[(0b10, 2), (0, 1), (0, 4)], Vec::new()),
            (&[(0b10, 2), (0b10, 2), (6, 5)], other(6))
        ]),
        (
            vec![(0, 2, 0), (6, 2, 1)],
            vec![true, false],
            Kind::Part1,
            4
        )
    );
    assert_eq!(
        read(&[
            (&[(0b10, 2), (0, 1), (0, 4)], Vec::new()),
            (&[(0b10, 2), (0, 1), (6, 4)], cleanup(6))
        ]),
        (
            vec![(0, 2, 0), (6, 2, 1)],
            vec![true, false],
            Kind::Part1,
            3
        )
    );
}
