//! Transcodes of the ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams to
//! HTJ2K, each decoded against its input and its pointer marker segments
//! walked; the JPEG committee's own transcodings of them (T.803's BSETs),
//! and its JPH files of T.803's JP2 files, made again; OpenJPEG
//! nonregression streams: one whose layers end inside codeword segments cut
//! short, and one of a colour transform a decode skips; and the pointer
//! marker segments of transcodes of encoder-made codestreams, held to the
//! tile-parts and packets they describe.
//!
//! `PNJ2K_CONFORMANCE` names the directory `cargo xtask conformance`
//! fetches into, and `PNJ2K_HTJ2K_CONFORMANCE` a clone of
//! <https://gitlab.com/wg1/htj2k-codestreams>, as for `conformance.rs`.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use pnj2k::decode::{Planes, Samples};
use pnj2k::encode::{Layer, Markers, TileParts, Tiles};
use pnj2k::transcode::{Layers, ScopedThreads, TranscodeParams, TranscodeReport, Transcoder};
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode, Warning,
};

const FORMS: [Layers; 3] = [Layers::One, Layers::Kept, Layers::Exact];

/// The Part 1 streams: every one T.803 has for Profiles 0 and 1.
const STREAMS: [&str; 23] = [
    "p0_01", "p0_02", "p0_03", "p0_04", "p0_05", "p0_06", "p0_07", "p0_08", "p0_09", "p0_10",
    "p0_11", "p0_12", "p0_13", "p0_14", "p0_15", "p0_16", "p1_01", "p1_02", "p1_03", "p1_04",
    "p1_05", "p1_06", "p1_07",
];

/// The committee's transcodings of HT code-blocks alone, by stream and the
/// magnitude bound each was made at.
const BSETS: [(&str, u8); 37] = [
    ("p0_01", 11),
    ("p0_02", 11),
    ("p0_02", 12),
    ("p0_03", 11),
    ("p0_03", 14),
    ("p0_04", 11),
    ("p0_04", 12),
    ("p0_05", 11),
    ("p0_05", 12),
    ("p0_06", 11),
    ("p0_06", 15),
    ("p0_06", 18),
    ("p0_07", 11),
    ("p0_07", 15),
    ("p0_07", 16),
    ("p0_08", 11),
    ("p0_08", 15),
    ("p0_08", 16),
    ("p0_09", 11),
    ("p0_10", 11),
    ("p0_11", 10),
    ("p0_12", 11),
    ("p0_13", 11),
    ("p0_14", 11),
    ("p0_15", 11),
    ("p0_15", 14),
    ("p0_16", 11),
    ("p1_01", 11),
    ("p1_01", 12),
    ("p1_02", 11),
    ("p1_02", 12),
    ("p1_03", 11),
    ("p1_03", 12),
    ("p1_04", 9),
    ("p1_05", 11),
    ("p1_06", 11),
    ("p1_07", 11),
];

fn part1(name: &str) -> Vec<u8> {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into");
    let path = dir.join("input/conformance").join(format!("{name}.j2k"));
    fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn committee(base: &str, magb: u8) -> Vec<u8> {
    let dir = std::env::var_os("PNJ2K_HTJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_HTJ2K_CONFORMANCE to a clone of the committee's HTJ2K codestreams");
    let (profile, number) = (&base[1..2], &base[3..]);
    let path = dir
        .join(format!("htj2k_bsets_profile{profile}"))
        .join(format!("{base}_bset"))
        .join(format!("ds{profile}_ht_{number}_b{magb}.j2k"));
    fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every component of a decode of `layers` layers, unrounded.
fn planes(data: &[u8], layers: u16) -> Planes {
    let cs = Codestream::parse(data, Mode::Strict).unwrap();
    let req = DecodeRequest::new().layers(layers).float_planes(true);
    Decoder::new().decode_planes(&cs, data, &req).unwrap()
}

/// Whether two decodes give the same samples, bit for bit.
fn same(a: &Planes, b: &Planes) -> bool {
    let bits = |s: &Samples| -> Vec<u64> {
        match s {
            Samples::F32(v) => v.iter().map(|x| u64::from(x.to_bits())).collect(),
            Samples::F64(v) => v.iter().map(|x| x.to_bits()).collect(),
            Samples::I32(v) => v.iter().map(|&x| x as u64).collect(),
            Samples::I64(v) => v.iter().map(|&x| x as u64).collect(),
            _ => Vec::new(),
        }
    };
    a.planes().len() == b.planes().len()
        && a.planes()
            .iter()
            .zip(b.planes())
            .all(|(x, y)| bits(x.samples()) == bits(y.samples()))
}

fn transcode(data: &[u8], params: TranscodeParams) -> Vec<u8> {
    transcode_report(data, params).0
}

fn transcode_report(data: &[u8], params: TranscodeParams) -> (Vec<u8>, TranscodeReport) {
    let cs = Codestream::parse(data, Mode::Strict).unwrap();
    let mut out = Vec::new();
    let report = Transcoder::new(params)
        .transcode_into(&cs, data, &mut out)
        .unwrap();
    (out, report)
}

/// A header's marker segments, each its marker and its parameters after
/// its length.
type Segments<'a> = Vec<(u16, &'a [u8])>;

/// A tile-part as its SOT marker segment gives it: its tile, its length
/// from SOT to the end of its data, its header's marker segments and its
/// bytes after SOD.
struct TilePart<'a> {
    tile: u16,
    len: u32,
    header: Segments<'a>,
    body: &'a [u8],
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// The marker segments of `b` from `at` up to a marker of `stop`, and
/// where it lies; a marker from 0xFF30 to 0xFF3F, which has no parameters
/// (T.800 A.1.3), among them.
fn segments_to(b: &[u8], mut at: usize, stop: u16) -> (Segments<'_>, usize) {
    let mut segs = Vec::new();
    while u16_at(b, at) != stop {
        if (0xFF30..=0xFF3F).contains(&u16_at(b, at)) {
            segs.push((u16_at(b, at), &b[at..at]));
            at += 2;
            continue;
        }
        let len = usize::from(u16_at(b, at + 2));
        segs.push((u16_at(b, at), &b[at + 4..at + 2 + len]));
        at += 2 + len;
    }
    (segs, at)
}

/// Codestream `b` walked by its SOT marker segments (T.800 A.4.2): its
/// main header's marker segments and each tile-part, a Psot of 0 running
/// to EOC.
fn walk(b: &[u8]) -> (Segments<'_>, Vec<TilePart<'_>>) {
    assert_eq!(u16_at(b, 0), 0xFF4F, "SOC");
    let (main, mut at) = segments_to(b, 2, 0xFF90);
    let mut parts = Vec::new();
    while u16_at(b, at) == 0xFF90 {
        let psot = u32::from_be_bytes(b[at + 6..at + 10].try_into().unwrap());
        let end = if psot == 0 {
            b.len() - 2
        } else {
            at + psot as usize
        };
        let (header, sod) = segments_to(b, at + 12, 0xFF93);
        parts.push(TilePart {
            tile: u16_at(b, at + 4),
            len: (end - at) as u32,
            header,
            body: &b[sod + 2..end],
        });
        at = end;
    }
    assert_eq!(&b[at..], [0xFF, 0xD9], "EOC after the last tile-part");
    (main, parts)
}

/// The parameters after the index of each marker segment of `marker` in
/// `segs`, whose indices run 0, 1, 2 in the order they come, each with a
/// parameter after it.
fn series<'a>(segs: &Segments<'a>, marker: u16, what: &str) -> Vec<&'a [u8]> {
    let found: Vec<&[u8]> = segs.iter().filter(|s| s.0 == marker).map(|s| s.1).collect();
    for (z, s) in found.iter().enumerate() {
        assert!(
            s.len() > 1,
            "{what}: a {marker:04X} segment of an index alone"
        );
        assert_eq!(
            usize::from(s[0]),
            z,
            "{what}: a {marker:04X} segment's index"
        );
    }
    found.into_iter().map(|s| &s[1..]).collect()
}

/// Packet lengths as Table A.36 gives them, seven bits a byte, from
/// `bytes` onto `out`: whether the bytes end inside one.
fn lengths(bytes: &[u8], out: &mut Vec<u64>) -> bool {
    let (mut length, mut open) = (0u64, false);
    for &x in bytes {
        length = length << 7 | u64::from(x & 0x7F);
        open = x & 0x80 != 0;
        if !open {
            out.push(length);
            length = 0;
        }
    }
    open
}

/// Holds the TLM, PLT and PLM marker segments of codestream `b` to what
/// they describe (T.800 A.7.1 to A.7.3), which A.1.3 asks them to describe
/// correctly. TLM's entries, one a tile-part in the codestream's order, are
/// held to each tile-part's tile (its index where ST is 0, which allows one
/// tile-part a tile, in order) and its length from SOT. A tile-part's packet
/// lengths, those of its PLT segments and its Nplm's bytes of PLM's, which
/// agree where both are written, sum to its bytes after SOD; and each SOP
/// marker segment among them, which no packet header or code-block's bytes
/// can imitate (B.10.1, D.4), begins a packet as they place it, numbered
/// as that packet is in its tile (A.8.1). Each series' indices run from 0,
/// and each segment ends with a whole length. Gives, for each tile-part
/// whose packets PLT or PLM lists, the packets listed and the SOP marker
/// segments met.
fn assert_pointers(b: &[u8], what: &str) -> Vec<Option<(usize, usize)>> {
    let (main, parts) = walk(b);
    let tlm = series(&main, 0xFF55, what);
    if !tlm.is_empty() {
        let mut entries = Vec::new();
        for s in &tlm {
            let stlm = s[0];
            assert_eq!(stlm & 0x8F, 0, "{what}: Stlm's reserved bits");
            let (st, sp) = (usize::from(stlm >> 4 & 3), stlm >> 6 & 1);
            assert!(st < 3, "{what}: ST 3");
            let each = st + if sp == 1 { 4 } else { 2 };
            let rest = &s[1..];
            assert!(
                !rest.is_empty() && rest.len() % each == 0,
                "{what}: TLM of {} bytes of entries of {each}",
                rest.len()
            );
            for e in rest.chunks_exact(each) {
                let tile = match st {
                    0 => None,
                    1 => Some(u16::from(e[0])),
                    _ => Some(u16_at(e, 0)),
                };
                let ptlm = if sp == 1 {
                    u32::from_be_bytes(e[st..st + 4].try_into().unwrap())
                } else {
                    u32::from(u16_at(e, st))
                };
                entries.push((tile.unwrap_or(entries.len() as u16), ptlm));
            }
        }
        let want: Vec<(u16, u32)> = parts.iter().map(|p| (p.tile, p.len)).collect();
        assert_eq!(entries, want, "{what}: TLM's tile-parts and lengths");
    }

    // PLM: each tile-part's Nplm and that many bytes of lengths, which may
    // carry on into the next segment.
    let plm = series(&main, 0xFF57, what);
    let mut by_plm: Vec<Vec<u8>> = Vec::new();
    let mut left = 0;
    for s in &plm {
        let mut open = false;
        for &x in *s {
            if left == 0 {
                left = usize::from(x);
                by_plm.push(Vec::new());
                continue;
            }
            by_plm.last_mut().unwrap().push(x);
            open = x & 0x80 != 0;
            left -= 1;
        }
        assert!(!open, "{what}: a PLM segment ends inside a length");
    }
    assert_eq!(left, 0, "{what}: PLM ends inside a tile-part's lengths");
    if !plm.is_empty() {
        assert_eq!(by_plm.len(), parts.len(), "{what}: PLM's tile-parts");
    }

    // Whether a tile's packets may begin with SOP marker segments: its own
    // COD's Scod, in its first tile-part's header, or the main header's.
    let cod = |segs: &Segments| segs.iter().find(|s| s.0 == 0xFF52).map(|s| s.1[0]);
    let main_scod = cod(&main).unwrap_or(0);
    let mut numbered: HashMap<u16, (u8, u64)> = HashMap::new();
    let mut listed = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        let what = format!("{what}, tile-part {i} (tile {})", part.tile);
        let (scod, n) = numbered
            .entry(part.tile)
            .or_insert((cod(&part.header).unwrap_or(main_scod), 0));
        let mut by_plt = Vec::new();
        for s in series(&part.header, 0xFF58, &what) {
            let open = lengths(s, &mut by_plt);
            assert!(!open, "{what}: a PLT segment ends inside a length");
        }
        let plt = (!by_plt.is_empty()).then_some(by_plt);
        let plm = by_plm.get(i).map(|bytes| {
            let mut v = Vec::new();
            assert!(!lengths(bytes, &mut v), "{what}: Nplm ends inside a length");
            v
        });
        if let (Some(plt), Some(plm)) = (&plt, &plm) {
            assert_eq!(plt, plm, "{what}: PLT and PLM");
        }
        let Some(lens) = plt.or(plm) else {
            listed.push(None);
            continue;
        };
        let sum: u64 = lens.iter().sum();
        assert_eq!(sum, part.body.len() as u64, "{what}: packet lengths' sum");
        // Each SOP marker segment, at the start of a packet as the lengths
        // place them, and numbered as it: of packets that start at the same
        // place, all but the last of no bytes, the last.
        let mut starts = HashMap::new();
        let mut at = 0;
        for &l in &lens {
            starts.insert(at, *n % 65_536);
            at += usize::try_from(l).unwrap();
            *n += 1;
        }
        let mut sops = 0;
        if *scod & 2 != 0 {
            for k in 0..part.body.len().saturating_sub(1) {
                if part.body[k..k + 2] != [0xFF, 0x91] {
                    continue;
                }
                let number = starts.get(&k).copied();
                let found = u16_at(part.body, k + 4);
                assert_eq!(&part.body[k + 2..k + 4], [0, 4], "{what}: Lsop at {k}");
                assert_eq!(number, Some(u64::from(found)), "{what}: an SOP at {k}");
                sops += 1;
            }
        }
        listed.push(Some((lens.len(), sops)));
    }
    listed
}

/// Every Part 1 stream, in every form, decodes to its input's samples; the
/// layers of [`Layers::Exact`] each to the input's same layers, as the
/// report says. Spread over threads, each transcodes to one thread's bytes.
/// The TLM and PLT marker segments its output writes, where the input has
/// them, describe the output ([`assert_pointers`]), and [`Layers::Kept`]
/// and [`Layers::Exact`] list the input's packets in each tile-part.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE"]
fn every_part_1_stream_transcodes_exactly() {
    let mut failures = Vec::new();
    for name in STREAMS {
        let data = part1(name);
        let layers = Codestream::parse(&data, Mode::Strict)
            .unwrap()
            .info()
            .layers;
        let full = planes(&data, layers);
        let packets = |listed: &[Option<(usize, usize)>]| -> Vec<Option<usize>> {
            listed.iter().map(|l| l.map(|(n, _)| n)).collect()
        };
        let listed = packets(&assert_pointers(&data, name));
        for form in FORMS {
            let (ht, report) = transcode_report(&data, TranscodeParams::new().layers(form));
            if report.code_blocks_inexact != 0 {
                failures.push(format!("{name}, {form:?}, reported inexact"));
            }
            let listed_out = packets(&assert_pointers(&ht, &format!("{name}, {form:?}")));
            if form != Layers::One && listed_out != listed {
                failures.push(format!("{name}, {form:?}, packets listed"));
            }
            let cs = Codestream::parse(&data, Mode::Strict).unwrap();
            let threaded = Transcoder::new(TranscodeParams::new().layers(form))
                .parallel_in(&ScopedThreads::new(4))
                .transcode(&cs, &data)
                .unwrap();
            if threaded.bytes != ht {
                failures.push(format!("{name}, {form:?}, on threads"));
            }
            let written = if form == Layers::One { 1 } else { layers };
            if !same(&planes(&ht, written), &full) {
                failures.push(format!("{name}, {form:?}"));
            }
            if form == Layers::Exact {
                for l in 1..layers {
                    if !same(&planes(&ht, l), &planes(&data, l)) {
                        failures.push(format!("{name}, {form:?}, {l} layers"));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Each of the committee's transcodings is made again from its Part 1
/// stream at its magnitude bound, dropping the passes it dropped: the two
/// decode alike.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE and PNJ2K_HTJ2K_CONFORMANCE"]
fn the_committees_transcodings_are_made_again() {
    let mut failures = Vec::new();
    for (base, magb) in BSETS {
        let ours = transcode(
            &part1(base),
            TranscodeParams::new()
                .layers(Layers::Kept)
                .magnitude_bound(Some(magb)),
        );
        let theirs = committee(base, magb);
        let layers = Codestream::parse(&theirs, Mode::Strict)
            .unwrap()
            .info()
            .layers;
        if !same(&planes(&ours, layers), &planes(&theirs, layers)) {
            failures.push(format!("{base} at B {magb}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// T.803's JP2 files and the magnitude bounds the committee's JPH files of
/// them were made at (G.5; `testfiles_jph/transcode_*` made them with a
/// transcoder and a box merger that copied each JP2 file's header).
const JPH_FILES: [(usize, &[u8]); 9] = [
    (1, &[11, 12]),
    (2, &[11, 12]),
    (3, &[11, 12]),
    (4, &[11, 12]),
    (5, &[11, 12]),
    (6, &[11, 15]),
    (7, &[11, 15, 19]),
    (8, &[11]),
    (9, &[11, 12]),
];

/// Each of T.803's JP2 files transcodes to a JPH file (T.814 Annex D)
/// whose header says what the JP2 file's does and that decodes to its
/// samples; and at each magnitude bound the committee made a JPH file of
/// it at, to the samples the committee's decodes to, with the same colour
/// specification, palette and channels.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE and PNJ2K_HTJ2K_CONFORMANCE"]
fn the_committees_jph_files_are_made_again() {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into");
    let theirs_dir = std::env::var_os("PNJ2K_HTJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_HTJ2K_CONFORMANCE to a clone of the committee's HTJ2K codestreams");
    let mut failures = Vec::new();
    for (n, bounds) in JPH_FILES {
        let path = dir.join(format!("input/conformance/file{n}.jp2"));
        let jp2 = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let cs = Codestream::parse(&jp2, Mode::Strict).unwrap();
        let input = cs.jp2_header().unwrap().clone();
        let layers = cs.info().layers;
        let ours = transcode(&jp2, TranscodeParams::new().layers(Layers::Kept));
        let ht = Codestream::parse(&ours, Mode::Strict).unwrap();
        assert!(ht.warnings().is_empty(), "file{n}: {:?}", ht.warnings());
        let header = ht.jp2_header().unwrap();
        assert!(header.jph, "file{n}");
        // The colour specification a JP2 reader uses, the first, is kept.
        let mut want = input.clone();
        want.jph = true;
        want.colour.truncate(1);
        assert_eq!(*header, want, "file{n}");
        if !same(&planes(&ours, layers), &planes(&jp2, layers)) {
            failures.push(format!("file{n}"));
        }
        for &b in bounds {
            let ours = transcode(
                &jp2,
                TranscodeParams::new()
                    .layers(Layers::Kept)
                    .magnitude_bound(Some(b)),
            );
            let path = theirs_dir.join(format!("testfiles_jph/file{n}_b{b}.jph"));
            let theirs = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let theirs_cs = Codestream::parse(&theirs, Mode::Strict).unwrap();
            let (a, t) = (
                Codestream::parse(&ours, Mode::Strict).unwrap(),
                theirs_cs.jp2_header().unwrap().clone(),
            );
            let a = a.jp2_header().unwrap();
            let sorted = |h: &pnj2k::jp2::Jp2Header| {
                let mut c = h.channels.clone();
                c.sort_by_key(|d| d.channel);
                c
            };
            assert_eq!(a.colour, t.colour, "file{n} at B {b}");
            assert_eq!(
                (&a.palette, &a.mapping, sorted(a)),
                (&t.palette, &t.mapping, sorted(&t)),
                "file{n} at B {b}"
            );
            let layers = theirs_cs.info().layers;
            if !same(&planes(&ours, layers), &planes(&theirs, layers)) {
                failures.push(format!("file{n} at B {b}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// OpenJPEG 1.x cut its passes short at the ends of layers, so that a
/// decoder of the first layer of `Bretagne2.j2k` reads some code-blocks'
/// last symbols otherwise than a decoder of all three does: `Layers::Exact`
/// gives the first layer as the first decodes, and the full quality. Its
/// second layer ends within a bit-plane in one code-block whose set the
/// third refines, cut so that the two read it otherwise: the report counts
/// that block, and that layer alone differs from the input's.
#[test]
#[ignore = "needs OpenJPEG's test data: set PNJ2K_CONFORMANCE"]
fn layers_cut_short_transcode_as_they_decode() {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into");
    let path = dir.join("input/nonregression/Bretagne2.j2k");
    let data = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (ht, report) = transcode_report(&data, TranscodeParams::new().layers(Layers::Exact));
    assert!(same(&planes(&ht, 1), &planes(&data, 1)), "one layer");
    assert!(!same(&planes(&ht, 2), &planes(&data, 2)), "two layers");
    assert!(same(&planes(&ht, 3), &planes(&data, 3)), "three layers");
    assert_eq!(report.code_blocks_inexact, 1);
    let (_, kept) = transcode_report(&data, TranscodeParams::new().layers(Layers::Kept));
    assert_eq!(kept.code_blocks_inexact, 0, "Kept");
}

/// OpenJPEG's nonregression `123.j2c` is of one component under a COD that
/// names the colour transform, which T.800 G.2 and G.3 give the first
/// three: a lenient decode skips it, and a strict one refuses it. A
/// transcode of it parsed leniently writes none, in every form, so that
/// the output parses and decodes strictly, with no warning, to the samples
/// the input decodes to leniently; parsed strictly, it is refused as a
/// strict decode refuses it.
#[test]
#[ignore = "needs OpenJPEG's test data: set PNJ2K_CONFORMANCE"]
fn a_colour_transform_of_one_component_transcodes_to_none() {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into");
    let path = dir.join("input/nonregression/123.j2c");
    let data = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let skipped = Warning::ColourTransformSkipped { tile: 0 };
    let req = DecodeRequest::new().float_planes(true);
    let lenient = Codestream::parse(&data, Mode::Lenient).unwrap();
    let input = Decoder::new().decode_planes(&lenient, &data, &req).unwrap();
    assert_eq!(input.warnings(), std::slice::from_ref(&skipped));
    let strict = Codestream::parse(&data, Mode::Strict).unwrap();
    let refused = Some(Error::Strict(skipped));
    let decoded = Decoder::new().decode_planes(&strict, &data, &req);
    assert_eq!(decoded.err(), refused);
    for form in [Layers::One, Layers::Kept, Layers::Exact] {
        let mut transcoder = Transcoder::new(TranscodeParams::new().layers(form));
        let refusal = transcoder.transcode(&strict, &data).err();
        assert_eq!(refusal, refused, "{form:?}, parsed strictly");
        let ht = transcoder.transcode(&lenient, &data).unwrap().bytes;
        let cs = Codestream::parse(&ht, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{form:?}: {:?}", cs.warnings());
        assert!(!cs.info().colour_transform, "{form:?}");
        let output = Decoder::new().decode_planes(&cs, &ht, &req).unwrap();
        assert!(output.warnings().is_empty(), "{form:?}");
        assert!(same(&output, &input), "{form:?}");
    }
}

/// A noisy gradient of `w` by `h` pixels of three channels, edged.
fn texture(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = (s >> 24) % 9;
                let edge = if (x / 7 + y / 11 + c) % 3 == 0 { 60 } else { 0 };
                out.push(((x * (3 + c) + y * (5 - c)) % 150 + edge + noise) as u8);
            }
        }
    }
    out
}

/// Codestream `b`, of one tile-part a tile in the tiles' order, with its
/// TLM segments' Ttlm of a byte dropped: ST 0, which T.800 Table A.34
/// allows such a codestream.
fn tlm_of_st_0(b: &[u8]) -> Vec<u8> {
    let (main, sot) = segments_to(b, 2, 0xFF90);
    let mut out = b[..2].to_vec();
    for (marker, body) in main {
        let mut body = body.to_vec();
        if marker == 0xFF55 {
            let (z, stlm) = (body[0], body[1]);
            assert_eq!(stlm >> 4 & 3, 1, "Ttlm of a byte");
            let each = if stlm >> 6 & 1 == 1 { 5 } else { 3 };
            let entries = body[2..].chunks_exact(each).flat_map(|e| e[1..].to_vec());
            body = [z, stlm & !0x30].into_iter().chain(entries).collect();
        }
        out.extend_from_slice(&marker.to_be_bytes());
        if !(0xFF30..=0xFF3F).contains(&marker) {
            out.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
            out.extend_from_slice(&body);
        }
    }
    out.extend_from_slice(&b[sot..]);
    out
}

/// The TLM, PLT and PLM marker segments a transcode writes describe the
/// codestream it writes ([`assert_pointers`]), in every form: of
/// encoder-made inputs in three layers, of nine tiles whose tile-parts
/// split by layer, resolution or component or not at all, whose packet
/// headers lie in their packets, in PPM or in PPT, and whose packets begin
/// with SOP marker segments or not; of one of a tile-part a tile whose TLM
/// leaves Ttlm out (ST 0); of 256 tiles, whose TLM takes Ttlm of two bytes
/// (ST 2); and of a prefix of the first, parsed leniently. Each packet
/// length is its packet's where SOP marker segments begin them, one a
/// packet. Every form lists as many packets in all as the layers it
/// writes hold, and [`Layers::Kept`] and [`Layers::Exact`] as many in
/// each tile-part of a whole input as the input does.
#[test]
fn pointer_marker_segments_describe_the_codestream_written() {
    let encode = |w: u32, h: u32, tiles: u32, tile_parts: TileParts, markers: Markers| {
        let pixels = texture(w, h, w + tiles);
        let image = ImageRef::new(&pixels, w, h, (w * 3) as usize, 3);
        let base = EncodeParams::builder()
            .tiles(Tiles::new(tiles, tiles * 5 / 6).offset(0, 0))
            .layers(&[Layer::Bytes(2000), Layer::Bytes(6000), Layer::Bytes(20_000)])
            .tile_parts(tile_parts)
            .markers(markers);
        let params = if tiles < 16 {
            base.levels(2)
        } else {
            base.precincts(&[(5, 5), (6, 6), (6, 6), (7, 7), (7, 7), (7, 7)])
        };
        Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap()
    };
    let nine = |tile_parts, markers| encode(100, 90, 48, tile_parts, markers);
    let pointers = Markers::TLM | Markers::PLT | Markers::PLM;
    let (sop, eph) = (Markers::SOP, Markers::EPH);
    let first = nine(TileParts::Layers, pointers | sop | eph);
    let one_part = nine(TileParts::One, pointers);
    let cases = [
        (
            "inline headers, SOP, EPH, tile-parts by layer",
            first.clone(),
            true,
        ),
        (
            "PPM, SOP, tile-parts by resolution",
            nine(TileParts::Resolutions, pointers | Markers::PPM | sop),
            true,
        ),
        (
            "PPT, SOP, EPH, tile-parts by component",
            nine(
                TileParts::Components,
                Markers::TLM | Markers::PLT | Markers::PPT | sop | eph,
            ),
            true,
        ),
        (
            "inline headers, a tile-part a tile",
            one_part.clone(),
            false,
        ),
        (
            "PPM, tile-parts by layer",
            nine(
                TileParts::Layers,
                Markers::TLM | Markers::PLM | Markers::PPM,
            ),
            false,
        ),
        (
            "a tile-part a tile, TLM of ST 0",
            tlm_of_st_0(&one_part),
            false,
        ),
        (
            "256 tiles, SOP, tile-parts by layer",
            encode(96, 80, 6, TileParts::Layers, pointers | sop),
            true,
        ),
    ];
    let packets = |listed: &[Option<(usize, usize)>]| -> Vec<Option<usize>> {
        listed.iter().map(|l| l.map(|(n, _)| n)).collect()
    };
    let total = |listed: &[Option<(usize, usize)>]| -> usize {
        listed.iter().flatten().map(|&(n, _)| n).sum()
    };
    // The first whole, and a prefix of it that holds a layer or two.
    let prefix = (
        "inline headers, SOP, EPH, tile-parts by layer, a prefix",
        first[..first.len() * 3 / 4].to_vec(),
        true,
    );
    for (i, (what, input, sop)) in cases.into_iter().chain([prefix]).enumerate() {
        let is_prefix = i == 7;
        let listed = assert_pointers(if is_prefix { &first } else { &input }, what);
        assert!(total(&listed) > 0, "{what}");
        let cs = Codestream::parse(&input, Mode::Lenient).unwrap();
        let cut = cs.warnings().contains(&Warning::Truncated);
        assert_eq!(cut, is_prefix, "{what}");
        for form in FORMS {
            let what = format!("{what}, {form:?}");
            let mut out = Vec::new();
            let report = Transcoder::new(TranscodeParams::new().layers(form))
                .transcode_into(&cs, &input, &mut out)
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            let written = assert_pointers(&out, &what);
            if sop {
                for (n, sops) in written.iter().flatten() {
                    assert_eq!(n, sops, "{what}: packets and SOP marker segments");
                }
            }
            assert_eq!(
                total(&written) * 3,
                total(&listed) * usize::from(report.layers),
                "{what}: packets listed in all"
            );
            if form != Layers::One && !is_prefix {
                assert_eq!(packets(&written), packets(&listed), "{what}");
            }
        }
    }
}
