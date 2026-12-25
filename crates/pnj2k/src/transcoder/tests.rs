//! Transcodes of codestreams the encoder makes, each decoded against its
//! input.

use super::{Layers, Repairs, TranscodeParams, TranscodeReport, Transcoded, Transcoder, blocks};
use crate::codestream::jp2;
use crate::decode::Samples;
use crate::encode::{
    BlockStyle, Layer, Markers, Profile, ProgressionChange, Roi, TileParts, Tiles,
};
use crate::encode::{ImageRef16, PlanarImage, PlaneRef, Quantisation};
use crate::executor::{Executor, ScopedThreads};
use crate::jp2::Jp2Header;
use crate::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Limits, Mode,
    Progression, Warning,
};

pub(super) const FORMS: [Layers; 3] = [Layers::One, Layers::Kept, Layers::Exact];

/// A noisy gradient with edges, as the encoder's tests draw.
pub(super) fn texture(w: u32, h: u32, channels: u8, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut out = Vec::with_capacity((w * h * u32::from(channels)) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..u32::from(channels) {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = (s >> 24) as i32 % 9 - 4;
                let (x, y, c) = (x as i32, y as i32, c as i32);
                let span = (w.max(h) / 4 + 1) as i32;
                let grad = (x * (40 + 30 * c) + y * (70 - 20 * c)).abs() / span;
                let edge = if (x / 7 + y / 11 + c) % 3 == 0 { 60 } else { 0 };
                out.push((40 + (grad % 150) + edge + noise).clamp(0, 255) as u8);
            }
        }
    }
    out
}

pub(super) fn encode(params: EncodeParams, w: u32, h: u32, channels: u8, seed: u32) -> Vec<u8> {
    let px = texture(w, h, channels, seed);
    let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
    Encoder::new(params).encode(&image).unwrap()
}

pub(super) fn transcode(
    data: &[u8],
    params: TranscodeParams,
) -> Result<(Vec<u8>, TranscodeReport), Error> {
    let cs = Codestream::parse(data, Mode::Lenient)?;
    let mut out = Vec::new();
    let report = Transcoder::new(params).transcode_into(&cs, data, &mut out)?;
    Ok((out, report))
}

/// Every component's samples, unrounded, of a decode of `layers` layers:
/// of a prefix too.
pub(super) fn planes(data: &[u8], layers: u16) -> Vec<Vec<u64>> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().layers(layers).float_planes(true);
    let planes = Decoder::new().decode_planes(&cs, data, &req).unwrap();
    planes
        .planes()
        .iter()
        .map(|p| match p.samples() {
            Samples::F32(v) => v.iter().map(|x| u64::from(x.to_bits())).collect(),
            Samples::F64(v) => v.iter().map(|x| x.to_bits()).collect(),
            Samples::I32(v) => v.iter().map(|&x| x as u64).collect(),
            Samples::I64(v) => v.iter().map(|&x| x as u64).collect(),
        })
        .collect()
}

fn layers_of(data: &[u8]) -> u16 {
    Codestream::parse(data, Mode::Lenient)
        .unwrap()
        .info()
        .layers
}

/// Transcodes `data` in every form and checks each decodes to its samples:
/// at full quality, and for [`Layers::Exact`] at every layer count.
fn assert_exact(data: &[u8], what: &str) {
    let layers = layers_of(data);
    let full = planes(data, layers);
    for form in FORMS {
        let (ht, report) = transcode(data, TranscodeParams::new().layers(form))
            .unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
        let cs = Codestream::parse(&ht, Mode::Strict)
            .unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
        assert!(
            cs.warnings().is_empty(),
            "{what}, {form:?}: {:?}",
            cs.warnings()
        );
        let written = if form == Layers::One { 1 } else { layers };
        assert_eq!(cs.info().layers, written, "{what}, {form:?}");
        assert_eq!(
            (report.layers, report.layers_held),
            (written, layers),
            "{what}"
        );
        assert!(
            planes(&ht, written) == full,
            "{what}, {form:?}: full decode differs"
        );
        if form == Layers::Exact {
            for l in 1..layers {
                assert!(
                    planes(&ht, l) == planes(data, l),
                    "{what}: {l} of {layers} layers differ"
                );
            }
        }
        assert_eq!(report.code_blocks_inexact, 0, "{what}, {form:?}");
    }
}

/// The body of the main header's first marker segment `marker`.
pub(super) fn segment(bytes: &[u8], marker: u16) -> Option<&[u8]> {
    let mut at = 2;
    while at + 4 <= bytes.len() {
        let m = u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        if m == 0xFF90 {
            return None;
        }
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if m == marker {
            return Some(&bytes[at + 4..at + 2 + len]);
        }
        at += 2 + len;
    }
    None
}

fn ccap15(bytes: &[u8]) -> u16 {
    let cap = segment(bytes, 0xFF50).expect("a CAP marker segment");
    u16::from_be_bytes([cap[4], cap[5]])
}

#[test]
fn every_code_block_style_transcodes_exactly() {
    let flags = [
        BlockStyle::NONE,
        BlockStyle::BYPASS,
        BlockStyle::RESET,
        BlockStyle::TERMINATE_ALL,
        BlockStyle::VERTICALLY_CAUSAL,
        BlockStyle::PREDICTABLE,
        BlockStyle::SEGMENTATION,
    ];
    let all = flags.iter().fold(BlockStyle::NONE, |a, &f| a | f);
    for style in flags.into_iter().chain([all]) {
        let lossless = EncodeParams::builder()
            .reversible(true)
            .block_style(style)
            .build()
            .unwrap();
        assert_exact(
            &encode(lossless, 80, 72, 3, 1),
            &format!("{style:?}, lossless"),
        );
        let lossy = EncodeParams::builder()
            .block_style(style)
            .layers(&[Layer::Bytes(1500), Layer::Bytes(5000), Layer::Bytes(15_000)])
            .build()
            .unwrap();
        let bytes = encode(lossy, 80, 72, 3, 2);
        assert_exact(&bytes, &format!("{style:?}, three layers"));
        // VCAUSAL is the one flag an HT code-block takes.
        let (ht, _) = transcode(&bytes, TranscodeParams::new()).unwrap();
        let cod = segment(&ht, 0xFF52).unwrap();
        assert_eq!(cod[8], 0x40 | (style.bits() & 0x08), "{style:?}");
    }
}

#[test]
fn the_second_life_preset_transcodes_exactly() {
    for (w, h, channels) in [(64, 64, 3), (128, 64, 4), (16, 256, 1), (256, 256, 3)] {
        let bytes = encode(EncodeParams::second_life(), w, h, channels, w + h);
        assert_exact(&bytes, &format!("{w}x{h}x{channels}"));
    }
}

#[test]
fn tiles_tile_parts_and_marker_segments_are_kept() {
    let base = || {
        EncodeParams::builder()
            .tiles(Tiles::new(48, 40).offset(0, 0))
            .layers(&[Layer::Bytes(2000), Layer::Bytes(6000), Layer::Bytes(20_000)])
            .precincts(&[(5, 5), (6, 6), (6, 6), (7, 7), (7, 7), (7, 7)])
    };
    let cases = [
        (
            "inline headers, SOP, EPH, TLM, PLT, tile-parts by layer",
            base()
                .tile_parts(TileParts::Layers)
                .markers(Markers::SOP | Markers::EPH | Markers::TLM | Markers::PLT),
        ),
        (
            "PPM and PLM",
            base()
                .tile_parts(TileParts::Resolutions)
                .markers(Markers::PPM | Markers::PLM | Markers::EPH),
        ),
        (
            "PPT, tile-parts by component",
            base()
                .tile_parts(TileParts::Components)
                .markers(Markers::PPT | Markers::SOP),
        ),
        (
            "progression changes",
            base().progression(Progression::Rpcl).progression_changes(&[
                ProgressionChange::new(Progression::Lrcp, 0..2, 0..3, 2),
                ProgressionChange::new(Progression::Pcrl, 0..6, 0..3, 3),
            ]),
        ),
    ];
    for (what, params) in cases {
        let bytes = encode(params.build().unwrap(), 100, 90, 3, 7);
        assert_exact(&bytes, what);
    }
}

/// A codestream taken apart: the main header's marker segments, SOC's
/// marker first, and each tile-part.
pub(super) struct Apart {
    pub(super) main: Vec<Vec<u8>>,
    pub(super) parts: Vec<PartBytes>,
}

/// A tile-part: its tile, its header's marker segments and its bytes
/// after SOD.
#[derive(Clone)]
pub(super) struct PartBytes {
    pub(super) tile: u16,
    pub(super) header: Vec<Vec<u8>>,
    pub(super) body: Vec<u8>,
}

pub(super) fn marker_of(seg: &[u8]) -> u16 {
    u16::from_be_bytes([seg[0], seg[1]])
}

/// The marker segments from `at` up to a marker of `stop`, and where it
/// lies.
fn segments_to(bytes: &[u8], mut at: usize, stop: u16) -> (Vec<Vec<u8>>, usize) {
    let mut segs = Vec::new();
    while marker_of(&bytes[at..]) != stop {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        segs.push(bytes[at..at + 2 + len].to_vec());
        at += 2 + len;
    }
    (segs, at)
}

pub(super) fn take_apart(bytes: &[u8]) -> Apart {
    let (mut main, mut at) = segments_to(bytes, 2, 0xFF90);
    main.insert(0, bytes[..2].to_vec());
    let mut parts = Vec::new();
    while marker_of(&bytes[at..]) == 0xFF90 {
        let tile = u16::from_be_bytes([bytes[at + 4], bytes[at + 5]]);
        let psot = u32::from_be_bytes(bytes[at + 6..at + 10].try_into().unwrap()) as usize;
        let (header, sod) = segments_to(bytes, at + 12, 0xFF93);
        parts.push(PartBytes {
            tile,
            header,
            body: bytes[sod + 2..at + psot].to_vec(),
        });
        at += psot;
    }
    assert_eq!(&bytes[at..], [0xFF, 0xD9]);
    Apart { main, parts }
}

/// The codestream again, each tile-part numbered in its tile in the order
/// they come, each tile's count given, and its PPT segments numbered in
/// each header.
pub(super) fn put_together(a: &Apart) -> Vec<u8> {
    let mut out: Vec<u8> = a.main.concat();
    let count = |t: u16| a.parts.iter().filter(|p| p.tile == t).count() as u8;
    let mut seen = Vec::new();
    for p in &a.parts {
        let index = seen.iter().filter(|&&t| t == p.tile).count() as u8;
        seen.push(p.tile);
        let mut header = Vec::new();
        let mut zppt = 0;
        for seg in &p.header {
            let at = header.len();
            header.extend_from_slice(seg);
            if marker_of(seg) == 0xFF61 {
                header[at + 4] = zppt;
                zppt += 1;
            }
        }
        let psot = (12 + header.len() + 2 + p.body.len()) as u32;
        out.extend_from_slice(&[0xFF, 0x90, 0, 10]);
        out.extend_from_slice(&p.tile.to_be_bytes());
        out.extend_from_slice(&psot.to_be_bytes());
        out.extend_from_slice(&[index, count(p.tile)]);
        out.extend_from_slice(&header);
        out.extend_from_slice(&[0xFF, 0x93]);
        out.extend_from_slice(&p.body);
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

/// Puts tile-parts in the order of their index in their tile, then of
/// their tile, so that tiles take turns; and the PPM entries, one to a
/// tile-part, in that order.
fn take_turns(a: &mut Apart) {
    let mut seen = Vec::new();
    let mut order: Vec<(usize, u16, usize)> = Vec::new();
    for (i, p) in a.parts.iter().enumerate() {
        order.push((seen.iter().filter(|&&t| t == p.tile).count(), p.tile, i));
        seen.push(p.tile);
    }
    order.sort_unstable();
    let ppm: Vec<u8> = a
        .main
        .iter()
        .filter(|s| marker_of(s) == 0xFF60)
        .flat_map(|s| s[5..].to_vec())
        .collect();
    if !ppm.is_empty() {
        let mut entries = Vec::new();
        let mut at = 0;
        while at < ppm.len() {
            let n = u32::from_be_bytes(ppm[at..at + 4].try_into().unwrap()) as usize;
            entries.push(ppm[at..at + 4 + n].to_vec());
            at += 4 + n;
        }
        assert_eq!(entries.len(), a.parts.len());
        let first = a.main.iter().position(|s| marker_of(s) == 0xFF60).unwrap();
        a.main.retain(|s| marker_of(s) != 0xFF60);
        for (z, &(_, _, i)) in order.iter().enumerate() {
            let mut seg = vec![0xFF, 0x60];
            seg.extend_from_slice(&(entries[i].len() as u16 + 3).to_be_bytes());
            seg.push(z as u8);
            seg.extend_from_slice(&entries[i]);
            a.main.insert(first + z, seg);
        }
    }
    a.parts = order.iter().map(|&(_, _, i)| a.parts[i].clone()).collect();
}

/// Packet headers may lie in the PPT segments of a tile-part before the
/// one that holds their packets, and one tile may pack them while another
/// does not (T.800 A.7.5); tiles' tile-parts may take turns, and PPM lists
/// them in the codestream's order (A.7.4). Each transcodes exactly, its
/// headers written where they belong.
#[test]
fn packet_headers_transcode_wherever_they_lie() {
    let params = |markers| {
        EncodeParams::builder()
            .tiles(Tiles::new(48, 40).offset(0, 0))
            .reversible(true)
            .layers(&[Layer::Psnr(30.0), Layer::Psnr(40.0), Layer::All])
            .tile_parts(TileParts::Layers)
            .markers(markers)
            .build()
            .unwrap()
    };
    let packed = encode(params(Markers::PPT), 100, 90, 3, 17);
    let inline = encode(params(Markers::NONE), 100, 90, 3, 17);
    let ppm = encode(params(Markers::PPM), 100, 90, 3, 17);
    let samples = planes(&packed, 3);
    let ppt = take_apart(&packed);
    // Placed where they are, the headers make the same layers.
    assert!(
        planes(&inline, 2) == planes(&packed, 2),
        "the headers' place changes the layers"
    );

    // Tile 0's headers in PPT, the others' in their packets.
    let mut mixed = take_apart(&inline);
    assert_eq!(mixed.main, ppt.main);
    for (m, p) in mixed.parts.iter_mut().zip(&ppt.parts) {
        if p.tile == 0 {
            *m = p.clone();
        }
    }
    // Each tile's PPT segments in its first tile-part's header.
    let mut first = take_apart(&packed);
    let mut lead: Vec<Option<usize>> = Vec::new();
    for i in 0..first.parts.len() {
        let t = usize::from(first.parts[i].tile);
        lead.resize(lead.len().max(t + 1), None);
        let Some(j) = lead[t] else {
            lead[t] = Some(i);
            continue;
        };
        let moved: Vec<Vec<u8>> = first.parts[i]
            .header
            .extract_if(.., |s| marker_of(s) == 0xFF61)
            .collect();
        first.parts[j].header.extend(moved);
    }
    // Each tile's last tile-part's PPT segments in the header before.
    let mut ahead = take_apart(&packed);
    for i in 1..ahead.parts.len() {
        let tile = ahead.parts[i].tile;
        let last = ahead.parts[i + 1..].iter().all(|p| p.tile != tile);
        if last && ahead.parts[i - 1].tile == tile {
            let moved: Vec<Vec<u8>> = ahead.parts[i]
                .header
                .extract_if(.., |s| marker_of(s) == 0xFF61)
                .collect();
            ahead.parts[i - 1].header.extend(moved);
        }
    }
    let mut turns = take_apart(&packed);
    take_turns(&mut turns);
    let mut ppm_turns = take_apart(&ppm);
    take_turns(&mut ppm_turns);
    let mut mixed_turns = take_apart(&put_together(&mixed));
    take_turns(&mut mixed_turns);

    for (what, input) in [
        ("PPT in tile 0 alone", &mixed),
        ("PPT in each tile's first tile-part", &first),
        ("PPT a tile-part ahead", &ahead),
        ("PPT, tiles taking turns", &turns),
        ("PPM, tiles taking turns", &ppm_turns),
        ("PPT in tile 0 alone, tiles taking turns", &mixed_turns),
    ] {
        let bytes = put_together(input);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{what}: {:?}", cs.warnings());
        assert!(planes(&bytes, 3) == samples, "{what}: the input");
        assert_exact(&bytes, what);
    }
}

/// The one code-block of a codestream of one layer: its zero bit-planes,
/// its passes and its codeword.
pub(super) struct OneBlock {
    pub(super) zero_planes: u32,
    pub(super) passes: u32,
    pub(super) codeword: Vec<u8>,
}

/// Reads the one packet of a codestream of one tile-part, one layer and one
/// code-block (B.10).
pub(super) fn one_block(a: &Apart) -> OneBlock {
    let body = &a.parts[0].body;
    // The header's bits, a zero bit stuffed after each 0xFF left out
    // (B.10.1), each with the byte it lies in.
    let mut bits = Vec::new();
    for (i, &b) in body.iter().enumerate() {
        let n = if i > 0 && body[i - 1] == 0xFF { 7 } else { 8 };
        bits.extend((0..n).rev().map(|k| (u32::from(b >> k & 1), i)));
    }
    let mut at = 0;
    let mut read = |n: u32| {
        let v = bits[at..at + n as usize]
            .iter()
            .fold(0, |v, &(b, _)| v << 1 | b);
        at += n as usize;
        v
    };
    // Not empty; included in layer 0, a tree of one node; its zero
    // bit-planes; its passes (Table B.4); Lblock; the length.
    assert_eq!(read(2), 0b11);
    let mut zero_planes = 0;
    while read(1) == 0 {
        zero_planes += 1;
    }
    let passes = match read(1) {
        0 => 1,
        _ => match read(1) {
            0 => 2,
            _ => match read(2) {
                3 => match read(5) {
                    31 => 37 + read(7),
                    v => 6 + v,
                },
                v => 3 + v,
            },
        },
    };
    let mut lblock = 3;
    while read(1) == 1 {
        lblock += 1;
    }
    let len = read(lblock + passes.ilog2()) as usize;
    let mut end = bits[at - 1].1 + 1;
    if body[end - 1] == 0xFF {
        end += 1;
    }
    assert_eq!(end + len, body.len(), "one packet");
    OneBlock {
        zero_planes,
        passes,
        codeword: body[end..].to_vec(),
    }
}

/// The codestream `a`, of one code-block `blk`, in two layers: its first
/// `p0` passes in the first, with the first `l0` bytes of its codeword, and
/// its passes up to `p1` in the second, with the rest of its bytes.
fn two_layers(a: &Apart, blk: &OneBlock, p0: u32, l0: usize, p1: u32) -> Vec<u8> {
    let layers = [(p0, &blk.codeword[..l0]), (p1 - p0, &blk.codeword[l0..])];
    in_layers(a, blk, &layers)
}

/// The codestream `a`, of one code-block `blk`, in a layer for each of
/// `layers`, which gives the passes and the bytes the block has in it.
pub(super) fn in_layers(a: &Apart, blk: &OneBlock, layers: &[(u32, &[u8])]) -> Vec<u8> {
    use crate::encoder::packets::{BitWriter, TagTree, UNKNOWN};
    let mut a = Apart {
        main: a.main.clone(),
        parts: a.parts.clone(),
    };
    let cod = a.main.iter_mut().find(|s| marker_of(s) == 0xFF52).unwrap();
    cod[6..8].copy_from_slice(&(layers.len() as u16).to_be_bytes());
    let mut body = Vec::new();
    let mut inclusion = TagTree::new(1, 1, UNKNOWN);
    let mut zero = TagTree::new(1, 1, UNKNOWN);
    inclusion.lower(0, 0, 0);
    zero.lower(0, 0, blk.zero_planes);
    let mut lblock = 3;
    for (layer, &(passes, bytes)) in layers.iter().enumerate() {
        let mut bits = BitWriter::default();
        bits.clear();
        bits.put(1);
        if layer == 0 {
            inclusion.encode(&mut bits, 0, 0, 1);
            zero.encode(&mut bits, 0, 0, u32::MAX);
        } else {
            bits.put(1);
        }
        bits.passes(passes);
        let len = bytes.len() as u32;
        while lblock + passes.ilog2() < 32 - len.leading_zeros() {
            bits.put(1);
            lblock += 1;
        }
        bits.put(0);
        bits.bits(len, lblock + passes.ilog2());
        bits.finish();
        body.extend_from_slice(&bits.out);
        body.extend_from_slice(bytes);
    }
    a.parts[0].body = body;
    put_together(&a)
}

/// A Part 1 encoder may end a layer inside a codeword segment where a
/// decoder of that layer alone reads the segment's last symbols otherwise
/// than it does with the next layer's bytes after them (T.800 D.4.3 leaves
/// the length of a pass not terminated to the encoder). Each layer of Exact
/// still decodes as the input's does: its set is coded from a decode of its
/// own layers.
#[test]
fn exact_layers_decode_as_the_input_where_a_segment_is_cut_short() {
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(0)
        .code_blocks(32, 32)
        .build()
        .unwrap();
    let a = take_apart(&encode(params, 32, 32, 1, 5));
    let blk = one_block(&a);
    let all = blk.passes;
    let n = blk.codeword.len();
    // A cut of the first `p0` passes that a decode of the first layer
    // reads otherwise than a decode of both: the most bytes that do.
    let short = |p0: u32, p1: u32| {
        let whole = planes(&two_layers(&a, &blk, p0, n, p1), 1);
        (1..n)
            .rev()
            .map(|l0| (l0, two_layers(&a, &blk, p0, l0, p1)))
            .find(|(_, bytes)| planes(bytes, 1) != whole)
            .unwrap_or_else(|| panic!("no cut of {p0} passes decodes otherwise"))
    };
    // A first layer that ends after a refinement pass, so that its HT set
    // is one no later layer refines; the second, every pass after it.
    for p0 in [6, 9, 12] {
        assert!(p0 + 3 < all, "{p0} of {all} passes");
        let (l0, bytes) = short(p0, all);
        assert_exact(&bytes, &format!("{p0} passes in {l0} of {n} bytes"));
    }
    // A first layer that ends after a cleanup pass, or after the SigProp
    // pass that follows it, and a second that takes the rest of the
    // refinement passes of the plane below and no more: the HT set both
    // take cannot decode as each does, and is coded as the second decodes
    // it, so that the full quality is the input's. The report counts the
    // block, as Exact's alone: where the first layer ends after the SigProp
    // pass, its cut falls in that pass, so that the set's cleanup pass
    // codes alike and its SigProp pass does not. And the same cut with the
    // segment's every byte in the first layer decodes alike, and is not
    // counted.
    for (p0, p1) in [(7, 9), (8, 9)] {
        let (_, bytes) = short(p0, p1);
        let full = planes(&bytes, 2);
        for form in FORMS {
            let (ht, report) = transcode(&bytes, TranscodeParams::new().layers(form)).unwrap();
            let written = if form == Layers::One { 1 } else { 2 };
            assert!(planes(&ht, written) == full, "{p0} passes, {form:?}");
            let inexact = u64::from(form == Layers::Exact);
            assert_eq!(report.code_blocks_inexact, inexact, "{p0} passes, {form:?}");
        }
        let (ht, _) = transcode(&bytes, TranscodeParams::new().layers(Layers::Exact)).unwrap();
        let whole = planes(&two_layers(&a, &blk, p0, n, p1), 1);
        assert!(
            planes(&ht, 1) == whole,
            "{p0} passes: the first layer as the second reads it"
        );
        assert!(
            planes(&ht, 1) != planes(&bytes, 1),
            "{p0} passes: not the input's"
        );
        // A cut the segment goes on past, where a decode of the first
        // layer reads its passes as a decode of both does: the set coded
        // from both is checked against the first's, which is alike.
        let alike = (1..n)
            .rev()
            .map(|l0| two_layers(&a, &blk, p0, l0, p1))
            .find(|bytes| planes(bytes, 1) == whole)
            .expect("a cut short of the segment's end that decodes as the whole");
        assert_exact(&alike, &format!("{p0} passes cut where they decode alike"));
    }
}

#[test]
fn a_region_of_interest_transcodes_exactly() {
    let params = EncodeParams::builder()
        .roi(Roi::new().rect(10, 12, 30, 20))
        .layers(&[Layer::Bytes(1500), Layer::Bytes(4000)])
        .build()
        .unwrap();
    let bytes = encode(params, 80, 72, 3, 3);
    assert!(segment(&bytes, 0xFF5E).is_some(), "an RGN marker segment");
    assert_exact(&bytes, "ROI");
    let (ht, _) = transcode(&bytes, TranscodeParams::new()).unwrap();
    assert_ne!(ccap15(&ht) & 1 << 12, 0, "Ccap15 says RGN");
}

/// T.814 A.5 holds every RGN marker segment to a shift of 37: a strict
/// transcode refuses a main header's past it, though every tile overrides
/// it with a shift of its own within it, and a tile-part's past it. A
/// lenient one lowers each to the least that still sets the region apart
/// from the background, every subband's Mb, its headers made again, to an
/// output that conforms and decodes as the input does.
#[test]
fn an_rgn_past_37_is_lowered_or_refused() {
    use super::lenient_tests::{assert_repaired, decode, expected};
    let params = EncodeParams::builder()
        .roi(Roi::new().rect(10, 12, 30, 20))
        .tiles(Tiles::new(48, 40))
        .layers(&[Layer::Bytes(1500), Layer::All])
        .build()
        .unwrap();
    let bytes = encode(params, 80, 72, 3, 3);
    let mut a = take_apart(&bytes);
    let rgns: Vec<Vec<u8>> = a
        .main
        .iter()
        .filter(|s| marker_of(s) == 0xFF5E)
        .cloned()
        .collect();
    assert!(!rgns.is_empty(), "an RGN marker segment");
    assert!(rgns.iter().all(|s| s[s.len() - 1] <= 37));
    // Each tile's first tile-part takes the main header's segments, and
    // the main header's shifts go past 37.
    let mut seen = Vec::new();
    for p in &mut a.parts {
        if !seen.contains(&p.tile) {
            seen.push(p.tile);
            p.header.splice(0..0, rgns.iter().cloned());
        }
    }
    assert_eq!(seen.len(), 4);
    for s in &mut a.main {
        if marker_of(s) == 0xFF5E {
            *s.last_mut().unwrap() = 40;
        }
    }
    let overridden = put_together(&a);
    let cs = Codestream::parse(&overridden, Mode::Strict).unwrap();
    assert!(cs.warnings().is_empty(), "{:?}", cs.warnings());
    assert!(
        planes(&overridden, 2) == planes(&bytes, 2),
        "the tiles' shifts decode as the main header's did"
    );
    // A tile-part's segment past 37.
    let mut a = take_apart(&bytes);
    a.parts[0].header.splice(0..0, rgns.iter().cloned());
    for s in &mut a.parts[0].header {
        if marker_of(s) == 0xFF5E {
            *s.last_mut().unwrap() = 38;
        }
    }
    let past = put_together(&a);
    for (what, data, used) in [
        ("overridden", &overridden, false),
        ("a tile's", &past, true),
    ] {
        let cs = Codestream::parse(data, Mode::Strict).unwrap();
        for form in FORMS {
            let e = Transcoder::new(TranscodeParams::new().layers(form))
                .transcode(&cs, data)
                .unwrap_err();
            assert!(
                matches!(e, Error::Unsupported(_)),
                "{what}, {form:?}: {e:?}"
            );
        }
        let (_, warned) = decode(data, Mode::Lenient, 0, u16::MAX);
        let mut repairs = expected(&warned) | Repairs::HEADERS;
        if used {
            repairs |= Repairs::REGION_SHIFT;
        }
        assert_repaired(data, what, repairs);
        let (ht, _) = transcode(data, TranscodeParams::new()).unwrap();
        let out = take_apart(&ht);
        let parts = out.parts.iter().flat_map(|p| &p.header);
        let shifts: Vec<u8> = out
            .main
            .iter()
            .chain(parts)
            .filter(|s| marker_of(s) == 0xFF5E)
            .map(|s| s[s.len() - 1])
            .collect();
        assert!(shifts.iter().all(|&s| s <= 37), "{what}: {shifts:?}");
    }
}

/// Twelve-bit samples take more bit-planes than a bound of 8 allows: the
/// last passes go, as few as hold each cleanup pass to it, and CAP says 8.
#[test]
fn a_magnitude_bound_drops_the_fewest_passes() {
    let (w, h) = (64u32, 48u32);
    let px: Vec<u16> = texture(w, h, 1, 5)
        .iter()
        .map(|&v| u16::from(v) << 4 | 9)
        .collect();
    let image = ImageRef16::new(&px, w, h, w as usize, 1).precision(12);
    let params = EncodeParams::builder().reversible(true).build().unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let (free, report) = transcode(&bytes, TranscodeParams::new()).unwrap();
    assert_eq!((report.passes_dropped, report.code_blocks_dropping), (0, 0));
    assert_eq!(planes(&free, 1), planes(&bytes, 1));
    assert_eq!(ccap15(&free) & 31, u16::from(report.magnitude_bound - 8));

    let (bounded, report) =
        transcode(&bytes, TranscodeParams::new().magnitude_bound(Some(8))).unwrap();
    assert!(report.passes_dropped > 0 && report.code_blocks_dropping > 0);
    assert_eq!(report.magnitude_bound, 8);
    assert_eq!(ccap15(&bounded) & 31, 0);
    assert_ne!(planes(&bounded, 1), planes(&bytes, 1));
    // A bound past what the blocks need drops nothing.
    let (_, report) = transcode(&bytes, TranscodeParams::new().magnitude_bound(Some(74))).unwrap();
    assert_eq!(report.passes_dropped, 0);
    // B of 28 to 30 is taken down to 27, which Ccap15 can say.
    let (_, report) = transcode(&bytes, TranscodeParams::new().magnitude_bound(Some(30))).unwrap();
    assert!(report.magnitude_bound <= 27);
    assert!(matches!(
        transcode(&bytes, TranscodeParams::new().magnitude_bound(Some(7))),
        Err(Error::InvalidParameter(_))
    ));
}

/// T.803's count of bit-planes lets an irreversible subband's cleanup
/// magnitudes have one bit more than 8.7.3 as printed, which a strict
/// decode holds them to: a fine step with no guard bit to spare puts
/// magnitudes in their subband's top bit-plane, and the B declared, or
/// the passes a bound drops, keep them to both.
#[test]
fn magnitudes_in_a_subbands_top_bit_plane_keep_to_the_bound_declared() {
    let (w, h) = (128u32, 96u32);
    let px: Vec<u16> = (0..w * h)
        .map(|i| {
            if (i % w + i / w) % 2 == 0 {
                u16::MAX
            } else {
                0
            }
        })
        .collect();
    let image = ImageRef16::new(&px, w, h, w as usize, 1).precision(16);
    let strict = |data: &[u8]| {
        let cs = Codestream::parse(data, Mode::Strict).unwrap();
        Decoder::new()
            .decode_planes(&cs, data, &DecodeRequest::new())
            .unwrap();
    };
    for levels in [0, 1, 3] {
        let params = EncodeParams::builder()
            .reversible(false)
            .levels(levels)
            .quantisation(Quantisation::new().guard_bits(0).step(2f64.powi(-16)))
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let (free, report) = transcode(&bytes, TranscodeParams::new()).unwrap();
        assert_eq!(report.passes_dropped, 0, "{levels} levels");
        assert_eq!(planes(&free, 1), planes(&bytes, 1), "{levels} levels");
        strict(&free);

        let b = report.magnitude_bound - 1;
        assert!((8..27).contains(&b), "{levels} levels: B {b}");
        let (bounded, report) =
            transcode(&bytes, TranscodeParams::new().magnitude_bound(Some(b))).unwrap();
        assert!(report.passes_dropped > 0, "{levels} levels");
        assert_eq!(report.magnitude_bound, b, "{levels} levels");
        strict(&bounded);
    }
}

/// A prefix gives the layers it holds whole, as a decode of it does.
#[test]
fn a_prefix_gives_its_whole_layers() {
    let bytes = encode(EncodeParams::second_life(), 128, 128, 3, 11);
    let cs = Codestream::parse(&bytes, Mode::Lenient).unwrap();
    let ends = cs.layer_ends(&bytes).unwrap();
    assert!(ends.len() >= 3, "{ends:?}");
    // Ending inside the third layer's packets.
    let prefix = &bytes[..usize::midpoint(ends[1] as usize, ends[2] as usize)];
    for form in FORMS {
        let (ht, report) = transcode(prefix, TranscodeParams::new().layers(form)).unwrap();
        assert_eq!(report.layers_held, 2, "{form:?}");
        let written = if form == Layers::One { 1 } else { 2 };
        assert_eq!(layers_of(&ht), written, "{form:?}");
        let held = &bytes[..ends[1] as usize];
        assert!(planes(&ht, written) == planes(held, 2), "{form:?}");
    }
    // A prefix that holds no layer whole gives nothing, and says so: its
    // main header is whole.
    let short = &bytes[..ends[0] as usize - 1];
    for form in FORMS {
        let e = transcode(short, TranscodeParams::new().layers(form)).unwrap_err();
        assert_eq!(
            e,
            Error::InvalidRequest("a transcode of a prefix that holds no quality layer whole"),
            "{form:?}"
        );
    }
    // A prefix that ends in the main header is a parse's to refuse.
    let main_end = segment_at(&bytes, 2, 0xFF90);
    assert_eq!(
        Codestream::parse(&bytes[..main_end - 1], Mode::Lenient).unwrap_err(),
        Error::Truncated
    );
}

#[test]
fn the_markers_say_what_the_output_is() {
    let params = EncodeParams::builder()
        .profile(Profile::Zero)
        .layers(&[Layer::Bytes(800), Layer::Bytes(3000), Layer::Bytes(12_000)])
        .build()
        .unwrap();
    let bytes = encode(params, 96, 80, 3, 13);
    for form in FORMS {
        let (ht, report) = transcode(&bytes, TranscodeParams::new().layers(form)).unwrap();
        let siz = segment(&ht, 0xFF51).unwrap();
        assert_eq!(u16::from_be_bytes([siz[0], siz[1]]), 0x4000, "{form:?}");
        let cap = ccap15(&ht);
        assert_eq!(cap & 0xC000, 0, "HTONLY");
        assert_ne!(cap & 1 << 5, 0, "irreversible");
        assert_eq!(cap & 1 << 13 != 0, report.extra_ht_sets > 0, "{form:?}");
        // CPF names Profile 0 (CPFnum 1, so Pcpf 2) where the packets are
        // the input's.
        let cpf = segment(&ht, 0xFF59);
        match form {
            Layers::One => assert!(cpf.is_none()),
            _ => assert_eq!(cpf, Some(&[0, 2][..]), "{form:?}"),
        }
    }
    let (_, report) = transcode(&bytes, TranscodeParams::new().layers(Layers::Exact)).unwrap();
    assert!(
        report.extra_ht_sets > 0,
        "three layers take a block past its set"
    );
}

/// A profile a PRF marker segment names, under an Rsiz of 4095, goes to
/// CPF as Rsiz's own do: the output's Rsiz is not 4095, beside which alone
/// T.800 Table A.10 has PRF name a profile, so it carries no PRF, and its
/// CPF follows CAP (T.814 A.6). A CPF the input carried goes too. Each
/// output parses strictly.
#[test]
fn a_profile_in_prf_goes_to_cpf() {
    let params = EncodeParams::builder()
        .layers(&[Layer::Bytes(800), Layer::Bytes(3000)])
        .build()
        .unwrap();
    let mut a = take_apart(&encode(params, 64, 64, 3, 1));
    assert_eq!(marker_of(&a.main[1]), 0xFF51);
    a.main[1][4..6].copy_from_slice(&0x0FFFu16.to_be_bytes());
    // PRFnum 4096: Pprf1 1. And a CPF of Profile 1.
    a.main.insert(2, vec![0xFF, 0x56, 0, 4, 0, 1]);
    let with_prf = put_together(&a);
    a.main.insert(3, vec![0xFF, 0x59, 0, 4, 0, 3]);
    let with_cpf = put_together(&a);
    for (what, bytes) in [("PRF", &with_prf), ("PRF and CPF", &with_cpf)] {
        let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{what}: {:?}", cs.warnings());
        assert_exact(bytes, what);
        for form in FORMS {
            let (ht, _) = transcode(bytes, TranscodeParams::new().layers(form)).unwrap();
            let out = take_apart(&ht);
            let markers: Vec<u16> = out.main.iter().map(|s| marker_of(s)).collect();
            let siz = segment(&ht, 0xFF51).unwrap();
            assert_eq!(u16::from_be_bytes([siz[0], siz[1]]), 0x4000, "{what}");
            if form == Layers::One {
                assert_eq!(markers[..4], [0xFF4F, 0xFF51, 0xFF50, 0xFF52]);
            } else {
                assert_eq!(
                    markers[..5],
                    [0xFF4F, 0xFF51, 0xFF50, 0xFF59, 0xFF52],
                    "{what}, {form:?}"
                );
                // CPFnum 4096: Pcpf1 4097.
                assert_eq!(segment(&ht, 0xFF59), Some(&[0x10, 0x01][..]));
            }
            assert!(!markers.contains(&0xFF56), "{what}, {form:?}");
            assert_eq!(
                markers.iter().filter(|&&m| m == 0xFF59).count(),
                usize::from(form != Layers::One),
                "{what}, {form:?}"
            );
        }
    }
}

/// A PRF marker segment names its profile in every word it holds, as a
/// parse reads it, where the output's headers are the input's and where
/// they are made again alike: one past what CPF is written for gives no
/// CPF, not that of the profile its first words name.
#[test]
fn a_profile_prf_names_in_more_words_gives_no_other_in_cpf() {
    let params = EncodeParams::builder()
        .layers(&[Layer::Bytes(800), Layer::Bytes(3000)])
        .build()
        .unwrap();
    let mut a = take_apart(&encode(params, 64, 64, 3, 1));
    a.main[1][4..6].copy_from_slice(&0x0FFFu16.to_be_bytes());
    // Pprf1 1 and Pprf3 1, from the least significant.
    a.main.insert(2, vec![0xFF, 0x56, 0, 8, 0, 1, 0, 0, 0, 1]);
    let sound = put_together(&a);
    // An unknown marker segment, which has the headers made again.
    a.main.push(vec![0xFF, 0x6F, 0, 3, 0]);
    let damaged = put_together(&a);
    for (what, bytes, mode) in [
        ("sound", &sound, Mode::Strict),
        ("damaged", &damaged, Mode::Lenient),
    ] {
        let cs = Codestream::parse(bytes, mode).unwrap();
        assert_eq!(cs.info().profile_number, Some(u32::MAX), "{what}");
        for form in [Layers::Kept, Layers::Exact] {
            let mut transcoder = Transcoder::new(TranscodeParams::new().layers(form));
            let ht = transcoder.transcode(&cs, bytes).unwrap().bytes;
            assert_eq!(segment(&ht, 0xFF59), None, "{what}, {form:?}");
        }
    }
}

/// The colour transform (SGcod's last byte) of the main header's COD
/// marker segment, and of each tile-part header's with its tile.
fn colour_transforms(bytes: &[u8]) -> (u8, Vec<(u16, u8)>) {
    let a = take_apart(bytes);
    let cod = |segs: &[Vec<u8>]| segs.iter().find(|s| marker_of(s) == 0xFF52).map(|s| s[8]);
    let tiles = a.parts.iter();
    let tiles = tiles.filter_map(|p| cod(&p.header).map(|m| (p.tile, m)));
    (cod(&a.main).unwrap(), tiles.collect())
}

/// `a` with its main header's COD giving colour transform `mct`.
pub(super) fn main_mct(a: &mut Apart, mct: u8) {
    let cod = a.main.iter_mut().find(|s| marker_of(s) == 0xFF52).unwrap();
    cod[8] = mct;
}

/// The main header's COD of `a` with colour transform `mct`, for a
/// tile-part header.
pub(super) fn tile_cod(a: &Apart, mct: u8) -> Vec<u8> {
    let mut cod = a
        .main
        .iter()
        .find(|s| marker_of(s) == 0xFF52)
        .unwrap()
        .clone();
    cod[8] = mct;
    cod
}

/// A COC marker segment that gives component `c` of fewer than 257 the
/// main header's coding style of `a`, of the irreversible wavelet.
pub(super) fn irreversible_coc(a: &Apart, c: u8) -> Vec<u8> {
    let cod = a.main.iter().find(|s| marker_of(s) == 0xFF52).unwrap();
    // Scod's precinct flag, then SPcod: levels, xcb, ycb, style, wavelet
    // and any precincts.
    let mut spcoc = cod[9..].to_vec();
    spcoc[4] = 0;
    let mut coc = vec![0xFF, 0x53, 0, 0, c, cod[4] & 1];
    coc.extend_from_slice(&spcoc);
    let len = (coc.len() - 2) as u16;
    coc[2..4].copy_from_slice(&len.to_be_bytes());
    coc
}

/// A colour transform that a lenient decode of a tile skips, which T.800
/// G.2 and G.3 do not allow (of one component, or of three that differ in
/// their separation on the reference grid or in their wavelets), is
/// written as none, in the main header's COD where every tile that takes
/// it skips it and in a tile's own COD: the output conforms, and decodes
/// strictly to the samples the input decodes to leniently. A transcode of
/// the input parsed strictly refuses it, as a strict decode does. Where
/// some tiles apply the main header's transform and others skip it, which
/// no COD the input has says, the output's headers are made again: the
/// main header's COD names the transform, and the tile that skips it has
/// a COD of its own that names none, which Ccap15's bit 11 says.
#[test]
fn a_colour_transform_a_decode_skips_is_written_as_none() {
    let lossless = || EncodeParams::builder().reversible(true).levels(2);
    let skipped = |tile| Warning::ColourTransformSkipped { tile };
    // One component, transformed in the main header.
    let mut one = take_apart(&encode(lossless().build().unwrap(), 32, 24, 1, 3));
    main_mct(&mut one, 1);
    // Three, the second at half the separation of the others.
    let (w, h) = (32u32, 24u32);
    let px = texture(w, h, 3, 4);
    let plane = |c: usize, step: u32| -> Vec<u8> {
        let (pw, ph) = (w.div_ceil(step), h.div_ceil(step));
        let at = |x: u32, y: u32| px[3 * (y * step * w + x * step) as usize + c];
        (0..ph)
            .flat_map(|y| (0..pw).map(move |x| at(x, y)))
            .collect()
    };
    let planes_of = [plane(0, 1), plane(1, 2), plane(2, 1)];
    let comps = [
        PlaneRef::new(&*planes_of[0], w, h, w as usize),
        PlaneRef::new(&*planes_of[1], w / 2, h / 2, (w / 2) as usize).subsampling(2, 2),
        PlaneRef::new(&*planes_of[2], w, h, w as usize),
    ];
    let mut encoder = Encoder::new(lossless().build().unwrap());
    let sampled = encoder.encode(&PlanarImage::new(w, h, &comps)).unwrap();
    let mut sampled = take_apart(&sampled);
    main_mct(&mut sampled, 1);
    // One component in four tiles, two of them with a COD of their own,
    // transformed in one of them and in the main header.
    let tiled = lossless().tiles(Tiles::new(16, 16)).build().unwrap();
    let mut tiles = take_apart(&encode(tiled, 32, 32, 1, 5));
    main_mct(&mut tiles, 1);
    let (cod1, cod0) = (tile_cod(&tiles, 1), tile_cod(&tiles, 0));
    tiles.parts[1].header.insert(0, cod1);
    tiles.parts[2].header.insert(0, cod0);
    // Three components in two tiles, the main header's transform applied
    // in the first; the second's second component of the irreversible
    // wavelet, by a COC of its own, with or without a COD of its own.
    let three = lossless().tiles(Tiles::new(16, 16)).build().unwrap();
    let mut mixed = take_apart(&encode(three, 32, 16, 3, 6));
    assert_eq!(colour_transforms(&put_together(&mixed)).0, 1);
    let coc = irreversible_coc(&mixed, 1);
    mixed.parts[1].header.push(coc);
    let mut own = Apart {
        main: mixed.main.clone(),
        parts: mixed.parts.clone(),
    };
    let cod = tile_cod(&own, 1);
    own.parts[1].header.insert(0, cod);
    let cases = [
        ("one component", &one, Some((0, vec![])), skipped(0)),
        (
            "a component subsampled",
            &sampled,
            Some((0, vec![])),
            skipped(0),
        ),
        (
            "tiles of their own COD",
            &tiles,
            Some((0, vec![(1, 0), (2, 0)])),
            skipped(0),
        ),
        (
            "a tile's own COD and COC",
            &own,
            Some((1, vec![(1, 0)])),
            skipped(1),
        ),
        (
            "a tile's own COC",
            &mixed,
            Some((1, vec![(1, 0)])),
            skipped(1),
        ),
    ];
    for (what, a, want, warning) in cases {
        let bytes = put_together(a);
        let refused = Some(Error::Strict(warning.clone()));
        // A strict decode refuses it; a lenient one warns and skips it.
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{what}: {:?}", cs.warnings());
        let decoded = Decoder::new().decode_planes(&cs, &bytes, &DecodeRequest::new());
        assert_eq!(decoded.err(), refused, "{what}: a strict decode");
        let lenient = Codestream::parse(&bytes, Mode::Lenient).unwrap();
        let decoded = Decoder::new().decode_planes(&lenient, &bytes, &DecodeRequest::new());
        let warnings = decoded.unwrap().warnings().to_vec();
        assert!(warnings.contains(&warning), "{what}: {warnings:?}");
        let full = planes(&bytes, 1);
        for form in FORMS {
            let params = TranscodeParams::new().layers(form);
            let strict = Transcoder::new(params).transcode(&cs, &bytes);
            assert_eq!(strict.err(), refused, "{what}, {form:?}, parsed strictly");
            let Some(want) = &want else {
                let lenient = transcode(&bytes, params).map(|_| ());
                assert_eq!(lenient.err(), refused, "{what}, {form:?}");
                continue;
            };
            let (ht, report) = transcode(&bytes, params).unwrap();
            assert_eq!(colour_transforms(&ht), *want, "{what}, {form:?}");
            let made_again = what == "a tile's own COC";
            let repairs = if made_again {
                Repairs::COLOUR_TRANSFORM | Repairs::HEADERS
            } else {
                Repairs::COLOUR_TRANSFORM
            };
            assert_eq!(report.repairs, repairs, "{what}, {form:?}");
            if made_again {
                assert_ne!(ccap15(&ht) & 1 << 11, 0, "{what}, {form:?}");
            }
            let out = Codestream::parse(&ht, Mode::Strict).unwrap();
            assert!(out.warnings().is_empty(), "{what}, {form:?}");
            let req = DecodeRequest::new().float_planes(true);
            let strict = Decoder::new().decode_planes(&out, &ht, &req);
            let strict = strict.unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
            assert!(strict.warnings().is_empty(), "{what}, {form:?}");
            assert!(planes(&ht, 1) == full, "{what}, {form:?}");
        }
    }
}

/// An 8 by 8 image of one 8-bit component and no decomposition level,
/// coded reversibly or under the 9/7 at a step of one code value, with a
/// region of interest over its first four columns, which hold a ramp, and
/// a background 5 above mid-grey: its codestream, the offset of the RGN
/// marker segment's shift, that shift, and its one subband's Mb.
pub(super) fn region_over_a_flat_background(reversible: bool) -> (Vec<u8>, usize, u8, u8) {
    let (w, h) = (8u32, 8u32);
    let px: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| if x < 4 { (16 * x + 20 * y) as u8 } else { 133 })
        .collect();
    let params = EncodeParams::builder()
        .reversible(reversible)
        .levels(0)
        .quantisation(Quantisation::new().step(1.0 / 256.0))
        .roi(Roi::new().rect(0, 0, 4, 8))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode(&ImageRef::new(&px, w, h, w as usize, 1))
        .unwrap();
    let find = |marker: u8| {
        (0..bytes.len() - 1)
            .find(|&i| bytes[i] == 0xFF && bytes[i + 1] == marker)
            .unwrap()
    };
    // Lrgn, Crgn of one byte, Srgn (Maxshift), then SPrgn.
    let rgn = find(0x5E);
    assert_eq!(bytes[rgn + 5], 0, "Maxshift");
    // Sqcd's guard bits, and the exponent in SPqcd's first five bits.
    let qcd = find(0x5C);
    let mb = (bytes[qcd + 4] >> 5) + (bytes[qcd + 5] >> 3) - 1;
    let shift = bytes[rgn + 6];
    (bytes, rgn + 6, shift, mb)
}

#[test]
fn what_cannot_be_transcoded_is_refused() {
    // Data other than what the codestream was parsed from.
    let part1 = encode(EncodeParams::new(), 32, 32, 1, 2);
    let other = encode(EncodeParams::new(), 32, 32, 1, 3);
    let cs = Codestream::parse(&part1, Mode::Strict).unwrap();
    assert!(matches!(
        Transcoder::new(TranscodeParams::new()).transcode(&cs, &other),
        Err(Error::DataMismatch)
    ));
}

/// Inputs that only a strict decode refuses, each with the warning it
/// refuses them with: predictable termination declared over segments
/// flushed (T.800 D.4.2), lossless and of bypass in several layers; a
/// code-block's bytes that end with 0xFF (B.10.7); and an SOP marker
/// segment numbered otherwise than its packet (A.8.1).
fn strict_gaps() -> Vec<(&'static str, Vec<u8>, Warning)> {
    let termination = Warning::BadTermination { tile: 0 };
    let erterm = |params: EncodeParams| {
        let mut bytes = encode(params, 64, 48, 3, 5);
        let cod = bytes.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
        assert_eq!(bytes[cod + 12] & 0x10, 0, "COD's code-block style");
        bytes[cod + 12] |= 0x10;
        bytes
    };
    let lossless = EncodeParams::builder()
        .reversible(true)
        .levels(3)
        .build()
        .unwrap();
    let bypass = EncodeParams::builder()
        .block_style(BlockStyle::BYPASS)
        .layers(&[Layer::Bytes(800), Layer::Bytes(3000)])
        .build()
        .unwrap();
    // One code-block, its bytes and a 0xFF after them, which a decoder
    // reads as the 0xFF it supplies past a segment's end (D.4.1).
    let one = EncodeParams::builder()
        .reversible(true)
        .levels(0)
        .code_blocks(32, 32)
        .build()
        .unwrap();
    let a = take_apart(&encode(one, 32, 32, 1, 5));
    let blk = one_block(&a);
    assert_ne!(blk.codeword.last(), Some(&0xFF));
    let mut codeword = blk.codeword.clone();
    codeword.push(0xFF);
    let ff = in_layers(&a, &blk, &[(blk.passes, &codeword)]);
    assert_eq!(planes(&ff, 1), planes(&put_together(&a), 1));
    // The second packet's SOP numbered 5.
    let sop = EncodeParams::builder()
        .reversible(true)
        .levels(2)
        .markers(Markers::SOP)
        .build()
        .unwrap();
    let mut nsop = encode(sop, 32, 32, 1, 5);
    let sops: Vec<usize> = (0..nsop.len() - 1)
        .filter(|&i| nsop[i..i + 2] == [0xFF, 0x91])
        .collect();
    assert_eq!(nsop[sops[1] + 4..sops[1] + 6], [0, 1]);
    nsop[sops[1] + 5] = 5;
    let numbered = Warning::InvalidSegment {
        code: 0xFF91,
        offset: sops[1],
    };
    vec![
        (
            "predictable termination",
            erterm(lossless),
            termination.clone(),
        ),
        (
            "predictable termination, bypass",
            erterm(bypass),
            termination.clone(),
        ),
        ("bytes ending with 0xFF", ff, termination),
        ("an SOP numbered wrongly", nsop, numbered),
    ]
}

/// A codestream parsed strictly transcodes strictly: what a strict decode
/// of it refuses, the transcode refuses with the same warning, in every
/// form and on threads. Parsed leniently, which does not look, each
/// transcodes as before, to a codestream that decodes strictly to the
/// input's samples: it is written again conforming.
#[test]
fn a_strict_codestream_transcodes_strictly() {
    let threads = ScopedThreads::new(3);
    for (what, bytes, warning) in strict_gaps() {
        let refused = Some(Error::Strict(warning));
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let decoded = Decoder::new().decode_planes(&cs, &bytes, &DecodeRequest::new());
        assert_eq!(decoded.err(), refused, "{what}: a strict decode");
        for form in FORMS {
            let mut transcoder = Transcoder::new(TranscodeParams::new().layers(form));
            let alone = transcoder.transcode(&cs, &bytes);
            assert_eq!(alone.err(), refused, "{what}, {form:?}");
            let spread = transcoder.parallel_in(&threads).transcode(&cs, &bytes);
            assert_eq!(spread.err(), refused, "{what}, {form:?}, on threads");
        }
        assert_exact(&bytes, what);
        let layers = layers_of(&bytes);
        let full = planes(&bytes, layers);
        for form in FORMS {
            let (ht, _) = transcode(&bytes, TranscodeParams::new().layers(form)).unwrap();
            let cs = Codestream::parse(&ht, Mode::Strict).unwrap();
            let written = if form == Layers::One { 1 } else { layers };
            let req = DecodeRequest::new().layers(written).float_planes(true);
            let strict = Decoder::new().decode_planes(&cs, &ht, &req);
            let strict = strict.unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
            assert!(strict.warnings().is_empty(), "{what}, {form:?}");
            assert!(planes(&ht, written) == full, "{what}, {form:?}");
        }
    }
}

/// A transcoder kept from one codestream to the next gives what a new one
/// gives.
#[test]
fn a_transcoder_is_kept_between_codestreams() {
    let mut transcoder = Transcoder::new(TranscodeParams::new().layers(Layers::Exact));
    for (i, (w, h)) in [(64, 64), (200, 120), (16, 16), (64, 64)]
        .into_iter()
        .enumerate()
    {
        let bytes = encode(EncodeParams::second_life(), w, h, 3, i as u32);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let kept = transcoder.transcode(&cs, &bytes).unwrap();
        let (fresh, _) = transcode(&bytes, TranscodeParams::new().layers(Layers::Exact)).unwrap();
        assert_eq!(kept.bytes, fresh, "{w}x{h}");
    }
}

/// A transcoder set to other parameters gives what a new one of them
/// gives, there and back: of an image of two layers, which `Exact` tells
/// apart, and of 12 bits, which a bound of 8 cuts.
#[test]
fn a_transcoder_is_kept_between_parameters() {
    let (w, h) = (64u32, 48u32);
    let px: Vec<u16> = texture(w, h, 1, 5)
        .iter()
        .map(|&v| u16::from(v) << 4 | 9)
        .collect();
    let image = ImageRef16::new(&px, w, h, w as usize, 1).precision(12);
    let params = EncodeParams::builder()
        .reversible(true)
        .layers(&[Layer::Bytes(900), Layer::All])
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let mut transcoder = Transcoder::new(TranscodeParams::new());
    let mut made = Vec::new();
    for params in [
        TranscodeParams::new().layers(Layers::Exact),
        TranscodeParams::new().magnitude_bound(Some(8)),
        TranscodeParams::new(),
        TranscodeParams::new().layers(Layers::Exact),
    ] {
        transcoder.set_params(params);
        assert_eq!(*transcoder.params(), params);
        let kept = transcoder.transcode(&cs, &bytes).unwrap();
        let fresh = Transcoder::new(params).transcode(&cs, &bytes).unwrap();
        assert!(kept == fresh, "{params:?}");
        made.push(kept.bytes);
    }
    assert!(made[0] != made[1] && made[0] != made[2] && made[1] != made[2]);
    assert!(made[0] == made[3]);
}

/// Runs a set of jobs on the caller's thread, the last first.
struct Backwards(usize);

impl Executor for Backwards {
    fn threads(&self) -> usize {
        self.0
    }
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        (0..count).rev().for_each(job);
    }
}

/// Runs the first job of a set alone, and each job twice where `twice`.
struct Some1 {
    threads: usize,
    twice: bool,
}

impl Executor for Some1 {
    fn threads(&self) -> usize {
        self.threads
    }
    fn run(&self, count: usize, job: &(dyn Fn(usize) + Sync)) {
        if self.twice {
            (0..count).chain(0..count).for_each(job);
        } else if count > 0 {
            job(0);
        }
    }
}

/// Runs no job of a set.
struct Idle;

impl Executor for Idle {
    fn threads(&self) -> usize {
        4
    }
    fn run(&self, _: usize, _: &(dyn Fn(usize) + Sync)) {}
}

/// Transcodes `data` as `params` says, its blocks spread over every
/// thread `executor` has, however few they are.
pub(super) fn on_every(
    data: &[u8],
    params: TranscodeParams,
    executor: &dyn Executor,
) -> Result<(Vec<u8>, TranscodeReport), Error> {
    let cs = Codestream::parse(data, Mode::Lenient)?;
    let mut transcoder = Transcoder::new(params);
    transcoder.crew.every = true;
    let mut out = Vec::new();
    let report = transcoder
        .parallel_in(executor)
        .transcode_into(&cs, data, &mut out)?;
    Ok((out, report))
}

/// A transcode spread over threads writes one thread's bytes and report,
/// in every form, on any number of threads and whatever order its jobs run
/// in, or where one job runs them all.
#[test]
fn threads_transcode_to_one_threads_bytes() {
    let three_layers = EncodeParams::builder()
        .layers(&[Layer::Bytes(1500), Layer::Bytes(5000), Layer::Bytes(15_000)])
        .tiles(Tiles::new(64, 48))
        .build()
        .unwrap();
    let inputs = [
        (
            "the preset",
            encode(EncodeParams::second_life(), 96, 80, 4, 21),
        ),
        (
            "three layers in tiles",
            encode(three_layers, 100, 90, 3, 22),
        ),
    ];
    let threads = [2, 3, 16];
    for (what, data) in &inputs {
        for form in FORMS {
            let params = TranscodeParams::new().layers(form);
            let one = transcode(data, params).unwrap();
            for &n in &threads {
                let executors: [(&str, &dyn Executor); 4] = [
                    ("scoped", &ScopedThreads::new(n)),
                    ("backwards", &Backwards(n)),
                    (
                        "first alone",
                        &Some1 {
                            threads: n,
                            twice: false,
                        },
                    ),
                    (
                        "each twice",
                        &Some1 {
                            threads: n,
                            twice: true,
                        },
                    ),
                ];
                for (how, executor) in executors {
                    let threaded = on_every(data, params, executor).unwrap();
                    assert!(threaded == one, "{what}, {form:?}, {n} threads, {how}");
                }
            }
        }
    }
    // Under a magnitude bound, which drops passes.
    let (w, h) = (64u32, 48u32);
    let px: Vec<u16> = texture(w, h, 1, 5)
        .iter()
        .map(|&v| u16::from(v) << 4 | 9)
        .collect();
    let image = ImageRef16::new(&px, w, h, w as usize, 1).precision(12);
    let params = EncodeParams::builder().reversible(true).build().unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let bound = TranscodeParams::new().magnitude_bound(Some(8));
    let one = transcode(&bytes, bound).unwrap();
    assert!(one.1.passes_dropped > 0);
    assert_eq!(
        on_every(&bytes, bound, &ScopedThreads::new(4)).unwrap(),
        one
    );
}

/// A texture large enough spreads over threads by itself, and a
/// transcoder kept from one transcode to the next, on threads and off,
/// gives what a new one gives.
#[test]
fn a_transcoder_is_kept_on_threads_and_off() {
    let threads = ScopedThreads::new(4);
    let mut transcoder = Transcoder::new(TranscodeParams::new().layers(Layers::Kept));
    for (i, (w, h)) in [(256, 256), (64, 64), (320, 200), (256, 256)]
        .into_iter()
        .enumerate()
    {
        let bytes = encode(EncodeParams::second_life(), w, h, 3, 30 + i as u32);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let (fresh, _) = transcode(&bytes, TranscodeParams::new().layers(Layers::Kept)).unwrap();
        let on = transcoder
            .parallel_in(&threads)
            .transcode(&cs, &bytes)
            .unwrap();
        assert_eq!(on.bytes, fresh, "{w}x{h} on threads");
        let off = transcoder.transcode(&cs, &bytes).unwrap();
        assert_eq!(off.bytes, fresh, "{w}x{h}");
    }
}

/// A transcode on threads fails with the error of the first block, in the
/// tile's order, that fails, as one thread does; and one whose executor
/// leaves its jobs unrun fails rather than write what it lacks.
#[test]
fn threads_fail_as_one_thread_does() {
    let bytes = encode(EncodeParams::second_life(), 128, 128, 3, 9);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let fail = |at: &[usize], executor: Option<&dyn Executor>| {
        let mut transcoder = Transcoder::new(TranscodeParams::new());
        transcoder.crew.every = true;
        transcoder.crew.fail_at = at.to_vec();
        match executor {
            Some(e) => transcoder.parallel_in(e).transcode(&cs, &bytes),
            None => transcoder.transcode(&cs, &bytes),
        }
    };
    let first = format!("{:?}", blocks::failure(7));
    for at in [&[7, 40][..], &[40, 7], &[7]] {
        let one = fail(at, None).unwrap_err();
        assert_eq!(format!("{one:?}"), first);
        for n in [2, 4, 16] {
            for executor in [&ScopedThreads::new(n) as &dyn Executor, &Backwards(n)] {
                let e = fail(at, Some(executor)).unwrap_err();
                assert_eq!(format!("{e:?}"), first, "{at:?} on {n} threads");
            }
        }
    }
    let mut transcoder = Transcoder::new(TranscodeParams::new());
    transcoder.crew.every = true;
    assert!(matches!(
        transcoder.parallel_in(&Idle).transcode(&cs, &bytes),
        Err(Error::ExecutorStopped)
    ));
}

/// What the threads past the first reserve counts against the
/// codestream's limit on decoded bytes; one thread reserves nothing there,
/// and counts only what it writes.
#[test]
fn threads_count_against_the_decoded_bytes_limit() {
    let bytes = encode(EncodeParams::second_life(), 256, 256, 3, 12);
    let threads = ScopedThreads::new(4);
    // Three threads past the first, each with room for a 64 by 64 block.
    let reserved = 3 * blocks::thread_bytes((64, 64), false);
    let at = |limit: u64| {
        let limits = Limits::new().max_decoded_bytes(limit);
        let cs = Codestream::parse(
            &bytes,
            crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
        )
        .unwrap();
        let mut transcoder = Transcoder::new(TranscodeParams::new());
        (
            transcoder.parallel_in(&threads).transcode(&cs, &bytes),
            transcoder.transcode(&cs, &bytes),
        )
    };
    let (on, off) = at(reserved);
    assert_eq!(on.unwrap(), off.unwrap());
    let threads_over = |r: &Result<Transcoded, Error>| matches!(r, Err(Error::LimitExceeded { what, .. }) if *what != blocks::WRITTEN);
    let (on, off) = at(reserved - 1);
    assert!(threads_over(&on), "{on:?}");
    off.unwrap();
    let (on, off) = at(0);
    assert!(threads_over(&on), "{on:?}");
    assert!(
        matches!(
            off,
            Err(Error::LimitExceeded {
                what: blocks::WRITTEN,
                ..
            })
        ),
        "{off:?}"
    );
}

/// What a transcode writes, its code-blocks' HT bytes and the packets made
/// of them, then the output beside those, counts against the codestream's
/// limit on decoded bytes: the least limit that takes a transcode gives
/// its bytes, one less refuses it, and on threads every limit gives what
/// one thread gives, error for error, where their reservation fits.
#[test]
fn what_a_transcode_writes_counts_against_the_decoded_bytes_limit() {
    let params = EncodeParams::builder()
        .layers(&[Layer::Bytes(4000), Layer::Bytes(15_000), Layer::All])
        .tiles(Tiles::new(100, 160))
        .code_blocks(32, 32)
        .build()
        .unwrap();
    let bytes = encode(params, 200, 160, 3, 17);
    let threads = ScopedThreads::new(2);
    let reserved = blocks::thread_bytes((32, 32), false);
    let mut compared = 0;
    for form in FORMS {
        let tp = TranscodeParams::new().layers(form);
        let at = |limit: u64, executor: Option<&dyn Executor>| {
            let limits = Limits::new().max_decoded_bytes(limit);
            let cs = Codestream::parse(
                &bytes,
                crate::ParseOptions::new().mode(Mode::Strict).limits(limits),
            )
            .unwrap();
            let mut transcoder = Transcoder::new(tp);
            transcoder.crew.every = true;
            match executor {
                Some(e) => transcoder.parallel_in(e).transcode(&cs, &bytes),
                None => transcoder.transcode(&cs, &bytes),
            }
        };
        let (want, _) = transcode(&bytes, tp).unwrap();
        // The least limit a transcode on one thread takes.
        let (mut lo, mut hi) = (0, 4 * want.len() as u64);
        assert_eq!(at(hi, None).unwrap().bytes, want);
        while lo + 1 < hi {
            let mid = u64::midpoint(lo, hi);
            if at(mid, None).is_ok() {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let least = hi;
        // The output, and the packets it is made of beside it.
        assert!(least > want.len() as u64 * 3 / 2, "{form:?}: {least}");
        assert_eq!(at(least, None).unwrap().bytes, want, "{form:?}");
        match at(least - 1, None) {
            Err(Error::LimitExceeded { value, limit, .. }) => {
                assert_eq!((value, limit), (least, least - 1), "{form:?}");
            }
            other => panic!("{form:?}: {other:?}"),
        }
        // Limits that stop the code-blocks of the first tile, of the
        // second, its packets, and the output.
        for limit in [least / 8, least / 4, least / 3, least / 2, least - 1, least] {
            if limit >= reserved {
                assert_eq!(
                    at(limit, Some(&threads)),
                    at(limit, None),
                    "{form:?} at {limit}"
                );
                compared += 1;
            }
        }
    }
    assert!(compared >= 15, "{compared}");
}

/// The transcoder's HT packets are the encoder's: a lossless Part 1
/// encode of one layer, transcoded to one layer, holds in every tile-part
/// the bytes an HT encode of the same image and parameters holds, the
/// code-blocks' HT sets coded from the same magnitudes, and each packet
/// header's inclusion, zero bit-planes, passes, Lblock and lengths written
/// alike (T.800 B.10, T.814 B.2 and B.3).
#[test]
fn one_layer_packets_are_the_ht_encoders() {
    let cases = [
        (
            "five levels",
            EncodeParams::builder().reversible(true),
            BlockStyle::default(),
            (96, 80, 3),
        ),
        (
            "small blocks, precincts and tiles",
            EncodeParams::builder()
                .reversible(true)
                .levels(2)
                .code_blocks(16, 8)
                .precincts(&[(5, 5), (4, 4), (4, 3)])
                .tiles(Tiles::new(48, 40)),
            BlockStyle::default(),
            (100, 72, 1),
        ),
        (
            "SOP, EPH and vertically causal contexts",
            EncodeParams::builder()
                .reversible(true)
                .levels(3)
                .markers(Markers::SOP | Markers::EPH),
            BlockStyle::VERTICALLY_CAUSAL,
            (64, 64, 4),
        ),
    ];
    for (what, params, style, (w, h, channels)) in cases {
        let part1 = params.clone().block_style(style).build().unwrap();
        let part1 = encode(part1, w, h, channels, 9);
        let ht = params.block_style(style | BlockStyle::HT).build().unwrap();
        let ht = encode(ht, w, h, channels, 9);
        let (ours, _) = transcode(&part1, TranscodeParams::new()).unwrap();
        let (ours, theirs) = (take_apart(&ours), take_apart(&ht));
        assert_eq!(ours.parts.len(), theirs.parts.len(), "{what}");
        for (i, (a, b)) in ours.parts.iter().zip(&theirs.parts).enumerate() {
            assert!(a.body == b.body, "{what}: tile-part {i}");
        }
    }
}

/// Where marker segment `code` starts, walking the segments from `from`,
/// each by its length.
fn segment_at(bytes: &[u8], mut from: usize, code: u16) -> usize {
    while u16::from_be_bytes([bytes[from], bytes[from + 1]]) != code {
        from += 2 + usize::from(u16::from_be_bytes([bytes[from + 2], bytes[from + 3]]));
    }
    from
}

/// A tile whose last packet its tile-part's length cuts short, as T.800
/// B.11 allows, is no damage: it transcodes, in every form, to what it
/// decodes to.
#[test]
fn a_tile_cut_short_as_b11_allows_transcodes_exactly() {
    let params = EncodeParams::builder()
        .levels(2)
        .code_blocks(16, 16)
        .layers(&[Layer::Bytes(600), Layer::Bytes(1500), Layer::All])
        .build()
        .unwrap();
    let bytes = encode(params, 64, 64, 1, 3);
    let sot = segment_at(&bytes, 2, 0xFF90);
    let data = segment_at(&bytes, sot, 0xFF93) + 2;
    let eoc = bytes.len() - 2;
    for percent in [10, 50, 95] {
        let end = data + (eoc - data) * percent / 100;
        let mut cut = bytes[..end].to_vec();
        let psot = u32::try_from(end - sot).unwrap();
        cut[sot + 6..sot + 10].copy_from_slice(&psot.to_be_bytes());
        cut.extend_from_slice(&[0xFF, 0xD9]);
        assert_exact(&cut, &format!("cut at {percent}%"));
    }
}

/// A tile cut short as B.11 allows, its code-blocks terminated on every
/// pass and predictably, decodes and transcodes strictly, cut every few
/// bytes: each form's output decodes in full as the input does.
#[test]
fn a_tile_cut_short_as_b11_allows_transcodes_strictly() {
    let params = EncodeParams::builder()
        .levels(1)
        .code_blocks(16, 16)
        .layers(&[Layer::Bytes(300), Layer::All])
        .block_style(BlockStyle::TERMINATE_ALL | BlockStyle::PREDICTABLE)
        .build()
        .unwrap();
    let bytes = encode(params, 32, 32, 1, 4);
    let sot = segment_at(&bytes, 2, 0xFF90);
    let data = segment_at(&bytes, sot, 0xFF93) + 2;
    let eoc = bytes.len() - 2;
    for end in (data + 1..eoc).step_by(3) {
        let mut cut = bytes[..end].to_vec();
        let psot = u32::try_from(end - sot).unwrap();
        cut[sot + 6..sot + 10].copy_from_slice(&psot.to_be_bytes());
        cut.extend_from_slice(&[0xFF, 0xD9]);
        let what = format!("cut at {end} of {eoc}");
        let cs = Codestream::parse(&cut, Mode::Strict).unwrap();
        let req = DecodeRequest::new().float_planes(true);
        Decoder::new()
            .decode_planes(&cs, &cut, &req)
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        let want = planes(&cut, layers_of(&cut));
        for form in FORMS {
            let mut out = Vec::new();
            let report = Transcoder::new(TranscodeParams::new().layers(form))
                .transcode_into(&cs, &cut, &mut out)
                .unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
            assert!(
                planes(&out, report.layers) == want,
                "{what}, {form:?}: full decode differs"
            );
        }
    }
}

/// A code-block's first layer one pass of no bytes and its second the
/// rest of its passes and its codeword, which the tile-part's length cuts
/// short (B.11): a few bytes in, where the pass before reads on into the
/// bytes left and no pass of the second layer's is kept; just after a
/// 0xFF; and a byte or two before the end, where every pass may be kept.
/// Each form's output decodes in full as the input does, leniently and
/// strictly: a strict decode holds the cut bytes to no termination and
/// their last byte to no rule, and a strict transcode takes them as it
/// does.
#[test]
fn a_cut_contribution_transcodes_as_it_decodes() {
    for (name, style) in [
        ("no flag", BlockStyle::NONE),
        ("predictable", BlockStyle::PREDICTABLE),
    ] {
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .code_blocks(32, 32)
            .block_style(style)
            .build()
            .unwrap();
        let a = take_apart(&encode(params, 32, 32, 1, 11));
        let blk = one_block(&a);
        let n = blk.codeword.len();
        let whole = in_layers(&a, &blk, &[(1, &[]), (blk.passes - 1, &blk.codeword)]);
        let sot = segment_at(&whole, 2, 0xFF90);
        // The codeword ends the tile's data, before EOC.
        let codeword = whole.len() - 2 - n;
        let mut cuts = vec![1, 2, 5, n - 2, n - 1];
        let ff = blk.codeword[..n - 1].iter().position(|&b| b == 0xFF);
        cuts.extend(ff.map(|i| i + 1));
        for c in cuts {
            let end = codeword + c;
            let mut data = whole[..end].to_vec();
            let psot = u32::try_from(end - sot).unwrap();
            data[sot + 6..sot + 10].copy_from_slice(&psot.to_be_bytes());
            data.extend_from_slice(&[0xFF, 0xD9]);
            let want = planes(&data, 2);
            for mode in [Mode::Lenient, Mode::Strict] {
                let what = format!("{name}, cut {c} of {n} bytes in, {mode:?}");
                let cs = Codestream::parse(&data, mode).unwrap();
                Decoder::new()
                    .decode_planes(&cs, &data, &DecodeRequest::new())
                    .unwrap_or_else(|e| panic!("{what}: {e}"));
                for form in FORMS {
                    let mut out = Vec::new();
                    let report = Transcoder::new(TranscodeParams::new().layers(form))
                        .transcode_into(&cs, &data, &mut out)
                        .unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
                    let ht = Codestream::parse(&out, Mode::Strict)
                        .unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
                    assert!(ht.warnings().is_empty(), "{what}, {form:?}");
                    assert!(
                        planes(&out, report.layers) == want,
                        "{what}, {form:?}: full decode differs"
                    );
                }
            }
        }
    }
}

/// The boxes of a JP2 or JPH file at the top level: each type and its
/// contents.
fn top_boxes(bytes: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut boxes = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes[at + 4..at + 8].try_into().unwrap();
        boxes.push((kind, &bytes[at + 8..at + len]));
        at += len;
    }
    assert_eq!(at, bytes.len());
    boxes
}

/// A JP2 file transcodes to a JPH file (T.814 Annex D): the JPH brand, a
/// header saying what the input's does, and the codestream the input's
/// transcodes to, in every form, a prefix's too, on threads too, and onto
/// what the output already holds.
#[test]
fn a_jp2_file_transcodes_to_a_jph_file() {
    use crate::jp2::{ChannelDefinition, Colour, ComponentMapping, Jp2, Palette, Resolution};

    let rgba = |jp2: Jp2| {
        let params = EncodeParams::builder()
            .layers(&[Layer::Bytes(1500), Layer::Bytes(4000), Layer::All])
            .jp2(jp2)
            .build()
            .unwrap();
        let px: Vec<u8> = texture(64, 48, 4, 7)
            .chunks(4)
            .enumerate()
            .flat_map(|(i, p)| [p[0], p[1], p[2], (i * 3 % 251) as u8])
            .collect();
        Encoder::new(params)
            .encode(&ImageRef::new(&px, 64, 48, 64 * 4, 4))
            .unwrap()
    };
    // Colours in another order than the components', opacity of the whole
    // image, resolutions, and an unknown colour space.
    let defs = [
        ChannelDefinition::new(0, ChannelDefinition::COLOUR, 3),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 2),
        ChannelDefinition::new(2, ChannelDefinition::COLOUR, 1),
        ChannelDefinition::new(3, ChannelDefinition::OPACITY, 0),
    ];
    let jp2 = Jp2::new()
        .colour(Colour::SYCC)
        .channels(&defs)
        .capture_resolution(Resolution::new((3, 2, 4), (11, 2, -2)))
        .display_resolution(Resolution::new((72, 1, 0), (96, 1, 0)))
        .colourspace_unknown(true);
    // A palette of three columns over one component.
    let idx: Vec<u8> = (0..40 * 24).map(|i| (i * 5 % 8) as u8).collect();
    let values: Vec<i64> = (0..8).flat_map(|e| [e * 30, 255 - e * 20, e * 7]).collect();
    let palette = Palette::new(&[(8, false); 3], values);
    let mapping = [0, 1, 2].map(|k| ComponentMapping::palette(0, k));
    let indexed = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .jp2(Jp2::new().palette(palette, &mapping))
            .build()
            .unwrap(),
    )
    .encode(&PlanarImage::new(
        40,
        24,
        &[PlaneRef::new(&*idx, 40, 24, 40).precision(3, false)],
    ))
    .unwrap();
    let files = [("RGBA", rgba(jp2)), ("palette", indexed)];
    for (what, bytes) in &files {
        let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{what}: {:?}", cs.warnings());
        let input = cs.jp2_header().unwrap().clone();
        assert!(!input.jph);
        let layers = layers_of(bytes);
        for form in FORMS {
            let params = TranscodeParams::new().layers(form);
            let (jph, _) = transcode(bytes, params).unwrap();
            let ht = Codestream::parse(&jph, Mode::Strict).unwrap();
            assert!(ht.warnings().is_empty(), "{what}: {:?}", ht.warnings());
            assert_eq!(ht.info().profile, 0x4000, "{what}");
            // What the header says is the input's, in a JPH file.
            let header = ht.jp2_header().unwrap();
            let want = Jp2Header {
                jph: true,
                ..input.clone()
            };
            assert_eq!(*header, want, "{what}");
            let boxes = top_boxes(&jph);
            let kinds: Vec<&[u8; 4]> = boxes.iter().map(|(k, _)| k).collect();
            assert_eq!(kinds, [b"jP  ", b"ftyp", b"jp2h", b"jp2c"], "{what}");
            assert_eq!(boxes[1].1, b"jph \0\0\0\0jph ", "{what}");
            // The codestream is the input's codestream transcoded.
            let (code, _) = jp2::find_codestream_box(bytes).unwrap();
            let (alone, _) = transcode(&bytes[code], params).unwrap();
            assert!(boxes[3].1 == alone, "{what}, {form:?}");
            let written = if form == Layers::One { 1 } else { layers };
            assert!(
                planes(&jph, written) == planes(bytes, layers),
                "{what}, {form:?}"
            );
            // On threads, and in place of what the output holds.
            let mut out = b"before".to_vec();
            Transcoder::new(params)
                .parallel_in(&ScopedThreads::new(3))
                .transcode_into(&cs, bytes, &mut out)
                .unwrap();
            assert!(out == jph, "{what}, {form:?}");
        }
    }
    // A prefix gives the layers it holds whole, in a whole JPH file.
    let bytes = &files[0].1;
    let cs = Codestream::parse(bytes, Mode::Lenient).unwrap();
    let ends = cs.layer_ends(bytes).unwrap();
    let prefix = &bytes[..usize::midpoint(ends[1] as usize, ends[2] as usize)];
    let (jph, report) = transcode(prefix, TranscodeParams::new().layers(Layers::Kept)).unwrap();
    assert_eq!(report.layers_held, 2);
    let ht = Codestream::parse(&jph, Mode::Strict).unwrap();
    assert!(ht.warnings().is_empty(), "{:?}", ht.warnings());
    assert!(
        planes(&jph, 2) == planes(&bytes[..ends[1] as usize], 2),
        "the two layers held"
    );

    // Opacity of one colour, which a JP2 file may hold and a JPH file may
    // not (T.814 D.6.1): a strict transcode refuses it, the refusal's
    // message one sentence, and a lenient one leaves the definition out and
    // says so.
    let mut one = defs;
    one[3] = ChannelDefinition::new(3, ChannelDefinition::OPACITY, 1);
    let bytes = rgba(Jp2::new().channels(&one));
    let strict = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let (jph, report) = transcode(&bytes, TranscodeParams::new()).unwrap();
    assert_eq!(report.repairs, Repairs::BOXES_LEFT_OUT);
    assert!(report.repairs.carried());
    let out = Codestream::parse(&jph, Mode::Strict).unwrap();
    let kinds: Vec<u16> = out
        .jp2_header()
        .unwrap()
        .channels
        .iter()
        .map(|c| c.kind)
        .collect();
    assert!(!kinds.contains(&ChannelDefinition::OPACITY), "{kinds:?}");
    assert_eq!(planes(&jph, 1), planes(&bytes, 3));
    assert_eq!(
        Transcoder::new(TranscodeParams::new())
            .transcode(&strict, &bytes)
            .err(),
        Some(Error::Unsupported(
            "a JP2 file of opacity channels a JPH file cannot hold: more than one, or one of a \
             single colour (T.814 D.6.1)"
        ))
    );
    // A JPH file holds an HTJ2K codestream already, and passes through.
    let ht = EncodeParams::builder()
        .block_style(BlockStyle::HT)
        .jp2(Jp2::new())
        .build()
        .unwrap();
    let bytes = encode(ht, 32, 32, 3, 1);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert!(cs.jp2_header().unwrap().jph);
    let (out, report) = transcode(&bytes, TranscodeParams::new()).unwrap();
    assert!(out == bytes);
    assert_eq!(report.repairs, Repairs::PASSED_THROUGH);
}

/// A report counts the layers of tiles whose own COD gives them more than
/// the main header's does: here three in each tile's, the main header's
/// saying two, so that a decode of the input and of the output takes three
/// of each tile, the most the report says.
#[test]
fn a_report_counts_the_layers_tiles_have_of_their_own() {
    let params = EncodeParams::builder()
        .tiles(Tiles::new(32, 32))
        .layers(&[Layer::Bytes(300), Layer::Bytes(900), Layer::All])
        .build()
        .unwrap();
    let mut a = take_apart(&encode(params, 64, 48, 1, 31));
    let cod = tile_cod(&a, 0);
    for p in &mut a.parts {
        p.header.insert(0, cod.clone());
    }
    let main = a.main.iter_mut().find(|s| marker_of(s) == 0xFF52).unwrap();
    main[6..8].copy_from_slice(&2u16.to_be_bytes());
    let data = put_together(&a);
    assert_eq!(layers_of(&data), 2);
    for form in FORMS {
        let (ht, report) = transcode(&data, TranscodeParams::new().layers(form)).unwrap();
        let written = if form == Layers::One { 1 } else { 3 };
        assert_eq!(
            (report.layers_held, report.layers),
            (3, written),
            "{form:?}"
        );
        assert!(planes(&ht, report.layers) == planes(&data, 3), "{form:?}");
    }
}

/// Four tiles of 32 by 32 samples of three layers, a tile-part a layer.
fn three_layers(style: BlockStyle) -> crate::encode::EncodeParamsBuilder {
    EncodeParams::builder()
        .block_style(style)
        .tiles(Tiles::new(32, 32))
        .layers(&[Layer::Bytes(900), Layer::Bytes(2400), Layer::All])
        .tile_parts(TileParts::Layers)
}

/// An image of 64 by 64 samples in [`three_layers`]'s tiles, but for tile
/// 1, which comes first and whose own COD gives it one layer.
fn mixed_layers(style: BlockStyle) -> Apart {
    let three = three_layers(style).build().unwrap();
    let mut mixed = take_apart(&encode(three, 64, 64, 3, 52));
    let one = three_layers(style).layers(&[Layer::All]).build().unwrap();
    let one = take_apart(&encode(one, 64, 64, 3, 52));
    let mut alone = one.parts.iter().find(|p| p.tile == 1).unwrap().clone();
    alone.header.insert(0, tile_cod(&one, 1));
    mixed.parts.retain(|p| p.tile != 1);
    mixed.parts.insert(0, alone);
    mixed
}

/// A prefix of tiles that have layers of their own keeps each layer that
/// every tile with it holds whole: a tile that has all of its own, fewer
/// than the others', takes none from them. Here one tile of one layer, whole,
/// beside three of three layers: all three where the EOC marker alone is
/// missing, and as many as the last tile holds where the cut lies in it;
/// and none where the one layer of that tile is what the cut falls in. A
/// Part 1 prefix decodes as the layers kept of the input do, and an HTJ2K
/// one, which passes through, counts the same.
#[test]
fn a_tile_whole_in_fewer_layers_takes_none_from_the_others() {
    let len = |p: &PartBytes| 14 + p.header.concat().len() + p.body.len();
    for style in [BlockStyle::NONE, BlockStyle::HT] {
        let ht = style == BlockStyle::HT;
        let mut a = mixed_layers(style);
        let whole = put_together(&a);
        let mut cuts = vec![
            (whole.clone(), whole.len(), 3),
            (whole.clone(), whole.len() - 2, 3),
        ];
        // Each tile-part of the last tile, its last byte missing.
        let last = a.parts.last().unwrap().tile;
        let (mut at, mut layer) = (a.main.concat().len(), 0);
        for p in &a.parts {
            assert_eq!(marker_of(&whole[at..]), 0xFF90);
            at += len(p);
            if p.tile == last {
                cuts.push((whole.clone(), at - 1, layer));
                layer += 1;
            }
        }
        assert_eq!((at + 2, layer), (whole.len(), 3));
        // The tile of one layer last, and its last byte missing.
        a.parts.rotate_left(1);
        let turned = put_together(&a);
        cuts.push((turned.clone(), turned.len() - 2, 3));
        cuts.push((turned.clone(), turned.len() - 3, 0));

        for (bytes, cut, held) in cuts {
            let data = &bytes[..cut];
            for form in FORMS {
                let what = format!("HT {ht}, {form:?}, {cut} of {} bytes", bytes.len());
                let got = transcode(data, TranscodeParams::new().layers(form));
                if !ht && held == 0 {
                    let e = got.unwrap_err();
                    assert!(matches!(e, Error::InvalidRequest(_)), "{what}: {e}");
                    continue;
                }
                let (out, report) = got.unwrap();
                assert_eq!(report.layers_held, held, "{what}");
                if ht {
                    assert!(out == data, "{what}");
                    continue;
                }
                let written = if form == Layers::One { 1 } else { held };
                assert_eq!(report.layers, written, "{what}");
                assert!(planes(&out, written) == planes(data, held), "{what}");
                let strict = Codestream::parse(&out, Mode::Strict).unwrap();
                assert!(strict.warnings().is_empty(), "{what}");
            }
        }
    }
}

/// A report counts the layers an HTJ2K input held whole as it counts a
/// Part 1 one's: of a prefix those [`Codestream::reach`] finds at full
/// size, and of a whole codestream, damaged or not, the most a tile has.
/// The two differ where a prefix holds no layer whole: a Part 1 one is
/// refused, and an HTJ2K one passes through, with a count of none. The
/// layers written stay those the output's headers give.
#[test]
fn a_prefix_passed_through_counts_the_layers_it_holds_whole() {
    use crate::jp2::Jp2;
    let styles = [BlockStyle::NONE, BlockStyle::HT];
    for style in styles {
        let ht = style == BlockStyle::HT;
        // The most layers a tile has, of each codestream or file.
        let preset = || {
            EncodeParams::second_life()
                .into_builder()
                .block_style(style)
        };
        let plain = encode(preset().build().unwrap(), 64, 64, 4, 51);
        let boxed = preset().jp2(Jp2::new()).build().unwrap();
        let boxed = encode(boxed, 64, 64, 4, 51);
        // Three layers in each tile's own COD, where the main header's
        // gives two.
        let tiled = encode(three_layers(style).build().unwrap(), 64, 64, 3, 52);
        let mut own = take_apart(&tiled);
        let cod = tile_cod(&own, 1);
        let mut begun = Vec::new();
        for p in &mut own.parts {
            if !begun.contains(&p.tile) {
                begun.push(p.tile);
                p.header.insert(0, cod.clone());
            }
        }
        let main = own.main.iter_mut().find(|s| marker_of(s) == 0xFF52);
        main.unwrap()[6..8].copy_from_slice(&2u16.to_be_bytes());
        let own = put_together(&own);
        assert_eq!(layers_of(&own), 2);

        for (what, bytes) in [("codestream", &plain), ("file", &boxed), ("tiles", &own)] {
            let what = format!("{what}, HT {ht}");
            let cs = Codestream::parse(bytes, Mode::Lenient).unwrap();
            let ends = cs.layer_ends(bytes).unwrap();
            assert_eq!(ends.len(), 3, "{what}");
            // Each layer's last byte missing, and there.
            let sot = if cs.jp2_header().is_some() {
                let (code, _) = jp2::find_codestream_box(bytes).unwrap();
                segment_at(bytes, code.start + 2, 0xFF90)
            } else {
                segment_at(bytes, 2, 0xFF90)
            };
            let mut cuts = vec![(sot + 2, 0)];
            for (l, &end) in (0u16..).zip(&ends) {
                cuts.extend([(end as usize - 1, l), (end as usize, l + 1)]);
            }
            cuts.push((bytes.len(), 3));
            for (cut, held) in cuts {
                let data = &bytes[..cut];
                let cs = Codestream::parse(data, Mode::Lenient).unwrap();
                let reach = cs.reach(data).unwrap();
                assert_eq!(reach.layers(0), Some(held), "{what}, {cut} bytes");
                // The first cut ends before any tile's own COD.
                let given = if cut == sot + 2 { layers_of(data) } else { 3 };
                for form in FORMS {
                    let got = transcode(data, TranscodeParams::new().layers(form));
                    if !ht && held == 0 {
                        let e = got.unwrap_err();
                        assert!(matches!(e, Error::InvalidRequest(_)), "{what}: {e}");
                        continue;
                    }
                    let (out, report) = got.unwrap();
                    let counted = report.layers_held;
                    assert_eq!(counted, held, "{what}, {form:?}, {cut} bytes");
                    if ht {
                        assert!(out == data, "{what}, {form:?}, {cut} bytes");
                        assert_eq!(report.layers, given, "{what}, {form:?}, {cut} bytes");
                        assert_eq!(report.repairs, Repairs::PASSED_THROUGH, "{what}");
                    }
                }
            }
        }

        // One tile of one layer among tiles of three, and a tile's
        // tile-parts missing: whole codestreams, of which the count is the
        // most a tile has, whatever the fewest, or the missing tile's none,
        // that `reach` finds.
        let mixed = mixed_layers(style);
        let mut missing = take_apart(&tiled);
        missing.parts.retain(|p| p.tile != 2);
        for (what, a, fewest) in [("mixed", &mixed, 1), ("missing", &missing, 0)] {
            let data = put_together(a);
            let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
            assert!(!cs.warnings().contains(&Warning::Truncated), "{what}");
            let reach = cs.reach(&data).unwrap();
            assert_eq!(reach.layers(0), Some(fewest), "{what}, HT {ht}");
            let params = TranscodeParams::new().layers(Layers::Kept);
            let (_, report) = transcode(&data, params).unwrap();
            let counts = (report.layers_held, report.layers);
            assert_eq!(counts, (3, 3), "{what}, HT {ht}");
        }
    }
}

/// A transcode gives its report with its bytes, and one into a buffer
/// replaces what the buffer held, or leaves it empty where it fails, on
/// one thread and on several, for an input passed through too.
#[test]
fn a_transcode_gives_its_report_and_replaces_its_buffer() {
    let part1 = encode(EncodeParams::second_life(), 200, 120, 3, 5);
    let threads = ScopedThreads::new(3);
    let mut transcoder = Transcoder::new(TranscodeParams::new());
    let mut input = part1.clone();
    for what in ["Part 1", "HTJ2K"] {
        let cs = Codestream::parse(&input, Mode::Lenient).unwrap();
        let made = transcoder.transcode(&cs, &input).unwrap();
        let passed = made.report.repairs.contains(Repairs::PASSED_THROUGH);
        assert_eq!(passed, what == "HTJ2K", "{what}");
        assert!(
            transcoder
                .parallel_in(&threads)
                .transcode(&cs, &input)
                .unwrap()
                == made,
            "{what}, on threads"
        );
        let mut out = b"before".to_vec();
        let report = transcoder.transcode_into(&cs, &input, &mut out).unwrap();
        assert!(out == made.bytes && report == made.report, "{what}");
        let report = transcoder
            .parallel_in(&threads)
            .transcode_into(&cs, &input, &mut out)
            .unwrap();
        assert!(
            out == made.bytes && report == made.report,
            "{what}, on threads"
        );

        let refused = transcoder.transcode_into(&cs, &input[1..], &mut out);
        assert_eq!(refused.unwrap_err(), Error::DataMismatch, "{what}");
        assert!(out.is_empty(), "{what}: {} bytes left", out.len());
        input = made.bytes;
    }
}
