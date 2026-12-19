//! A lenient transcode never fails where a lenient decode succeeds, and
//! its output decodes as the input does: the differential check of
//! `fuzz/fuzz_targets/transcode_check.rs`, over inputs built here to break
//! what a lenient decode works around (each warning a parse or a decode
//! gives, damaged packets and code-blocks, colour transforms the decode
//! skips or applies over other bit depths, prefixes) and over mutants of
//! encoder-made codestreams; over the inputs under
//! `fuzz/regressions/transcode`, each shrunk from one that made the
//! transcode fuzz target fail; and, with the data sets, over OpenJPEG's
//! nonregression files, T.803's streams and their prefixes, and a corpus
//! of textures and its mutants.
//!
//! Every failure fails the tests. Pixels are compared as the check
//! decodes them, the 9/7 wavelet in floating point: in fixed point, the
//! decoder's default for 8-bit components, whether fixed point holds is
//! judged from the code-blocks' bytes, which a transcode codes again.

#[path = "../../../fuzz/fuzz_targets/transcode_check.rs"]
mod transcode_check;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pnj2k::encode::{
    BlockStyle, ComponentRef, Components, EncodeParamsBuilder, Layer, Markers, ProgressionChange,
    Quantisation, Roi, TileParts, Tiles,
};
use pnj2k::jp2::Jp2;
use pnj2k::transcode::{Layers, Repairs, TranscodeParams, Transcoder};
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Limits, Mode, Progression,
    Warning,
};
use transcode_check::{Checked, Failure, How, check, warned_alike, warning_kind};

/// An input to check: what it is, its bytes, and the kinds of warning (as
/// [`warning_kind`] names them, or a prefix of the name) a lenient parse and
/// decode of it give, each of which it is built to give.
struct Input {
    name: String,
    bytes: Vec<u8>,
    expect: Vec<&'static str>,
}

impl Input {
    fn new(name: impl Into<String>, bytes: Vec<u8>, expect: &[&'static str]) -> Self {
        Self {
            name: name.into(),
            bytes,
            expect: expect.to_vec(),
        }
    }
}

// ---------------------------------------------------------------------
// Codestreams taken apart and put together again.

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// A marker segment: its marker, its length and `body`.
fn segment(marker: u16, body: &[u8]) -> Vec<u8> {
    let mut seg = marker.to_be_bytes().to_vec();
    seg.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    seg.extend_from_slice(body);
    seg
}

/// A tile-part: its tile, its index and count (TPsot and TNsot), its
/// header's marker segments and its bytes after SOD.
#[derive(Clone)]
struct Part {
    tile: u16,
    index: u8,
    count: u8,
    header: Vec<Vec<u8>>,
    body: Vec<u8>,
}

/// A codestream's main header's marker segments after SOC, its
/// tile-parts, and the bytes after EOC.
#[derive(Clone)]
struct Apart {
    main: Vec<Vec<u8>>,
    parts: Vec<Part>,
    tail: Vec<u8>,
}

/// The marker segments of `b` from `at` up to a marker of `stop`, and
/// where it lies.
fn segments_to(b: &[u8], mut at: usize, stop: u16) -> (Vec<Vec<u8>>, usize) {
    let mut segs = Vec::new();
    while be16(b, at) != stop {
        let len = usize::from(be16(b, at + 2));
        segs.push(b[at..at + 2 + len].to_vec());
        at += 2 + len;
    }
    (segs, at)
}

/// An encoder-made codestream, taken apart.
fn apart(b: &[u8]) -> Apart {
    assert_eq!(be16(b, 0), 0xFF4F);
    let (main, mut at) = segments_to(b, 2, 0xFF90);
    let mut parts = Vec::new();
    while be16(b, at) == 0xFF90 {
        let psot = u32::from_be_bytes(b[at + 6..at + 10].try_into().unwrap()) as usize;
        let (header, sod) = segments_to(b, at + 12, 0xFF93);
        parts.push(Part {
            tile: be16(b, at + 4),
            index: b[at + 10],
            count: b[at + 11],
            header,
            body: b[sod + 2..at + psot].to_vec(),
        });
        at += psot;
    }
    assert_eq!(&b[at..], [0xFF, 0xD9]);
    Apart {
        main,
        parts,
        tail: Vec::new(),
    }
}

/// The codestream again, each tile-part's length found again.
fn together(a: &Apart) -> Vec<u8> {
    let mut out = vec![0xFF, 0x4F];
    out.extend(a.main.concat());
    for p in &a.parts {
        let header = p.header.concat();
        let psot = (12 + header.len() + 2 + p.body.len()) as u32;
        out.extend_from_slice(&[0xFF, 0x90, 0, 10]);
        out.extend_from_slice(&p.tile.to_be_bytes());
        out.extend_from_slice(&psot.to_be_bytes());
        out.extend_from_slice(&[p.index, p.count]);
        out.extend_from_slice(&header);
        out.extend_from_slice(&[0xFF, 0x93]);
        out.extend_from_slice(&p.body);
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    out.extend_from_slice(&a.tail);
    out
}

/// Where the first marker segment of `marker` lies in `segs`.
fn find(segs: &[Vec<u8>], marker: u16) -> Option<usize> {
    segs.iter().position(|s| be16(s, 0) == marker)
}

/// The first marker segment of `marker` in `segs`.
fn seg_mut(segs: &mut [Vec<u8>], marker: u16) -> &mut Vec<u8> {
    let at = find(segs, marker).unwrap_or_else(|| panic!("no {marker:04X}"));
    &mut segs[at]
}

/// Where each of the two bytes `pair` lies in `b`.
fn positions(b: &[u8], pair: [u8; 2]) -> Vec<usize> {
    b.windows(2)
        .enumerate()
        .filter(|(_, w)| *w == pair)
        .map(|(i, _)| i)
        .collect()
}

// ---------------------------------------------------------------------
// Images and encodes.

/// A noisy gradient of `w` by `h` pixels of `channels` channels, edged.
fn texture(w: u32, h: u32, channels: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut out = Vec::with_capacity((w * h * channels) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..channels {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = (s >> 24) % 9;
                let edge = if (x / 7 + y / 11 + c) % 3 == 0 { 60 } else { 0 };
                out.push(((x * (3 + c) + y * (5 - c % 5)) % 150 + edge + noise) as u8);
            }
        }
    }
    out
}

fn encode(params: EncodeParamsBuilder, w: u32, h: u32, channels: u32, seed: u32) -> Vec<u8> {
    let pixels = texture(w, h, channels, seed);
    let image = ImageRef::new(&pixels, w, h, (w * channels) as usize, channels as u8);
    Encoder::new(params.build().unwrap())
        .encode(&image)
        .unwrap()
}

/// Three layers, two levels and code-blocks of 16 by 16, in precincts.
fn layered() -> EncodeParamsBuilder {
    EncodeParams::builder()
        .levels(2)
        .code_blocks(16, 16)
        .precincts(&[(4, 4), (5, 5), (5, 5)])
        .layers(&[Layer::Bytes(900), Layer::Bytes(2500), Layer::All])
}

/// `layered` in four tiles of 32 by 24, split into tile-parts by layer.
fn tiled(markers: Markers) -> EncodeParamsBuilder {
    layered()
        .tiles(Tiles::new(32, 24).offset(0, 0))
        .tile_parts(TileParts::Layers)
        .markers(markers)
}

/// A 64 by 48 image of three channels in four tiles.
fn tiled_image(markers: Markers, seed: u32) -> Vec<u8> {
    encode(tiled(markers), 64, 48, 3, seed)
}

/// The pointer marker segments.
fn pointers() -> Markers {
    Markers::TLM | Markers::PLT | Markers::PLM
}

// ---------------------------------------------------------------------
// The inputs.

/// Encoder-made inputs that conform, and prefixes of them.
fn clean_inputs() -> Vec<Input> {
    let mut out = vec![
        Input::new(
            "tiles, layers, precincts, SOP, EPH, TLM, PLT, PLM",
            tiled_image(pointers() | Markers::SOP | Markers::EPH, 1),
            &[],
        ),
        Input::new(
            "tiles, PPM",
            tiled_image(Markers::PPM | Markers::TLM, 2),
            &[],
        ),
        Input::new(
            "tiles, PPT, SOP",
            tiled_image(Markers::PPT | Markers::SOP, 3),
            &[],
        ),
        Input::new(
            "reversible, one component, RLCP",
            encode(
                layered().reversible(true).progression(Progression::Rlcp),
                40,
                36,
                1,
                4,
            ),
            &[],
        ),
        Input::new(
            "a POC in the main header",
            encode(
                layered().progression_changes(&[
                    ProgressionChange::new(Progression::Rlcp, 0..2, 0..3, 3),
                    ProgressionChange::new(Progression::Cprl, 2..3, 0..3, 3),
                ]),
                48,
                40,
                3,
                5,
            ),
            &[],
        ),
        Input::new(
            "a region of interest",
            encode(
                layered()
                    .reversible(true)
                    .roi(Roi::new().rect(4, 4, 20, 16)),
                40,
                32,
                3,
                6,
            ),
            &[],
        ),
        Input::new(
            "a JP2 file",
            encode(layered().jp2(Jp2::new()), 40, 32, 3, 7),
            &[],
        ),
    ];
    // Prefixes: at the end of each layer, and at fractions of the whole,
    // some of which hold no layer whole.
    let whole = tiled_image(pointers() | Markers::SOP, 8);
    let cs = Codestream::parse(&whole, Mode::Lenient).unwrap();
    let ends = cs.layer_ends(&whole).unwrap();
    for (l, &end) in ends.iter().enumerate() {
        let end = usize::try_from(end).unwrap();
        if end < whole.len() {
            out.push(Input::new(
                format!("a prefix to layer {}'s end", l + 1),
                whole[..end].to_vec(),
                &["Truncated"],
            ));
        }
    }
    for eighths in [1, 3, 5, 7] {
        let end = whole.len() * eighths / 8;
        out.push(Input::new(
            format!("a prefix of {eighths} eighths"),
            whole[..end].to_vec(),
            &["Truncated"],
        ));
    }
    // A tile of one layer among tiles of three, whole, without its EOC
    // marker and cut in its last tile, of either block coder.
    for (coder, style) in [("Part 1", BlockStyle::NONE), ("HT", BlockStyle::HT)] {
        let params = || {
            EncodeParams::builder()
                .block_style(style)
                .tiles(Tiles::new(32, 24))
                .layers(&[Layer::Bytes(900), Layer::Bytes(2500), Layer::All])
        };
        let mut mixed = apart(&encode(params(), 64, 48, 3, 9));
        let one = apart(&encode(params().layers(&[Layer::All]), 64, 48, 3, 9));
        let mut alone = one.parts.iter().find(|p| p.tile == 1).unwrap().clone();
        let cod = one.main[find(&one.main, 0xFF52).unwrap()].clone();
        alone.header.insert(0, cod);
        *mixed.parts.iter_mut().find(|p| p.tile == 1).unwrap() = alone;
        let whole = together(&mixed);
        let n = whole.len();
        for (what, end, expect) in [
            ("", n, &[][..]),
            (" without its EOC", n - 2, &["Truncated"]),
            (" cut in its last tile", n - 40, &["Truncated"]),
        ] {
            let name = format!("{coder} tiles of three layers and one{what}");
            out.push(Input::new(name, whole[..end].to_vec(), expect));
        }
    }
    out
}

/// Inputs built to give each warning a parse gives: misplaced marker
/// segments, reserved bits and values, a COM's Rcom, a missing tile, a
/// tile's POC out of place, shuffled tile-parts, bad TLM, PLT and PLM
/// segments, and the rest.
fn parse_inputs() -> Vec<Input> {
    let base = apart(&tiled_image(pointers() | Markers::SOP, 11));
    let with = |what: &str, expect: &[&'static str], f: &dyn Fn(&mut Apart)| {
        let mut a = base.clone();
        f(&mut a);
        Input::new(what, together(&a), expect)
    };
    let mut out = Vec::new();

    // Misplaced marker segments.
    out.push(with(
        "a TLM in a tile-part header",
        &["MisplacedMarker FF55"],
        &|a| {
            let tlm = a.main[find(&a.main, 0xFF55).unwrap()].clone();
            a.parts[1].header.push(tlm);
        },
    ));
    out.push(with(
        "a CRG in a tile-part header",
        &["MisplacedMarker FF63"],
        &|a| {
            let crg = segment(0xFF63, &[0, 0, 0, 0, 0, 1, 0, 1, 0, 2, 0, 2]);
            a.parts[0].header.push(crg);
        },
    ));
    out.push(with("a CPF after COD", &["MisplacedMarker FF59"], &|a| {
        let at = find(&a.main, 0xFF52).unwrap();
        a.main.insert(at + 1, segment(0xFF59, &[0, 1]));
    }));
    // A POC over every packet, in the progression the coding style gives.
    let poc = segment(0xFF5F, &[0, 0, 0, 3, 3, 3, 0]);
    out.push(with(
        "a second POC in the main header",
        &["MisplacedMarker FF5F"],
        &|a| {
            let at = find(&a.main, 0xFF52).unwrap();
            a.main.insert(at + 1, poc.clone());
            a.main.insert(at + 2, poc.clone());
        },
    ));
    out.push(with(
        "a tile's POC in its second tile-part",
        &["MisplacedMarker FF5F"],
        &|a| {
            let second = a.parts.iter().position(|p| p.tile == 0 && p.index == 1);
            a.parts[second.unwrap()].header.push(poc.clone());
        },
    ));
    out.push(with(
        "a PLT in the main header",
        &["MisplacedMarker FF58"],
        &|a| {
            let at = find(&a.main, 0xFF52).unwrap();
            a.main.insert(at + 1, segment(0xFF58, &[0, 5, 9]));
        },
    ));

    // Reserved bits and values.
    out.push(with(
        "COD's code-block width with a high bit set",
        &["InvalidSegment FF52"],
        &|a| {
            // Lcod, Scod, SGcod (4), then levels, xcb.
            seg_mut(&mut a.main, 0xFF52)[10] |= 0x40;
        },
    ));
    out.push(with(
        "Rsiz of a value Table A.10 reserves",
        &["InvalidSegment FF51"],
        &|a| seg_mut(&mut a.main, 0xFF51)[4..6].copy_from_slice(&[0x0A, 0x00]),
    ));
    out.push(with(
        "Rsiz naming a CAP the header lacks",
        &["InvalidSegment FF51"],
        &|a| seg_mut(&mut a.main, 0xFF51)[4] |= 0x40,
    ));
    out.push(with("a COM of Rcom 2", &["InvalidSegment FF64"], &|a| {
        a.main.push(segment(0xFF64, b"\x00\x02pnj2k"));
    }));
    out.push(with("a COM of 3 bytes", &["BadSegmentLength FF64"], &|a| {
        a.main.push(vec![0xFF, 0x64, 0, 3, 0]);
    }));
    out.push(with("a repeated QCD", &["DuplicateSegment FF5C"], &|a| {
        let qcd = a.main[find(&a.main, 0xFF5C).unwrap()].clone();
        a.main.push(qcd);
    }));
    out.push(with(
        "an unknown marker segment",
        &["UnknownMarker FF6F"],
        &|a| a.main.push(segment(0xFF6F, b"unknown")),
    ));
    out.push(with(
        "a POC of a volume Table A.32 does not allow, then one of every packet",
        &["InvalidSegment FF5F"],
        &|a| {
            let at = find(&a.main, 0xFF52).unwrap();
            let volumes = [0, 0, 0, 3, 0, 3, 0, 0, 0, 0, 3, 3, 3, 0];
            a.main.insert(at + 1, segment(0xFF5F, &volumes));
        },
    ));
    out.push(with(
        "a tile-part header's COM running past the tile-part",
        &["SegmentOverrun FF64"],
        &|a| {
            let last = a.parts.len() - 1;
            let mut com = segment(0xFF64, b"\x00\x01overrun");
            com[2..4].copy_from_slice(&0x4000u16.to_be_bytes());
            a.parts[last].header.push(com);
        },
    ));

    // Tiles and tile-parts.
    out.push(with("a missing tile", &["MissingTile"], &|a| {
        a.parts.retain(|p| p.tile != 2);
        // TLM and PLM no longer list what the codestream holds.
        a.main.retain(|s| !matches!(be16(s, 0), 0xFF55 | 0xFF57));
    }));
    out.push(with("no tile-parts", &["NoTileParts"], &|a| {
        a.parts.clear();
        a.main.retain(|s| !matches!(be16(s, 0), 0xFF55 | 0xFF57));
    }));
    out.push(with(
        "a tile's tile-parts shuffled",
        &["TilePartOrder"],
        &|a| {
            let first = a.parts.iter().position(|p| p.tile == 1).unwrap();
            let second = a
                .parts
                .iter()
                .position(|p| p.tile == 1 && p.index == 1)
                .unwrap();
            a.parts.swap(first, second);
            a.main.retain(|s| !matches!(be16(s, 0), 0xFF55 | 0xFF57));
        },
    ));
    out.push(with("a wrong TNsot", &["TilePartOrder"], &|a| {
        for p in a.parts.iter_mut().filter(|p| p.tile == 3) {
            p.count = 7;
        }
    }));
    out.push(with(
        "a tile-part of a tile the image lacks",
        &["BadTileIndex"],
        &|a| {
            let mut stray = a.parts[0].clone();
            stray.tile = 40;
            a.parts.push(stray);
            a.main.retain(|s| !matches!(be16(s, 0), 0xFF55 | 0xFF57));
        },
    ));
    out.push(with("bytes after EOC", &["TrailingData"], &|a| {
        a.tail = vec![1, 2, 3, 4];
    }));
    out.push(with(
        "bytes after a tile-part's packets",
        &["TrailingPacketData"],
        &|a| {
            let last = a.parts.iter().rposition(|p| p.tile == 0).unwrap();
            a.parts[last].body.extend_from_slice(&[0x11; 7]);
            a.main.retain(|s| !matches!(be16(s, 0), 0xFF55 | 0xFF57));
            for p in &mut a.parts {
                p.header.retain(|s| be16(s, 0) != 0xFF58);
            }
        },
    ));

    // Pointer marker segments that do not describe the codestream.
    out.push(with(
        "a TLM entry of a wrong length",
        &["InvalidSegment FF55"],
        &|a| {
            let tlm = seg_mut(&mut a.main, 0xFF55);
            let last = tlm.len() - 1;
            tlm[last] ^= 0x10;
        },
    ));
    out.push(with(
        "a PLT ending inside a length",
        &["InvalidSegment FF58"],
        &|a| {
            let plt = seg_mut(&mut a.parts[0].header, 0xFF58);
            let last = plt.len() - 1;
            plt[last] |= 0x80;
        },
    ));
    out.push(with(
        "a PLM ending inside a length",
        &["InvalidSegment FF57"],
        &|a| {
            let plm = seg_mut(&mut a.main, 0xFF57);
            let last = plm.len() - 1;
            plm[last] |= 0x80;
        },
    ));
    out.push(with(
        "PLT lengths that do not sum to the packets",
        &[],
        &|a| {
            let plt = seg_mut(&mut a.parts[1].header, 0xFF58);
            plt[5] ^= 0x01;
        },
    ));

    // An SOT marker segment of 11 bytes.
    let mut long_sot = together(&base);
    let sot = positions(&long_sot, [0xFF, 0x90])[2];
    long_sot[sot + 3] = 11;
    out.push(Input::new(
        "an SOT of 11 bytes",
        long_sot,
        &["BadSegmentLength FF90"],
    ));

    // A reversible step's three low bits, which Table A.29 leaves unused.
    let mut step = apart(&encode(layered().reversible(true), 40, 32, 3, 13));
    seg_mut(&mut step.main, 0xFF5C)[6] |= 0x05;
    out.push(Input::new(
        "a reversible step with its low bits set",
        together(&step),
        &["InvalidSegment FF5C"],
    ));

    // A tile-part's length that ends short of the next SOT.
    let mut short = together(&base);
    let sot = positions(&short, [0xFF, 0x90])[1];
    let psot = u32::from_be_bytes(short[sot + 6..sot + 10].try_into().unwrap());
    short[sot + 6..sot + 10].copy_from_slice(&(psot - 3).to_be_bytes());
    out.push(Input::new(
        "a Psot short of the next SOT",
        short,
        &["LengthMismatch"],
    ));

    // A PPM split inside a packet header.
    let ppm = apart(&tiled_image(Markers::PPM, 12));
    let mut split = ppm.clone();
    let at = find(&split.main, 0xFF60).unwrap();
    let whole = split.main.remove(at);
    // Zppm, then each tile-part's Nppm and headers: cut halfway into the
    // longest tile-part's headers, the segments after numbered on.
    let body = &whole[5..];
    let (mut at_entry, mut cut, mut longest) = (0, 0, 0);
    while at_entry + 4 <= body.len() {
        let nppm = u32::from_be_bytes(body[at_entry..at_entry + 4].try_into().unwrap()) as usize;
        if nppm > longest {
            (longest, cut) = (nppm, at_entry + 4 + nppm / 2);
        }
        at_entry += 4 + nppm;
    }
    let mut first = vec![0];
    first.extend_from_slice(&body[..cut]);
    let mut second = vec![1];
    second.extend_from_slice(&body[cut..]);
    for seg in split.main.iter_mut().filter(|s| be16(s, 0) == 0xFF60) {
        seg[4] += 1;
    }
    split.main.insert(at, segment(0xFF60, &second));
    split.main.insert(at, segment(0xFF60, &first));
    out.push(Input::new(
        "a PPM split inside a packet header",
        together(&split),
        &["PackedHeaderSplit FF60"],
    ));
    out
}

/// Inputs of damaged packets: packet headers inline, after SOP marker
/// segments, in PPM and in PPT; and missing EPH markers.
fn packet_inputs() -> Vec<Input> {
    let mut out = Vec::new();
    // Each SOP marker segment's packet header, its first bytes flipped.
    let sop = tiled_image(pointers() | Markers::SOP | Markers::EPH, 21);
    for (k, &at) in positions(&sop, [0xFF, 0x91]).iter().enumerate().step_by(7) {
        let mut b = sop.clone();
        b[at + 6] ^= 0xA5;
        b[at + 7] ^= 0x5A;
        out.push(Input::new(
            format!("the header of SOP packet {k} damaged"),
            b,
            &[],
        ));
    }
    // EPH markers dropped.
    let a = apart(&tiled_image(Markers::EPH | Markers::SOP, 22));
    let mut dropped = a.clone();
    for p in &mut dropped.parts {
        if let Some(&at) = positions(&p.body, [0xFF, 0x92]).first() {
            p.body.drain(at..at + 2);
        }
    }
    out.push(Input::new(
        "an EPH marker dropped in each tile-part",
        together(&dropped),
        &["MissingEph"],
    ));
    // Inline headers with no SOP: the first packet's header damaged.
    let mut inline = apart(&tiled_image(Markers::NONE, 23));
    inline.parts[1].body[0] ^= 0xFF;
    inline.parts[3].body[1] ^= 0x3C;
    out.push(Input::new(
        "inline packet headers damaged",
        together(&inline),
        &[],
    ));
    // Packed headers damaged.
    let mut ppm = apart(&tiled_image(Markers::PPM, 24));
    let at = find(&ppm.main, 0xFF60).unwrap();
    let len = ppm.main[at].len();
    for k in [12, len / 3, len / 2] {
        ppm.main[at][k] ^= 0x96;
    }
    out.push(Input::new(
        "PPM packet headers damaged",
        together(&ppm),
        &[],
    ));
    let mut ppt = apart(&tiled_image(Markers::PPT, 25));
    for p in ppt.parts.iter_mut().step_by(3) {
        let at = find(&p.header, 0xFF61).unwrap();
        let len = p.header[at].len();
        p.header[at][len / 2] ^= 0x69;
    }
    out.push(Input::new(
        "PPT packet headers damaged",
        together(&ppt),
        &[],
    ));
    // PPT cut short of the packets' headers.
    let mut cut = apart(&tiled_image(Markers::PPT, 26));
    let at = find(&cut.parts[0].header, 0xFF61).unwrap();
    let seg = &mut cut.parts[0].header[at];
    let keep = seg.len() / 2;
    seg.truncate(keep);
    let len = (keep - 2) as u16;
    seg[2..4].copy_from_slice(&len.to_be_bytes());
    out.push(Input::new("a PPT segment cut short", together(&cut), &[]));
    out
}

/// The code-block styles, alone and together.
fn styles() -> Vec<(&'static str, BlockStyle)> {
    vec![
        ("no style", BlockStyle::NONE),
        ("bypass", BlockStyle::BYPASS),
        ("reset", BlockStyle::RESET),
        ("termination on each pass", BlockStyle::TERMINATE_ALL),
        ("vertically causal", BlockStyle::VERTICALLY_CAUSAL),
        ("predictable termination", BlockStyle::PREDICTABLE),
        ("segmentation symbols", BlockStyle::SEGMENTATION),
        (
            "bypass and termination on each pass",
            BlockStyle::BYPASS | BlockStyle::TERMINATE_ALL,
        ),
        ("every style", BlockStyle::from_bits(0x3F).unwrap()),
    ]
}

/// Inputs of damaged code-blocks: in every code-block style, packet
/// headers in PPM so that damage to the tile-parts' bytes reaches the
/// code-blocks alone; and those a decode warns of.
fn block_inputs() -> Vec<Input> {
    let mut out = Vec::new();
    for (k, (what, style)) in styles().into_iter().enumerate() {
        let params = layered()
            .reversible(k % 2 == 0)
            .block_style(style)
            .markers(Markers::PPM);
        let bytes = encode(params, 48, 40, 3, 30 + k as u32);
        out.push(Input::new(format!("{what}, whole"), bytes.clone(), &[]));
        let a = apart(&bytes);
        let body = a.parts[0].body.len();
        for (d, (at, xor)) in [(body / 5, 0x10), (body / 2, 0xFF), (body * 4 / 5, 0x81)]
            .into_iter()
            .enumerate()
        {
            let mut b = a.clone();
            b.parts[0].body[at] ^= xor;
            b.parts[0].body[at + 1] = 0xFF;
            out.push(Input::new(
                format!("{what}, code-block bytes damaged ({d})"),
                together(&b),
                &[],
            ));
        }
    }
    // A marker inside a code-block's bytes.
    let a = apart(&encode(
        layered().reversible(true).markers(Markers::PPM),
        48,
        40,
        1,
        40,
    ));
    let mut marked = a.clone();
    let at = marked.parts[0].body.len() / 3;
    marked.parts[0].body[at..at + 2].copy_from_slice(&[0xFF, 0xA0]);
    out.push(Input::new(
        "a marker in a code-block",
        together(&marked),
        &["MarkerInCodeBlock"],
    ));
    // Segmentation symbols declared over code-blocks coded without them.
    let mut segsym = apart(&encode(layered().reversible(true), 48, 40, 3, 41));
    seg_mut(&mut segsym.main, 0xFF52)[12] |= 0x20;
    out.push(Input::new(
        "segmentation symbols declared, none coded",
        together(&segsym),
        &["BadSegmentationSymbol"],
    ));
    // Predictable termination declared over passes flushed as usual, which
    // a strict decode alone looks for.
    let mut erterm = apart(&encode(layered().reversible(true), 48, 40, 3, 42));
    seg_mut(&mut erterm.main, 0xFF52)[12] |= 0x10;
    out.push(Input::new(
        "predictable termination declared, not coded",
        together(&erterm),
        &[],
    ));
    // Fewer guard bits, so that blocks have more passes than their
    // bit-planes allow.
    let mut guard = apart(&encode(layered().reversible(true), 48, 40, 3, 43));
    let qcd = seg_mut(&mut guard.main, 0xFF5C);
    qcd[4] &= 0x1F;
    out.push(Input::new(
        "guard bits lowered: too many passes",
        together(&guard),
        &["TooManyPasses"],
    ));
    // Background bits past Mb under a region-of-interest shift: a flat
    // background 5 above mid-grey whose shift is raised past Mb by more
    // than its three bits.
    for reversible in [true, false] {
        let (bytes, at, shift, mb) = region_over_a_flat_background(reversible);
        let mut bytes = bytes;
        bytes[at] = shift + mb;
        out.push(Input::new(
            format!("background bits past Mb, reversible {reversible}"),
            bytes,
            &["BackgroundPastMb"],
        ));
    }
    out
}

/// An 8 by 8 image of one 8-bit component and no decomposition level,
/// coded reversibly or under the 9/7 at a step of one code value, with a
/// region of interest over its first four columns and a background 5
/// above mid-grey: its codestream, the offset of its RGN marker segment's
/// shift, that shift, and its one subband's Mb.
fn region_over_a_flat_background(reversible: bool) -> (Vec<u8>, usize, u8, u8) {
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
    let rgn = positions(&bytes, [0xFF, 0x5E])[0];
    assert_eq!(bytes[rgn + 5], 0, "Maxshift");
    let qcd = positions(&bytes, [0xFF, 0x5C])[0];
    let mb = (bytes[qcd + 4] >> 5) + (bytes[qcd + 5] >> 3) - 1;
    (bytes.clone(), rgn + 6, bytes[rgn + 6], mb)
}

/// Inputs of colour transforms a decode skips, or applies over components
/// of other bit depths, and of a main header's that some tiles skip.
fn colour_inputs() -> Vec<Input> {
    let lossless = || EncodeParams::builder().reversible(true).levels(2);
    let mut out = Vec::new();
    // One component, under a colour transform.
    let mut one = apart(&encode(lossless(), 32, 24, 1, 50));
    seg_mut(&mut one.main, 0xFF52)[8] = 1;
    out.push(Input::new(
        "a colour transform of one component",
        together(&one),
        &["ColourTransformSkipped"],
    ));
    // Three components, the third of 6 bits, under a colour transform.
    let (w, h) = (32u32, 24u32);
    let px = texture(w, h, 3, 51);
    let plane = |c: usize| -> Vec<u8> { px.iter().skip(c).step_by(3).copied().collect() };
    let planes = [
        plane(0),
        plane(1),
        plane(2).iter().map(|v| v >> 2).collect(),
    ];
    let comps = [
        ComponentRef::new(&*planes[0], w, h, w as usize),
        ComponentRef::new(&*planes[1], w, h, w as usize),
        ComponentRef::new(&*planes[2], w, h, w as usize).precision(6, false),
    ];
    for (what, params) in [
        ("one tile", lossless()),
        ("tiles", lossless().tiles(Tiles::new(16, 16).offset(0, 0))),
    ] {
        let bytes = Encoder::new(params.build().unwrap())
            .encode_components(&Components::new(w, h, &comps))
            .unwrap();
        let mut depths = apart(&bytes);
        seg_mut(&mut depths.main, 0xFF52)[8] = 1;
        out.push(Input::new(
            format!("a colour transform over other bit depths, {what}"),
            together(&depths),
            &["ColourTransformDepth"],
        ));
    }
    // Three components in two tiles; the second's second component of the
    // irreversible wavelet by a COC of its own, so that its decode skips
    // the main header's colour transform, which the first applies.
    let mut mixed = apart(&encode(
        lossless().tiles(Tiles::new(16, 16).offset(0, 0)),
        32,
        16,
        3,
        52,
    ));
    let cod = mixed.main[find(&mixed.main, 0xFF52).unwrap()].clone();
    assert_eq!(cod[8], 1, "the main header's colour transform");
    let mut spcoc = cod[9..].to_vec();
    spcoc[4] = 0;
    let mut coc = vec![1, cod[4] & 1];
    coc.extend_from_slice(&spcoc);
    let second = mixed.parts.iter().position(|p| p.tile == 1).unwrap();
    mixed.parts[second].header.push(segment(0xFF53, &coc));
    out.push(Input::new(
        "a main colour transform a tile skips",
        together(&mixed),
        &["ColourTransformSkipped"],
    ));
    // RPCL over a component three samples apart, which B.12.1.3 does not
    // allow: an encode of one layer and one precinct a resolution, whose
    // packets lie in the same order under LRCP and RPCL, named RPCL.
    let (w, h) = (36u32, 30u32);
    let full = texture(w, h, 1, 54);
    let third: Vec<u8> = texture(w / 3, h / 3, 1, 55);
    let comps = [
        ComponentRef::new(&*full, w, h, w as usize),
        ComponentRef::new(&*third, w / 3, h / 3, (w / 3) as usize).subsampling(3, 3),
    ];
    let lrcp = Encoder::new(lossless().build().unwrap())
        .encode_components(&Components::new(w, h, &comps))
        .unwrap();
    let mut rpcl = apart(&lrcp);
    // Lcod, Scod, then SGcod's progression.
    seg_mut(&mut rpcl.main, 0xFF52)[5] = 2;
    out.push(Input::new(
        "RPCL over a component three samples apart",
        together(&rpcl),
        &["ProgressionSampling"],
    ));
    // Profile 0 declared over tiles it does not allow.
    let mut profile = apart(&tiled_image(Markers::NONE, 53));
    seg_mut(&mut profile.main, 0xFF51)[4..6].copy_from_slice(&[0, 1]);
    out.push(Input::new(
        "Profile 0 declared over small tiles",
        together(&profile),
        &["ProfileRestriction"],
    ));
    out
}

/// HTJ2K inputs, which pass through, and a region-of-interest shift past
/// T.814 A.5's 37, which a transcode lowers to its subbands' Mb (at most
/// 7 guard bits and 31 of exponent less one, 37, so that a shift past 37
/// is always lowered, never carried).
fn ht_and_region_inputs() -> Vec<Input> {
    let mut out = Vec::new();
    let ht = encode(
        EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .layers(&[Layer::Bytes(900), Layer::All]),
        40,
        32,
        3,
        80,
    );
    let mut damaged = ht.clone();
    let at = damaged.len() * 2 / 3;
    damaged[at] ^= 0x5A;
    // Prefixes of both, which pass through too, whatever they hold whole:
    // no layer, or the first of the two.
    for eighths in [1, 3, 5, 7] {
        for (what, whole) in [("", &ht), (" damaged", &damaged)] {
            out.push(Input::new(
                format!("a prefix of {eighths} eighths of an HTJ2K codestream{what}"),
                whole[..whole.len() * eighths / 8].to_vec(),
                &["Truncated"],
            ));
        }
    }
    out.push(Input::new("an HTJ2K codestream", ht.clone(), &[]));
    out.push(Input::new("an HTJ2K codestream damaged", damaged, &[]));
    out.push(Input::new(
        "a JPH file",
        encode(
            EncodeParams::builder()
                .block_style(BlockStyle::HT)
                .jp2(Jp2::new()),
            40,
            32,
            3,
            81,
        ),
        &[],
    ));
    // A region's shift raised from the encoder's to 40, past 37.
    let mut raised = apart(&encode(
        layered().roi(Roi::new().rect(6, 6, 20, 16)),
        40,
        32,
        3,
        82,
    ));
    for seg in raised.main.iter_mut().filter(|s| be16(s, 0) == 0xFF5E) {
        *seg.last_mut().unwrap() = 40;
    }
    out.push(Input::new(
        "a region shift raised past 37",
        together(&raised),
        &[],
    ));
    // HT code-blocks given by a tile-part header's COD alone, the main
    // header's giving Part 1 ones: HTJ2K, which passes through.
    let mut tile_ht = apart(&ht);
    let cod = seg_mut(&mut tile_ht.main, 0xFF52).clone();
    seg_mut(&mut tile_ht.main, 0xFF52)[12] = 0;
    let first = tile_ht.parts.iter_mut().find(|p| p.index == 0).unwrap();
    first.header.insert(0, cod);
    out.push(Input::new(
        "HT code-blocks in a tile-part header's COD alone",
        together(&tile_ht),
        &[],
    ));
    // HT code-blocks in the main header's COD, and a COC that gives the one
    // component Part 1 ones: no tile-component codes HT code-blocks, so the
    // input is no HTJ2K codestream, and is transcoded.
    let mut taken_back = apart(&encode(layered(), 40, 32, 1, 83));
    let cod = seg_mut(&mut taken_back.main, 0xFF52);
    let mut coc = vec![0, cod[4] & 1];
    coc.extend_from_slice(&cod[9..]);
    cod[12] = 0x40;
    let at = find(&taken_back.main, 0xFF52).unwrap();
    taken_back.main.insert(at + 1, segment(0xFF53, &coc));
    out.push(Input::new(
        "HT code-blocks in the COD, and Part 1 ones in a COC",
        together(&taken_back),
        &["HtNotDeclared"],
    ));
    // An HTJ2K codestream whose Rsiz says it is none: a parse warns, and it
    // passes through.
    let mut undeclared = ht.clone();
    assert_eq!(be16(&undeclared, 2), 0xFF51);
    undeclared[6] &= !0x40;
    out.push(Input::new(
        "an HTJ2K codestream that does not declare itself",
        undeclared,
        &["HtNotDeclared"],
    ));
    // An HTJ2K codestream whose SIZ gives a length six bytes past its own:
    // a parse warns and reads on, finding the CAP marker segment after
    // it, so that the input declares itself HTJ2K as it did, and passes
    // through. A walk by the lengths would not reach the CAP.
    let mut long_siz = ht.clone();
    let lsiz = be16(&long_siz, 4) + 6;
    long_siz[4..6].copy_from_slice(&lsiz.to_be_bytes());
    out.push(Input::new(
        "an HTJ2K codestream whose SIZ gives too long a length",
        long_siz,
        &["BadSegmentLength FF51"],
    ));
    out
}

/// Headers damaged by a marker segment shorter or longer than it may be,
/// where a copy of its bytes would be read past its end, or would lose the
/// segments after it.
fn segment_length_inputs() -> Vec<Input> {
    let clean = apart(&encode(
        layered().markers(Markers::TLM).comment("hello"),
        40,
        32,
        3,
        90,
    ));
    // A TLM of its index alone, which lacks the Stlm that says how wide its
    // entries are.
    let mut short = clean.clone();
    *seg_mut(&mut short.main, 0xFF55) = segment(0xFF55, &[0]);
    // A COM whose length is one too many.
    let mut long = clean;
    seg_mut(&mut long.main, 0xFF64)[3] += 1;
    vec![
        Input::new(
            "a TLM without its Stlm",
            together(&short),
            &["BadSegmentLength FF55"],
        ),
        Input::new(
            "a COM one byte too long",
            together(&long),
            &["BadSegmentLength FF64"],
        ),
    ]
}

/// The codestream `code` as the last box of a JP2 file without a header
/// box, after as many spare signature boxes as a parse keeps warnings:
/// each is a warning, so that none of the codestream's own is kept.
fn crowded(code: &[u8]) -> Vec<u8> {
    let mut file = Vec::new();
    let mut boxed = |kind: &[u8; 4], contents: &[u8]| {
        file.extend_from_slice(&(contents.len() as u32 + 8).to_be_bytes());
        file.extend_from_slice(kind);
        file.extend_from_slice(contents);
    };
    boxed(b"jP  ", &[0x0D, 0x0A, 0x87, 0x0A]);
    boxed(b"ftyp", b"jp2 \0\0\0\0jp2 ");
    for _ in 0..transcode_check::MOST_WARNINGS {
        boxed(b"jP  ", &[]);
    }
    // A length of 0: to the file's end, as a raw codestream runs.
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(b"jp2c");
    file.extend_from_slice(code);
    file
}

/// JP2 files whose boxes a lenient parse works around.
fn jp2_inputs() -> Vec<Input> {
    let file = encode(layered().jp2(Jp2::new()), 40, 32, 3, 60);
    // The boxes of the header box: their offsets and types.
    let jp2h = file.windows(4).position(|w| w == b"jp2h").unwrap() - 4;
    let boxes = |b: &[u8]| -> Vec<(usize, [u8; 4])> {
        let end = jp2h + u32::from_be_bytes(b[jp2h..jp2h + 4].try_into().unwrap()) as usize;
        let mut at = jp2h + 8;
        let mut v = Vec::new();
        while at < end {
            let len = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
            v.push((at, b[at + 4..at + 8].try_into().unwrap()));
            at += len;
        }
        v
    };
    let mut out = Vec::new();
    let found = boxes(&file);
    let (ihdr, _) = found.iter().find(|(_, k)| k == b"ihdr").unwrap();
    let mut wide = file.clone();
    wide[ihdr + 12] ^= 0x01;
    out.push(Input::new(
        "a JP2 image header of another height",
        wide,
        &["InvalidBox ihdr"],
    ));
    let (colr, _) = found.iter().find(|(_, k)| k == b"colr").unwrap();
    let mut unknown = file.clone();
    unknown[colr + 4..colr + 8].copy_from_slice(b"xxxx");
    out.push(Input::new(
        "a JP2 file without a colour specification",
        unknown,
        &["MissingBox colr"],
    ));
    // The image header box after the box that follows it.
    let (first, second) = (found[0].0, found[1].0);
    assert_eq!(&found[0].1, b"ihdr");
    let len = |at: usize| u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
    let mut swapped = file.clone();
    let (a, b) = (&file[first..second], &file[second..second + len(second)]);
    swapped[first..first + b.len()].copy_from_slice(b);
    swapped[first + b.len()..first + b.len() + a.len()].copy_from_slice(a);
    out.push(Input::new(
        "a JP2 image header box not first",
        swapped,
        &["MisplacedBox ihdr"],
    ));
    out
}

/// A generator of numbers for mutants, the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// `count` mutants of `bytes`, from `seed`: a bit flipped, bytes set, a
/// run of bytes set, a cut, or a few of those together, each past the
/// first `keep` bytes.
fn mutants(name: &str, bytes: &[u8], keep: usize, count: usize, seed: u64) -> Vec<Input> {
    let mut rng = Rng(seed | 1);
    let mut out = Vec::new();
    let span = bytes.len().saturating_sub(keep).max(1);
    for m in 0..count {
        let mut b = bytes.to_vec();
        for _ in 0..=rng.below(3) {
            let at = keep + rng.below(span);
            if at >= b.len() {
                continue;
            }
            match rng.below(5) {
                0 => b[at] ^= 1 << rng.below(8),
                1 => b[at] = [0x00, 0xFF, 0x90, 0x7F][rng.below(4)],
                2 => {
                    let end = (at + 1 + rng.below(16)).min(b.len());
                    let v = rng.next() as u8;
                    b[at..end].fill(v);
                }
                3 => b.truncate(at),
                _ => {
                    let v = rng.next() as u8;
                    b.insert(at, v);
                }
            }
        }
        out.push(Input::new(format!("{name}, mutant {m}"), b, &[]));
    }
    out
}

/// Mutants of encoder-made codestreams of tiles, layers and precincts.
fn mutant_inputs(count: usize) -> Vec<Input> {
    let mut out = Vec::new();
    let bases = [
        (
            "tiles, SOP, EPH, pointers",
            tiled_image(pointers() | Markers::SOP | Markers::EPH, 70),
        ),
        ("tiles, PPM", tiled_image(Markers::PPM, 71)),
        (
            "reversible, tiles by resolution, PPT",
            encode(
                layered()
                    .reversible(true)
                    .tiles(Tiles::new(24, 24).offset(0, 0))
                    .tile_parts(TileParts::Resolutions)
                    .markers(Markers::PPT | Markers::SOP),
                48,
                40,
                3,
                72,
            ),
        ),
        (
            "bypass, every pass terminated",
            encode(
                layered().block_style(BlockStyle::BYPASS | BlockStyle::TERMINATE_ALL),
                48,
                40,
                3,
                73,
            ),
        ),
    ];
    for (k, (name, bytes)) in bases.iter().enumerate() {
        // Past SIZ, so that most mutants parse.
        let keep = 2 + 2 + usize::from(be16(bytes, 4));
        out.extend(mutants(name, bytes, keep, count, 0x9E37_79B9 + k as u64));
    }
    out
}

/// An input whose POC marker segment gives two progression volumes, and
/// the limit of one volume a lenient decode reads it under
/// ([`pnj2k::Warning::TooManyVolumes`]).
fn volumes_input() -> (Input, Limits) {
    let bytes = encode(
        layered().progression_changes(&[
            ProgressionChange::new(Progression::Rlcp, 0..2, 0..3, 3),
            ProgressionChange::new(Progression::Lrcp, 2..3, 0..3, 3),
        ]),
        48,
        40,
        3,
        56,
    );
    let input = Input::new(
        "two progression volumes under a limit of one",
        bytes,
        &["TooManyVolumes"],
    );
    (input, Limits::default().max_progression_volumes(1))
}

/// Every input built here.
fn built_inputs() -> Vec<Input> {
    let mut all = clean_inputs();
    all.extend(parse_inputs());
    all.extend(packet_inputs());
    all.extend(block_inputs());
    all.extend(colour_inputs());
    all.extend(jp2_inputs());
    all.extend(segment_length_inputs());
    all.extend(ht_and_region_inputs());
    all.extend(mutant_inputs(40));
    all
}

// ---------------------------------------------------------------------
// Running the check.

/// The kinds of warning a lenient parse and a lenient decode of `bytes`
/// give, under `limits`.
fn warned(bytes: &[u8], limits: Limits) -> Vec<String> {
    let Ok(cs) = Codestream::parse_with_limits(bytes, Mode::Lenient, limits) else {
        return Vec::new();
    };
    let mut kinds: Vec<String> = cs.warnings().iter().map(warning_kind).collect();
    let req = DecodeRequest::new().float_planes(true);
    match Decoder::new().decode_planes(&cs, bytes, &req) {
        Ok(planes) => kinds.extend(planes.warnings().iter().map(warning_kind)),
        Err(error) => kinds.push(format!("(the decode fails: {error})")),
    }
    kinds
}

/// What a run found: the inputs checked, those that asked nothing, and the
/// failures, each with its input's name.
#[derive(Default)]
struct Found {
    held: usize,
    not_asked: usize,
    /// Of the inputs that held: the forms transcoded, those a limit
    /// stopped, the decodes compared, the inputs that something was
    /// repaired of, those that carried a flaw or passed through, and those
    /// that parsed strictly.
    forms: usize,
    limited: usize,
    cells: usize,
    repaired: usize,
    carried: usize,
    strict: usize,
    failures: Vec<(String, Failure)>,
    /// The inputs whose check panicked, with the panic's message.
    panics: Vec<(String, String)>,
}

impl Found {
    /// `more` added to what was found.
    fn add(&mut self, more: Found) {
        self.held += more.held;
        self.not_asked += more.not_asked;
        self.forms += more.forms;
        self.limited += more.limited;
        self.cells += more.cells;
        self.repaired += more.repaired;
        self.carried += more.carried;
        self.strict += more.strict;
        self.failures.extend(more.failures);
        self.panics.extend(more.panics);
        self.failures.sort_by(|a, b| a.0.cmp(&b.0));
        self.panics.sort();
    }

    /// The failures by where they failed, each with its inputs.
    fn by_site(&self) -> BTreeMap<String, Vec<String>> {
        let mut sites: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (name, failure) in &self.failures {
            let line = format!("{name}: {failure}");
            sites.entry(failure.site()).or_default().push(line);
        }
        sites
    }

    /// A summary, the failures grouped by where they failed.
    fn summary(&self) -> String {
        let mut s = format!(
            "{} held, {} asked nothing, {} failed; of those that held, {} forms transcoded, \
             {} stopped by a limit, {} decodes compared, {} repaired, {} carried a flaw or \
             passed through, {} parsed strictly\n",
            self.held,
            self.not_asked,
            self.failures.len(),
            self.forms,
            self.limited,
            self.cells,
            self.repaired,
            self.carried,
            self.strict,
        );
        for (name, message) in &self.panics {
            let _ = writeln!(s, "\npanicked: {name}: {message}");
        }
        for (site, lines) in self.by_site() {
            let _ = writeln!(s, "\n{site} ({}):", lines.len());
            for line in lines {
                let _ = writeln!(s, "  {line}");
            }
        }
        s
    }

    /// Prints the summary, and fails on every panic and every failure.
    fn assert(&self) {
        let mut fatal: Vec<String> = self
            .panics
            .iter()
            .map(|(name, message)| format!("{name}: panicked: {message}"))
            .collect();
        fatal.extend(self.failures.iter().map(|(name, f)| format!("{name}: {f}")));
        let summary = self.summary();
        // The summary, where `PNJ2K_TRANSCODE_FINDINGS` names a file for it.
        if let Some(path) = std::env::var_os("PNJ2K_TRANSCODE_FINDINGS") {
            fs::write(path, &summary).unwrap();
        }
        eprintln!("{summary}");
        assert!(fatal.is_empty(), "{}", fatal.join("\n"));
    }
}

/// Checks every input on `threads` threads of its own.
fn run(inputs: &[Input], how: &How, threads: usize) -> Found {
    let next = AtomicUsize::new(0);
    let found = Mutex::new(Found::default());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(input) = inputs.get(i) else {
                        break;
                    };
                    let result = panic::catch_unwind(AssertUnwindSafe(|| check(&input.bytes, how)));
                    let mut found = found.lock().unwrap();
                    let result = match result {
                        Ok(result) => result,
                        Err(panic) => {
                            let message = panic
                                .downcast_ref::<String>()
                                .cloned()
                                .or_else(|| panic.downcast_ref::<&str>().map(|m| (*m).to_owned()))
                                .unwrap_or_default();
                            found.panics.push((input.name.clone(), message));
                            continue;
                        }
                    };
                    match result {
                        Ok(Checked::Held {
                            forms,
                            limited,
                            cells,
                            repairs,
                            strict,
                        }) => {
                            found.held += 1;
                            found.forms += forms;
                            found.limited += limited;
                            found.cells += cells;
                            found.repaired += usize::from(!repairs.is_empty());
                            found.carried += usize::from(repairs.carried());
                            found.strict += usize::from(strict);
                        }
                        Ok(Checked::NotAsked(_)) => found.not_asked += 1,
                        Err(failure) => found.failures.push((input.name.clone(), failure)),
                    }
                }
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.failures.sort_by(|a, b| a.0.cmp(&b.0));
    found.panics.sort();
    found
}

/// Writes each input, as the transcode fuzz target reads one (a byte
/// choosing every form on two threads, and 255 keeping it whole), into the
/// directory `PNJ2K_TRANSCODE_SEEDS` names, if it names one: a seed corpus.
fn write_seeds(inputs: &[Input]) {
    let Some(dir) = std::env::var_os("PNJ2K_TRANSCODE_SEEDS") else {
        return;
    };
    let dir = PathBuf::from(dir);
    fs::create_dir_all(&dir).unwrap();
    for (i, input) in inputs.iter().enumerate() {
        let mut seed = vec![0x43, 255];
        seed.extend_from_slice(&input.bytes);
        fs::write(dir.join(format!("built-{i:04}")), seed).unwrap();
    }
}

/// Each input built to give a warning gives it: the input set covers what
/// it says it covers.
#[test]
fn each_built_input_gives_the_warnings_it_is_built_to_give() {
    let mut missing = Vec::new();
    let (volumes, limits) = volumes_input();
    let inputs = built_inputs().into_iter().map(|i| (i, Limits::default()));
    for (input, limits) in inputs.chain([(volumes, limits)]) {
        let kinds = warned(&input.bytes, limits);
        for want in &input.expect {
            if !kinds.iter().any(|k| k.starts_with(want)) {
                missing.push(format!("{}: no {want} in {kinds:?}", input.name));
            }
        }
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
}

/// A lenient transcode of each built input, in every form, on one thread
/// and three, succeeds wherever a lenient decode does, but for a prefix
/// that holds no layer whole; its output decodes at every discard and every
/// layer it keeps to the samples a lenient decode of the input gives there,
/// and into its pixels; it conforms where nothing was carried, and carries
/// a colour transform over other bit depths with that warning alone; an
/// HTJ2K input passes through. A strict transcode is refused where a
/// strict decode is, and writes the lenient one's bytes elsewhere.
#[test]
fn lenient_transcodes_of_built_inputs_decode_as_the_input_does() {
    let inputs = built_inputs();
    write_seeds(&inputs);
    let mut found = run(&inputs, &How::default(), 4);
    let (volumes, limits) = volumes_input();
    let how = How {
        limits,
        ..How::default()
    };
    found.add(run(&[volumes], &how, 1));
    found.assert();
}

/// A parse keeps so many warnings and drops the rest, and what a transcode
/// repairs does not turn on which it kept. Each built codestream, in a JP2
/// file whose boxes fill the list before the codestream is read, holds to
/// the check as it does alone, and becomes the codestream it becomes
/// alone, of the same repairs but the boxes'. Such files made the
/// transcoder copy damaged headers as though they were sound, which
/// panicked on a TLM too short for its Stlm, and refuse an HTJ2K
/// codestream that does not declare itself.
#[test]
fn warnings_past_those_kept_are_repaired_alike() {
    let inputs: Vec<Input> = built_inputs()
        .into_iter()
        .filter(|i| i.bytes.starts_with(&[0xFF, 0x4F]))
        .collect();
    let files: Vec<Input> = inputs
        .iter()
        .map(|i| Input::new(format!("{}, crowded", i.name), crowded(&i.bytes), &[]))
        .collect();
    run(&files, &How::default(), 4).assert();

    let transcode = |data: &[u8], form: Layers| {
        let cs = Codestream::parse(data, Mode::Lenient).ok()?;
        let mut out = Vec::new();
        Transcoder::new(TranscodeParams::new().layers(form))
            .transcode_into(&cs, data, &mut out)
            .ok()
            .map(|report| (out, report.repairs, cs.warnings().len()))
    };
    let mut compared = 0;
    for (input, file) in inputs.iter().zip(&files) {
        for form in [Layers::One, Layers::Kept, Layers::Exact] {
            let alone = transcode(&input.bytes, form);
            let boxed = transcode(&file.bytes, form);
            let Some((alone, repairs, _)) = alone else {
                assert!(boxed.is_none(), "{}, {form:?}", file.name);
                continue;
            };
            let (boxed, boxed_repairs, warned) =
                boxed.unwrap_or_else(|| panic!("{}, {form:?}: refused", file.name));
            assert_eq!(warned, transcode_check::MOST_WARNINGS, "{}", file.name);
            compared += 1;
            if repairs.contains(Repairs::PASSED_THROUGH) {
                assert_eq!(boxed_repairs, repairs, "{}, {form:?}", file.name);
                assert!(boxed == file.bytes, "{}, {form:?}", file.name);
                continue;
            }
            assert_eq!(
                boxed_repairs,
                repairs | Repairs::BOXES,
                "{}, {form:?}",
                file.name
            );
            // The codestream box is the last, and holds it whole.
            assert!(boxed.ends_with(&alone), "{}, {form:?}", file.name);
            let at = boxed.len() - alone.len();
            assert_eq!(&boxed[at - 4..at], b"jp2c", "{}, {form:?}", file.name);
        }
    }
    assert!(compared > 100, "{compared}");
}

/// Each input under `fuzz/regressions/transcode`, shrunk from one that
/// made the transcode fuzz target fail, passes the target's check as the
/// target reads it.
#[test]
fn the_transcode_fuzz_regressions_pass() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz/regressions/transcode");
    let files = files_in(&dir);
    assert!(!files.is_empty(), "no inputs under {}", dir.display());
    let mut failed = Vec::new();
    for path in &files {
        let input = fs::read(path).unwrap();
        let (how, data) = How::of_fuzz_input(&input).expect("two bytes of choices");
        if let Err(failure) = check(data, &how) {
            failed.push(format!("{}: {failure}", path.display()));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The report's warnings compare with a decode's in their order, but for
/// each tile's code-block warnings, which a transcode and a decode may meet
/// in other orders, and which may differ where both lists are full.
#[test]
fn a_tiles_code_block_warnings_compare_in_any_order() {
    let marker = Warning::MarkerInCodeBlock { tile: 3 };
    let passes = Warning::TooManyPasses { tile: 3 };
    let ended = Warning::BadTermination { tile: 3 };
    let packet = Warning::BadPacketHeader { tile: 3 };
    let next = Warning::BadTermination { tile: 4 };
    // `n` warnings of missing tiles, then `last`.
    let list = |n: u32, last: &[&Warning]| {
        let mut w: Vec<Warning> = (0..n).map(|tile| Warning::MissingTile { tile }).collect();
        w.extend(last.iter().map(|&l| l.clone()));
        w
    };
    let alike = |a: &[&Warning], b: &[&Warning]| warned_alike(&list(0, a), &list(0, b));
    assert!(alike(
        &[&packet, &marker, &ended, &next],
        &[&packet, &ended, &marker, &next]
    ));
    // Across tiles, or past another warning, the order holds; and a kind
    // left out is no other order.
    assert!(!alike(&[&marker, &next], &[&next, &marker]));
    assert!(!alike(
        &[&marker, &packet, &ended],
        &[&ended, &packet, &marker]
    ));
    assert!(!alike(&[&marker, &ended], &[&marker]));
    // Where both lists are full, the last tile's code-block warnings may be
    // others of the tile's, as many of them; not where either has room.
    let full = |a: &[&Warning], b: &[&Warning]| warned_alike(&list(254, a), &list(254, b));
    assert!(full(&[&marker, &ended], &[&passes, &ended]));
    assert!(!full(&[&marker, &ended], &[&marker, &next]));
    assert!(!warned_alike(
        &list(255, &[&marker]),
        &list(254, &[&passes, &ended])
    ));
    assert!(!warned_alike(
        &list(20, &[&marker, &ended]),
        &list(20, &[&passes, &ended])
    ));
}

// ---------------------------------------------------------------------
// The data sets.

/// The files of `dir` and its subdirectories, sorted.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(files_in(&path));
        } else {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// Whether `path` names a codestream or a JP2 file by its extension.
fn coded(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        ext.as_deref(),
        Some("j2k" | "j2c" | "jp2" | "jpc" | "jpx" | "jpf" | "jph" | "jhc")
    )
}

/// `bytes` and its prefixes: at the end of each layer, and at sixteenths.
fn with_prefixes(name: &str, bytes: &[u8]) -> Vec<Input> {
    let mut out = vec![Input::new(name, bytes.to_vec(), &[])];
    if let Ok(cs) = Codestream::parse(bytes, Mode::Lenient)
        && let Ok(ends) = cs.layer_ends(bytes)
    {
        for (l, &end) in ends.iter().enumerate() {
            let end = usize::try_from(end).unwrap_or(usize::MAX);
            if end < bytes.len() {
                out.push(Input::new(
                    format!("{name} to layer {}", l + 1),
                    bytes[..end].to_vec(),
                    &[],
                ));
            }
        }
    }
    for sixteenths in [2, 5, 9, 13] {
        out.push(Input::new(
            format!("{name}, {sixteenths} sixteenths"),
            bytes[..bytes.len() * sixteenths / 16].to_vec(),
            &[],
        ));
    }
    out
}

/// The check, over OpenJPEG's conformance and nonregression files (many
/// of them damaged) and the prefixes of T.803's Part 1 streams, under
/// `PNJ2K_CONFORMANCE`; T.803's own codestreams, where
/// `PNJ2K_T803_CODESTREAMS` names its electronic attachment's `files`
/// directory; and a corpus of textures with mutants of each, under
/// `PNJ2K_CORPUS`. Each set named is checked; every failing input is
/// listed with its reason, grouped by where it failed.
#[test]
#[ignore = "needs the data sets: set PNJ2K_CONFORMANCE, PNJ2K_CORPUS or PNJ2K_T803_CODESTREAMS"]
fn lenient_transcodes_of_the_data_sets_decode_as_the_input_does() {
    let threads = std::env::var("PNJ2K_TEST_THREADS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(4);
    let mut found = Found::default();
    let mut add = |more: Found| found.add(more);
    let mut any = false;
    if let Some(dir) = std::env::var_os("PNJ2K_CONFORMANCE").map(PathBuf::from) {
        any = true;
        let mut inputs = Vec::new();
        for path in files_in(&dir.join("input"))
            .into_iter()
            .filter(|p| coded(p))
        {
            let bytes = fs::read(&path).unwrap();
            let name = path.strip_prefix(&dir).unwrap().display().to_string();
            let part_1 = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("p0_") || n.starts_with("p1_"));
            if part_1 {
                inputs.extend(with_prefixes(&name, &bytes));
            } else {
                inputs.push(Input::new(name, bytes, &[]));
            }
        }
        add(run(&inputs, &How::default(), threads));
    }
    if let Some(dir) = std::env::var_os("PNJ2K_T803_CODESTREAMS").map(PathBuf::from) {
        any = true;
        let inputs: Vec<Input> = files_in(&dir)
            .into_iter()
            .filter(|p| coded(p))
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                let name = path.strip_prefix(&dir).unwrap().display().to_string();
                Input::new(name, bytes, &[])
            })
            .collect();
        add(run(&inputs, &How::default(), threads));
    }
    if let Some(dir) = std::env::var_os("PNJ2K_CORPUS").map(PathBuf::from) {
        any = true;
        // The textures whole, then mutants of each, which check fewer
        // forms and layers to keep the run short.
        let mut whole = Vec::new();
        let mut mutated = Vec::new();
        for (i, path) in files_in(&dir).into_iter().filter(|p| coded(p)).enumerate() {
            let bytes = fs::read(&path).unwrap();
            // Texture names stay out of the output: an index names each.
            let name = format!("corpus {i}");
            let keep = 2 + 2 + usize::from(be16(&bytes, 4));
            mutated.extend(mutants(&name, &bytes, keep, 4, 0x5EED + i as u64));
            whole.push(Input::new(name, bytes, &[]));
        }
        add(run(&whole, &How::default(), threads));
        let quick = How {
            threads: 1,
            most_layers: 2,
            ..How::default()
        };
        add(run(&mutated, &quick, threads));
    }
    assert!(
        any,
        "set PNJ2K_CONFORMANCE, PNJ2K_CORPUS or PNJ2K_T803_CODESTREAMS"
    );
    found.failures.sort_by(|a, b| a.0.cmp(&b.0));
    found.assert();
}
