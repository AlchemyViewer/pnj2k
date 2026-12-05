//! Transcodes of the ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams to
//! HTJ2K, each decoded against its input; the JPEG committee's own
//! transcodings of them (T.803's BSETs), and its JPH files of T.803's JP2
//! files, made again; and OpenJPEG nonregression streams: one whose layers
//! end inside codeword segments cut short, and one of a colour transform a
//! decode skips.
//!
//! `PNJ2K_CONFORMANCE` names the directory `cargo xtask conformance`
//! fetches into, and `PNJ2K_HTJ2K_CONFORMANCE` a clone of
//! <https://gitlab.com/wg1/htj2k-codestreams>, as for `conformance.rs`.

use std::fs;
use std::path::PathBuf;

use pnj2k::decode::{Planes, Samples};
use pnj2k::transcode::{Layers, ScopedThreads, TranscodeParams, TranscodeReport, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Mode, Warning};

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

/// Every Part 1 stream, in every form, decodes to its input's samples; the
/// layers of [`Layers::Exact`] each to the input's same layers, as the
/// report says. Spread over threads, each transcodes to one thread's bytes.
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
        for form in [Layers::One, Layers::Kept, Layers::Exact] {
            let (ht, report) = transcode_report(&data, TranscodeParams::new().layers(form));
            if report.code_blocks_inexact != 0 {
                failures.push(format!("{name}, {form:?}, reported inexact"));
            }
            let cs = Codestream::parse(&data, Mode::Strict).unwrap();
            let threaded = Transcoder::new(TranscodeParams::new().layers(form))
                .on(&ScopedThreads::new(4))
                .transcode(&cs, &data)
                .unwrap();
            if threaded != ht {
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
        let ht = transcoder.transcode(&lenient, &data).unwrap();
        let cs = Codestream::parse(&ht, Mode::Strict).unwrap();
        assert!(cs.warnings().is_empty(), "{form:?}: {:?}", cs.warnings());
        assert!(!cs.info().colour_transform, "{form:?}");
        let output = Decoder::new().decode_planes(&cs, &ht, &req).unwrap();
        assert!(output.warnings().is_empty(), "{form:?}");
        assert!(same(&output, &input), "{form:?}");
    }
}
