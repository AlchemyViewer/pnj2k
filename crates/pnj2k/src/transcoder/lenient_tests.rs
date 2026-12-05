//! Lenient transcodes of damaged codestreams: each succeeds where a lenient
//! decode does, reports what the decode warns of, and decodes as the input
//! does at every resolution and every layer it keeps, conforming where
//! nothing is carried.

use super::tests::{
    Apart, FORMS, OneBlock, encode, in_layers, main_mct, marker_of, on_every, one_block,
    put_together, region_over_a_flat_background, take_apart, texture, tile_cod, transcode,
};
use super::{Layers, Repairs, TranscodeParams, TranscodeReport, Transcoder};
use crate::decode::Samples;
use crate::encode::{BlockStyle, ComponentRef, Components, Layer, Markers, TileParts, Tiles};
use crate::executor::ScopedThreads;
use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, Mode, Warning};

/// Each component's samples, unrounded, of a decode of `data` parsed in
/// `mode` at `reduce` levels discarded and `layers` layers, and what the
/// decode warns of.
fn decode(data: &[u8], mode: Mode, reduce: u8, layers: u16) -> (Vec<Vec<u64>>, Vec<Warning>) {
    let cs = Codestream::parse(data, mode).unwrap();
    let req = DecodeRequest::new()
        .reduce(reduce)
        .layers(layers)
        .float_planes(true);
    let planes = Decoder::new()
        .decode_planes(&cs, data, &req)
        .unwrap_or_else(|e| panic!("a {mode:?} decode at {reduce}, {layers}: {e}"));
    let samples = planes
        .planes()
        .iter()
        .map(|p| match p.samples() {
            Samples::F32(v) => v.iter().map(|x| u64::from(x.to_bits())).collect(),
            Samples::F64(v) => v.iter().map(|x| x.to_bits()).collect(),
            Samples::I32(v) => v.iter().map(|&x| x as u64).collect(),
            Samples::I64(v) => v.iter().map(|&x| x as u64).collect(),
        })
        .collect();
    (samples, planes.warnings().to_vec())
}

/// Transcodes `data`, parsed leniently, in every form, on the caller's
/// thread and spread over three, and checks each: one thread's bytes and
/// report on any; the lenient decode's warnings, of the layers held, in its
/// order, and `repairs`; an output that parses and decodes strictly with no
/// warning, or, where something is carried, leniently with the warnings of
/// what is carried alone; and an output that decodes, at every resolution
/// down to the fewest levels any tile-component has, to the input's lenient
/// decode, at full quality and, for [`Layers::Exact`], at every layer.
/// Gives the warnings.
fn assert_repaired(data: &[u8], what: &str, repairs: Repairs) -> Vec<Warning> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let levels = cs.min_levels();
    let threads = ScopedThreads::new(3);
    let mut warnings = None;
    for form in FORMS {
        let params = TranscodeParams::new().layers(form);
        let mut out = Vec::new();
        let report = Transcoder::new(params)
            .transcode_into(&cs, data, &mut out)
            .unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
        let spread = on_every(data, params, &threads).unwrap();
        assert!(
            spread == (out.clone(), report.clone()),
            "{what}, {form:?}: on threads"
        );
        let held = report.layers_held;
        let (_, decoded) = decode(data, Mode::Lenient, 0, held);
        assert_eq!(report.warnings, decoded, "{what}, {form:?}: the warnings");
        assert_eq!(report.repairs, repairs, "{what}, {form:?}: the repairs");
        let carried = report.repairs.carried();
        let mode = if carried { Mode::Lenient } else { Mode::Strict };
        let ht = Codestream::parse(&out, mode).unwrap_or_else(|e| panic!("{what}, {form:?}: {e}"));
        assert!(
            ht.warnings().is_empty(),
            "{what}, {form:?}: {:?}",
            ht.warnings()
        );
        let written = report.layers;
        let counts: Vec<u16> = if form == Layers::Exact {
            (1..=written).collect()
        } else {
            vec![written]
        };
        for reduce in 0..=levels {
            for &l in &counts {
                let input_layers = if l == written { held } else { l };
                let (want, _) = decode(data, Mode::Lenient, reduce, input_layers);
                let (got, said) = decode(&out, mode, reduce, l);
                assert!(
                    got == want,
                    "{what}, {form:?}: {l} of {written} layers at reduce {reduce} differ"
                );
                if carried {
                    let carried: Vec<Warning> = decoded
                        .iter()
                        .filter(|w| matches!(w, Warning::ColourTransformDepth { .. }))
                        .cloned()
                        .collect();
                    assert_eq!(said, carried, "{what}, {form:?}: what is carried");
                }
            }
        }
        warnings = Some(report.warnings);
    }
    warnings.unwrap()
}

/// The report of a lenient transcode of `data` in `form`.
fn report_of(data: &[u8], form: Layers) -> TranscodeReport {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    Transcoder::new(TranscodeParams::new().layers(form))
        .transcode_into(&cs, data, &mut Vec::new())
        .unwrap()
}

/// A transcode reports what a lenient decode of its input warns of, and
/// what it repaired: nothing for a conforming codestream, parsed either
/// way; a prefix's truncation and bytes after EOC, which the output does
/// not hold; and a colour transform of one component, which a decode skips
/// and the output names as none. A strict transcode reports nothing.
#[test]
fn a_transcode_reports_what_a_lenient_decode_warns_of() {
    let params = EncodeParams::builder()
        .layers(&[Layer::Bytes(400), Layer::Bytes(1200), Layer::All])
        .build()
        .unwrap();
    let clean = encode(params, 64, 48, 3, 1);
    for mode in [Mode::Strict, Mode::Lenient] {
        let cs = Codestream::parse(&clean, mode).unwrap();
        for form in FORMS {
            let report = Transcoder::new(TranscodeParams::new().layers(form))
                .transcode_into(&cs, &clean, &mut Vec::new())
                .unwrap();
            assert_eq!(report.warnings, [], "{mode:?}, {form:?}");
            assert_eq!(report.repairs, Repairs::NONE, "{mode:?}, {form:?}");
        }
    }
    assert_eq!(assert_repaired(&clean, "clean", Repairs::NONE), []);
    // A prefix that holds two of the three layers whole.
    let a = take_apart(&clean);
    let cut = clean.len() - a.parts[0].body.len() / 4;
    let warned = assert_repaired(&clean[..cut], "a prefix", Repairs::NONE);
    assert!(warned.contains(&Warning::Truncated), "{warned:?}");
    assert_eq!(report_of(&clean[..cut], Layers::Kept).layers_held, 2);
    // Bytes after EOC.
    let mut trailing = clean.clone();
    trailing.extend_from_slice(&[0, 1, 2, 3]);
    let warned = assert_repaired(&trailing, "bytes after EOC", Repairs::NONE);
    assert_eq!(
        warned,
        [Warning::TrailingData {
            offset: clean.len()
        }]
    );
    // A colour transform of one component.
    let grey = encode(EncodeParams::new(), 32, 32, 1, 2);
    let mut one = take_apart(&grey);
    main_mct(&mut one, 1);
    let warned = assert_repaired(
        &put_together(&one),
        "one component",
        Repairs::COLOUR_TRANSFORM,
    );
    assert_eq!(warned, [Warning::ColourTransformSkipped { tile: 0 }]);
}

/// The refusal a strict decode and a strict transcode, in every form,
/// alone and on threads, give `data`: each the same, which is given.
fn strict_refusal(data: &[u8], what: &str) -> Error {
    // A strict parse that refuses it leaves nothing to transcode.
    let cs = match Codestream::parse(data, Mode::Strict) {
        Ok(cs) => cs,
        Err(e) => return e,
    };
    let refused = Decoder::new()
        .decode_planes(&cs, data, &DecodeRequest::new())
        .err()
        .unwrap_or_else(|| panic!("{what}: a strict decode succeeds"));
    let threads = ScopedThreads::new(3);
    for form in FORMS {
        let mut transcoder = Transcoder::new(TranscodeParams::new().layers(form));
        let alone = transcoder.transcode(&cs, data).err();
        assert_eq!(alone.as_ref(), Some(&refused), "{what}, {form:?}");
        let spread = transcoder.on(&threads).transcode(&cs, data).err();
        assert_eq!(spread.as_ref(), Some(&refused), "{what}, {form:?}, threads");
    }
    refused
}

/// One code-block of 32 by 32 samples, coded losslessly with no
/// decomposition level in `style`: its codestream taken apart, and the
/// block.
fn lone_block(style: BlockStyle, seed: u32) -> (Apart, OneBlock) {
    let a = lone(style, seed);
    let blk = one_block(&a);
    (a, blk)
}

/// A codestream of one code-block of 32 by 32 samples, coded losslessly
/// with no decomposition level in `style`, taken apart.
fn lone(style: BlockStyle, seed: u32) -> Apart {
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(0)
        .code_blocks(32, 32)
        .block_style(style)
        .build()
        .unwrap();
    take_apart(&encode(params, 32, 32, 1, seed))
}

/// `blk`'s passes and its codeword `codeword` in three layers of a third of
/// each.
fn thirds(a: &Apart, blk: &OneBlock, codeword: &[u8]) -> Vec<u8> {
    let (p, n) = (blk.passes, codeword.len());
    let (p0, p1) = (p / 3, 2 * p / 3);
    let (l0, l1) = (n / 3, 2 * n / 3);
    let layers = [
        (p0, &codeword[..l0]),
        (p1 - p0, &codeword[l0..l1]),
        (p - p1, &codeword[l1..]),
    ];
    in_layers(a, blk, &layers)
}

/// A code-block whose data holds a marker, which ends Part 1's data there
/// (its passes decoded from the 0xFF a decoder supplies past it), in the
/// first of three layers and in the last: a lenient transcode codes it
/// again from what a lenient decode makes of it, to a conforming block
/// that decodes, at every layer, as the input's does. A strict decode and
/// transcode refuse it.
#[test]
fn a_code_block_whose_data_holds_a_marker_is_coded_again() {
    let (a, blk) = lone_block(BlockStyle::NONE, 7);
    let n = blk.codeword.len();
    for at in [n / 6, n - n / 6] {
        let mut codeword = blk.codeword.clone();
        codeword[at] = 0xFF;
        codeword[at + 1] = 0xA0;
        let data = thirds(&a, &blk, &codeword);
        let what = format!("a marker at {at} of {n}");
        let warning = Warning::MarkerInCodeBlock { tile: 0 };
        assert_eq!(strict_refusal(&data, &what), Error::Strict(warning.clone()));
        let warned = assert_repaired(&data, &what, Repairs::CODE_BLOCKS);
        assert_eq!(warned, [warning], "{what}");
    }
}

/// A code-block whose headers give it more passes than its bit-planes
/// allow: four past its last in its last layer, of which a decode decodes
/// none, and passes where its zero bit-planes leave it no bit-plane at
/// all, which a decode leaves as zeros. A lenient transcode ends the block
/// where the decode does, or leaves it out.
#[test]
fn a_code_block_of_too_many_passes_ends_where_a_decode_ends_it() {
    let (a, blk) = lone_block(BlockStyle::NONE, 8);
    let warning = Warning::TooManyPasses { tile: 0 };
    // Four passes more, and bytes for them.
    let mut codeword = blk.codeword.clone();
    codeword.extend_from_slice(&[0x55; 6]);
    let n = codeword.len();
    let layers = [
        (blk.passes / 2, &codeword[..n / 2]),
        (blk.passes - blk.passes / 2 + 4, &codeword[n / 2..]),
    ];
    let past = in_layers(&a, &blk, &layers);
    // No bit-plane: zero bit-planes past the subband's Mb.
    let none = OneBlock {
        zero_planes: 40,
        passes: blk.passes,
        codeword: blk.codeword.clone(),
    };
    let none = thirds(&a, &none, &blk.codeword);
    for (what, data) in [("past the last", past), ("no bit-plane", none)] {
        assert_eq!(strict_refusal(&data, what), Error::Strict(warning.clone()));
        let warned = assert_repaired(&data, what, Repairs::CODE_BLOCKS);
        assert_eq!(warned, std::slice::from_ref(&warning), "{what}");
    }
}

/// A code-block of segmentation symbols, one of which decodes wrong where
/// a byte of its data is damaged: a decode ends the block's passes at the
/// cleanup pass before the symbol, and a lenient transcode ends the block
/// there too, at every layer.
#[test]
fn a_wrong_segmentation_symbol_ends_a_code_block_where_a_decode_ends_it() {
    let (a, blk) = lone_block(BlockStyle::SEGMENTATION, 9);
    let warning = Warning::BadSegmentationSymbol { tile: 0 };
    let n = blk.codeword.len();
    let mut found = 0;
    for at in (n / 4..n - 2).step_by(5) {
        let mut codeword = blk.codeword.clone();
        codeword[at] ^= 0x5A;
        if codeword.windows(2).any(|w| w[0] == 0xFF && w[1] > 0x8F) {
            continue;
        }
        let data = thirds(&a, &blk, &codeword);
        let (_, warned) = decode(&data, Mode::Lenient, 0, 3);
        if warned != [warning.clone()] {
            continue;
        }
        let what = format!("a byte damaged at {at} of {n}");
        assert_eq!(strict_refusal(&data, &what), Error::Strict(warning.clone()));
        assert_repaired(&data, &what, Repairs::CODE_BLOCKS);
        found += 1;
        if found == 3 {
            break;
        }
    }
    assert_eq!(found, 3, "damage that a segmentation symbol finds");
}

/// The codeword segments of the one code-block of a codestream of one
/// layer coded with selective arithmetic coding bypass (T.800 Table D.9):
/// the first ten passes, then each plane's significance and refinement
/// passes raw and its cleanup pass, each with its bytes; and the block's
/// zero bit-planes.
fn bypass_segments(a: &Apart) -> (u32, Vec<(u32, Vec<u8>)>) {
    let body = &a.parts[0].body;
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
    let mut counts = vec![passes.min(10)];
    let mut left = passes.saturating_sub(10);
    let mut raw = true;
    while left > 0 {
        let n = left.min(if raw { 2 } else { 1 });
        counts.push(n);
        left -= n;
        raw = !raw;
    }
    let lens: Vec<usize> = counts
        .iter()
        .map(|&n| read(lblock + n.ilog2()) as usize)
        .collect();
    let mut end = bits[at - 1].1 + 1;
    if body[end - 1] == 0xFF {
        end += 1;
    }
    let mut segments = Vec::new();
    for (&n, &len) in counts.iter().zip(&lens) {
        segments.push((n, body[end..end + len].to_vec()));
        end += len;
    }
    assert_eq!(end, body.len(), "one packet");
    (zero_planes, segments)
}

/// A raw segment of selective arithmetic coding bypass that ends with
/// 0xFF, which T.800 D.6 forbids, decodes as without it, and a lenient
/// decode warns of it: a lenient transcode codes the block again, to one
/// that conforms. The block's codeword segments in a layer each.
#[test]
fn a_raw_segment_ending_with_ff_is_coded_again() {
    let a = lone(BlockStyle::BYPASS, 10);
    let (zero_planes, mut segments) = bypass_segments(&a);
    assert!(segments.len() >= 3, "{} segments", segments.len());
    segments[1].1.push(0xFF);
    let passes = segments.iter().map(|s| s.0).sum();
    let blk = OneBlock {
        zero_planes,
        passes,
        codeword: Vec::new(),
    };
    let layers: Vec<(u32, &[u8])> = segments.iter().map(|(n, b)| (*n, b.as_slice())).collect();
    let data = in_layers(&a, &blk, &layers);
    let warning = Warning::BadTermination { tile: 0 };
    let what = "a raw segment ending with 0xFF";
    assert_eq!(strict_refusal(&data, what), Error::Strict(warning.clone()));
    let warned = assert_repaired(&data, what, Repairs::CODE_BLOCKS);
    assert_eq!(warned, [warning]);
}

/// Under a region-of-interest shift past Mb, which T.800 H.2.2 allows, a
/// code-block's passes can give a coefficient of the background bits from
/// 2^Mb, which no conforming encoder writes (E-2) and H.1 discards: a
/// decode cuts them and warns. A lenient transcode cuts them too before it
/// codes the block again, which gives H.1's coefficients and a conforming
/// block; a strict one refuses the block, as a strict decode does. This is
/// the reviewer's case: a background 5 above mid-grey, its RGN shift raised
/// from 4 by Mb, so that every coefficient decodes 2^Mb times larger,
/// reversibly and under the 9/7. The same image transcodes with no repair
/// with its shift as written, raised to Mb, which leaves no room for such
/// a bit, and raised past Mb by less than takes the background's three bits
/// there.
#[test]
fn background_bits_past_mb_under_a_region_shift_are_cut() {
    let warning = Warning::BackgroundPastMb { tile: 0 };
    for reversible in [true, false] {
        let (bytes, at, shift, mb) = region_over_a_flat_background(reversible);
        // The background's coefficient, 5, has three bits.
        assert!(shift > 3 && shift < mb, "Mb {mb}, shift {shift}");
        for (raised, past) in [
            (shift, false),
            (mb, false),
            (shift + mb - 3, false),
            (shift + mb, true),
        ] {
            let what =
                format!("reversible {reversible}, Mb {mb}, shift {shift} raised to {raised}");
            let mut bytes = bytes.clone();
            bytes[at] = raised;
            if past {
                let refused = strict_refusal(&bytes, &what);
                assert_eq!(refused, Error::Strict(warning.clone()), "{what}");
                let warned = assert_repaired(&bytes, &what, Repairs::CODE_BLOCKS);
                assert_eq!(warned, std::slice::from_ref(&warning), "{what}");
            } else {
                assert_eq!(assert_repaired(&bytes, &what, Repairs::NONE), [], "{what}");
            }
        }
    }
}

/// A colour transform of three components of other bit depths, which
/// T.800 G.2 and G.3 do not allow and a lenient decode applies all the
/// same, has no pixel-free repair: a lenient transcode carries it, the
/// output's COD naming it as the input's does, so that a lenient decode of
/// the output applies it and warns as one of the input does; a strict
/// transcode refuses it, as a strict decode does. In the main header's COD
/// over one tile, and in the second of two tiles' own COD.
#[test]
fn a_colour_transform_over_other_bit_depths_is_carried() {
    let (w, h) = (32u32, 16u32);
    let px = texture(w, h, 3, 4);
    let plane = |c: usize| -> Vec<u8> { px.iter().skip(c).step_by(3).copied().collect() };
    let deep = [
        plane(0),
        plane(1),
        plane(2).iter().map(|v| v >> 2).collect(),
    ];
    let comps = [
        ComponentRef::new(&*deep[0], w, h, w as usize),
        ComponentRef::new(&*deep[1], w, h, w as usize),
        ComponentRef::new(&*deep[2], w, h, w as usize).precision(6, false),
    ];
    let lossless = || EncodeParams::builder().reversible(true).levels(2);
    let encode_depths = |params: EncodeParams| {
        Encoder::new(params)
            .encode_components(&Components::new(w, h, &comps))
            .unwrap()
    };
    let mut one = take_apart(&encode_depths(lossless().build().unwrap()));
    main_mct(&mut one, 1);
    let tiled = lossless().tiles(Tiles::new(16, 16)).build().unwrap();
    let mut second = take_apart(&encode_depths(tiled));
    main_mct(&mut second, 0);
    let cod = tile_cod(&second, 1);
    second.parts[1].header.insert(0, cod);
    let mct = |segs: &[Vec<u8>]| segs.iter().find(|s| marker_of(s) == 0xFF52).map(|s| s[8]);
    for (what, a, tile) in [("the main header's", &one, 0), ("a tile's own", &second, 1)] {
        let bytes = put_together(a);
        let warning = Warning::ColourTransformDepth { tile };
        assert_eq!(strict_refusal(&bytes, what), Error::Strict(warning.clone()));
        let warned = assert_repaired(&bytes, what, Repairs::COLOUR_TRANSFORM_DEPTH);
        assert_eq!(warned, [warning], "{what}");
        for form in FORMS {
            let (ht, report) = transcode(&bytes, TranscodeParams::new().layers(form)).unwrap();
            assert!(report.repairs.carried(), "{what}, {form:?}");
            let out = take_apart(&ht);
            let tiles: Vec<Option<u8>> = out.parts.iter().map(|p| mct(&p.header)).collect();
            let want = if tile == 0 {
                (Some(1), vec![None])
            } else {
                (Some(0), vec![None, Some(1)])
            };
            assert_eq!((mct(&out.main), tiles), want, "{what}, {form:?}");
        }
    }
}

/// A codestream of 96 by 80 samples of three components in two tiles of
/// 48 by 80, three layers, SOP marker segments before each packet and EPH
/// markers after each header, its tile-parts as `parts` says, and its
/// headers packed as `markers` adds.
fn marked(parts: TileParts, markers: Markers) -> Vec<u8> {
    let params = EncodeParams::builder()
        .tiles(Tiles::new(48, 80))
        .levels(2)
        .layers(&[Layer::Bytes(1500), Layer::Bytes(4000), Layer::All])
        .tile_parts(parts)
        .markers(Markers::SOP | Markers::EPH | markers)
        .build()
        .unwrap();
    encode(params, 96, 80, 3, 11)
}

/// Where each SOP marker segment of a tile-part's bytes `body` begins.
fn sops(body: &[u8]) -> Vec<usize> {
    (0..body.len().saturating_sub(5))
        .filter(|&i| body[i..i + 4] == [0xFF, 0x91, 0, 4])
        .collect()
}

/// The header of packet `k` of the tile-part `part` of `a` damaged: its
/// first two bytes 0xFF, a stuffing of bits B.10.1 does not allow.
fn damage_header(a: &mut Apart, part: usize, k: usize) {
    let at = sops(&a.parts[part].body)[k] + 6;
    a.parts[part].body[at] = 0xFF;
    a.parts[part].body[at + 1] = 0xFF;
}

/// A packet header damaged, of a tile of one tile-part, so that a lenient
/// read of the tile ends there: a lenient transcode writes the packets read
/// before it, and the damaged one empty. And of a tile of a tile-part a
/// layer, whose SOP marker segments let the read take up again at the next
/// tile-part: the packets it passes over are written empty, so that those
/// read after them keep their places, as a decode reads them. Each in the
/// first tile, the second following whole.
#[test]
fn damaged_packets_are_written_as_a_lenient_read_recovers_them() {
    let warning = Warning::BadPacketHeader { tile: 0 };
    let mut ended = take_apart(&marked(TileParts::One, Markers::NONE));
    damage_header(&mut ended, 0, 7);
    let mut resumed = take_apart(&marked(TileParts::Layers, Markers::NONE));
    assert_eq!(resumed.parts[0].tile, 0);
    damage_header(&mut resumed, 0, 3);
    // Headers in PPM, which a read takes up again after too: the first
    // tile-part's first header, after its Nppm, damaged.
    let mut ppm = take_apart(&marked(TileParts::Layers, Markers::PPM));
    let seg = ppm
        .main
        .iter_mut()
        .find(|s| marker_of(s) == 0xFF60)
        .unwrap();
    seg[9] = 0xFF;
    seg[10] = 0xFF;
    for (what, a) in [
        ("ended", &ended),
        ("taken up again", &resumed),
        ("taken up again under PPM", &ppm),
    ] {
        let data = put_together(a);
        let (_, warned) = decode(&data, Mode::Lenient, 0, 3);
        assert!(warned.contains(&warning), "{what}: {warned:?}");
        let refused = strict_refusal(&data, what);
        assert!(matches!(refused, Error::Strict(_)), "{what}: {refused}");
        let repairs = repairs_of(&warned);
        assert_eq!(assert_repaired(&data, what, repairs), warned, "{what}");
    }
}

/// The repairs a lenient transcode makes of what a decode warns of, as the
/// tests here damage codestreams.
fn repairs_of(warned: &[Warning]) -> Repairs {
    let mut repairs = Repairs::NONE;
    for w in warned {
        repairs |= match w {
            Warning::BadPacketHeader { .. }
            | Warning::TrailingPacketData { .. }
            | Warning::MissingEph { .. }
            | Warning::PackedHeaderSplit { .. } => Repairs::PACKETS,
            Warning::TooManyPasses { .. }
            | Warning::MarkerInCodeBlock { .. }
            | Warning::BadSegmentationSymbol { .. }
            | Warning::BadTermination { .. }
            | Warning::BackgroundPastMb { .. } => Repairs::CODE_BLOCKS,
            Warning::ColourTransformSkipped { .. } => Repairs::COLOUR_TRANSFORM,
            Warning::ColourTransformDepth { .. } => Repairs::COLOUR_TRANSFORM_DEPTH,
            Warning::Truncated | Warning::TrailingData { .. } => Repairs::NONE,
            w => panic!("no repair of {w:?} is known here"),
        };
    }
    repairs
}

/// An EPH marker the coding style promises missing after a packet header,
/// and bytes that no packet takes after a tile-part's last packet: a
/// lenient read reads past either, and a lenient transcode writes the
/// marker and leaves the bytes out, to a conforming codestream.
#[test]
fn a_missing_eph_and_bytes_no_packet_takes_are_written_out() {
    let mut eph = take_apart(&marked(TileParts::One, Markers::NONE));
    let body = &mut eph.parts[1].body;
    let at = sops(body)[4];
    let gone = (at..body.len() - 1)
        .find(|&i| body[i..i + 2] == [0xFF, 0x92])
        .unwrap();
    body.drain(gone..gone + 2);
    let mut trailing = take_apart(&marked(TileParts::One, Markers::NONE));
    trailing.parts[0]
        .body
        .extend_from_slice(&[0x12, 0x34, 0x56]);
    for (what, a, warning) in [
        ("a missing EPH", &eph, Warning::MissingEph { tile: 1 }),
        (
            "bytes after the last packet",
            &trailing,
            Warning::TrailingPacketData { offset: 0 },
        ),
    ] {
        let data = put_together(a);
        let (_, warned) = decode(&data, Mode::Lenient, 0, 3);
        assert_eq!(warned.len(), 1, "{what}: {warned:?}");
        assert_eq!(
            std::mem::discriminant(&warned[0]),
            std::mem::discriminant(&warning),
            "{what}: {warned:?}"
        );
        assert!(matches!(strict_refusal(&data, what), Error::Strict(_)));
        assert_eq!(assert_repaired(&data, what, Repairs::PACKETS), warned);
    }
}

/// A PPT marker segment, and a PPM one, that ends inside a packet header,
/// the header carried on in the next segment, which T.800 A.7.4 and A.7.5
/// do not allow: a lenient read reads the header across, and a lenient
/// transcode writes the headers again in segments that each end with a
/// whole one.
#[test]
fn packed_headers_split_across_marker_segments_are_written_whole() {
    // Splits the first segment of `marker` in `segs` in two, `cut` bytes
    // into its headers, renumbering those after it: PPT's index is one
    // byte, as is PPM's.
    let split = |segs: &mut Vec<Vec<u8>>, marker: u16, cut: usize| {
        let i = segs.iter().position(|s| marker_of(s) == marker).unwrap();
        let seg = segs[i].clone();
        let body = &seg[5..];
        let index = seg[4];
        let make = |z: u8, bytes: &[u8]| {
            let mut s = vec![seg[0], seg[1]];
            s.extend_from_slice(&(bytes.len() as u16 + 3).to_be_bytes());
            s.push(z);
            s.extend_from_slice(bytes);
            s
        };
        segs[i] = make(index, &body[..cut]);
        segs.insert(i + 1, make(index + 1, &body[cut..]));
        for s in &mut segs[i + 2..] {
            if marker_of(s) == marker {
                s[4] += 1;
            }
        }
    };
    let mut ppt = take_apart(&marked(TileParts::One, Markers::PPT));
    split(&mut ppt.parts[0].header, 0xFF61, 3);
    let mut ppm = take_apart(&marked(TileParts::One, Markers::PPM));
    // Past the first tile-part's Nppm, and three bytes into its headers.
    split(&mut ppm.main, 0xFF60, 4 + 3);
    for (what, a) in [("PPT", &ppt), ("PPM", &ppm)] {
        let data = put_together(a);
        let (_, warned) = decode(&data, Mode::Lenient, 0, 3);
        assert!(
            warned
                .iter()
                .all(|w| matches!(w, Warning::PackedHeaderSplit { .. })),
            "{what}: {warned:?}"
        );
        assert!(!warned.is_empty(), "{what}");
        assert!(matches!(strict_refusal(&data, what), Error::Strict(_)));
        assert_eq!(assert_repaired(&data, what, Repairs::PACKETS), warned);
    }
}
