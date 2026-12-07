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
use crate::encode::{
    BlockStyle, ComponentRef, Components, Layer, Markers, ProgressionChange, TileParts, Tiles,
};
use crate::executor::ScopedThreads;
use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, Mode, Warning};

/// Each component's samples, unrounded, of a decode of `data` parsed in
/// `mode` at `reduce` levels discarded and `layers` layers, and what the
/// decode warns of.
pub(super) fn decode(
    data: &[u8],
    mode: Mode,
    reduce: u8,
    layers: u16,
) -> (Vec<Vec<u64>>, Vec<Warning>) {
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
pub(super) fn assert_repaired(data: &[u8], what: &str, repairs: Repairs) -> Vec<Warning> {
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
                    let background = report.repairs.contains(Repairs::BACKGROUND_BITS);
                    let carried: Vec<Warning> = decoded
                        .iter()
                        .filter(|w| {
                            matches!(
                                w,
                                Warning::ColourTransformDepth { .. }
                                    | Warning::ProgressionSampling { .. }
                                    | Warning::TooManyVolumes { .. }
                            ) || background && matches!(w, Warning::BackgroundPastMb { .. })
                        })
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

/// A code-block of segmentation symbols whose layers end inside its one
/// codeword segment, from a fuzzed codestream's damaged block: the HH block
/// of a 32 by 8 image of one decomposition level and 16 by 4 blocks, every
/// other block empty. In `TWO`, a decode of the first layer reads a wrong
/// segmentation symbol from the 1 bits fed past its byte, which ends it
/// after the first of the three passes the layer takes, where a decode of
/// both layers reads on to the fourth pass. Exact ends the first layer
/// where its decode ends, rather than refining what it did not decode, and
/// each layer decodes as the input's. In
/// `THREE`, a decode of the first layer reads both its passes, but a
/// decode of the first two stops after the first pass: the first layer
/// takes the second's pass, and the block is counted, as one of which a
/// layer is not the input's, the later layers decoding as the input's.
#[test]
fn exact_layers_end_where_a_wrong_segmentation_symbol_ends_their_decode() {
    const TWO: [u8; 93] = [
        0xFF, 0x4F, 0xFF, 0x51, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00,
        0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00,
        0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x01,
        0xFF, 0x52, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x02, 0x00, 0x20, 0x01, 0xFF,
        0x5C, 0x00, 0x07, 0x20, 0x40, 0x40, 0x40, 0x40, 0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x17, 0x00, 0x01, 0xFF, 0x93, 0x00, 0x97, 0x02, 0x0A, 0x00, 0x91, 0x00, 0x97,
        0x44, 0xFF, 0xD9,
    ];
    const THREE: [u8; 96] = [
        0xFF, 0x4F, 0xFF, 0x51, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00,
        0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00,
        0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x01,
        0xFF, 0x52, 0x00, 0x0C, 0x00, 0x00, 0x00, 0x03, 0x00, 0x01, 0x02, 0x00, 0x20, 0x01, 0xFF,
        0x5C, 0x00, 0x07, 0x20, 0x40, 0x40, 0x40, 0x40, 0xFF, 0x90, 0x00, 0x0A, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x1A, 0x00, 0x01, 0xFF, 0x93, 0x00, 0x96, 0x08, 0x23, 0x00, 0x9C, 0x08, 0x5F,
        0x00, 0x98, 0x20, 0xB3, 0xFF, 0xD9,
    ];
    let warning = Warning::BadSegmentationSymbol { tile: 0 };
    assert_eq!(
        decode(&TWO, Mode::Lenient, 0, 1).1,
        std::slice::from_ref(&warning)
    );
    let warned = assert_repaired(&TWO, "two layers", Repairs::CODE_BLOCKS);
    assert_eq!(warned, std::slice::from_ref(&warning));
    assert_eq!(report_of(&TWO, Layers::Exact).code_blocks_inexact, 0);

    assert_eq!(decode(&THREE, Mode::Lenient, 0, 1).1, []);
    assert_eq!(decode(&THREE, Mode::Lenient, 0, 2).1, [warning]);
    let (out, report) = transcode(&THREE, TranscodeParams::new().layers(Layers::Exact)).unwrap();
    assert_eq!(report.code_blocks_inexact, 1);
    for reduce in 0..=1 {
        for (l, input) in [(1, 2), (2, 2), (3, 3)] {
            assert!(
                decode(&out, Mode::Strict, reduce, l).0
                    == decode(&THREE, Mode::Lenient, reduce, input).0,
                "layer {l} at reduce {reduce}"
            );
        }
    }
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

/// Under a region-of-interest shift past Mb, a code-block's first cleanup
/// pass can make the coefficients it reaches significant by a bit at 2^Mb
/// alone, which a decode cuts (T.800 H.1), and its SigProp pass then make
/// their neighbours significant below 2^Mb: the cut leaves those alone,
/// with no significant neighbour, where an HT set's SigProp pass reaches
/// none. A lenient transcode codes them in a cleanup pass at their bit-plane,
/// and the output decodes as the input does. The block here is a lone
/// block's first two passes under zero bit-planes that put its first at
/// 2^Mb; the transcode fuzz target came to it through a damaged codestream.
#[test]
fn a_sigprop_pass_through_background_bits_cut_is_coded_as_a_cleanup_pass() {
    let (mut a, blk) = lone_block(BlockStyle::NONE, 9);
    // The subband's Mb: Sqcd's guard bits and the exponent in SPqcd's first
    // five bits, less one.
    let qcd = a.main.iter().find(|s| marker_of(s) == 0xFF5C).unwrap();
    let mb = u32::from(qcd[4] >> 5) + u32::from(qcd[5] >> 3) - 1;
    let shift = mb + 3;
    a.main.push(segment_of(0xFF5E, &[0, 0, shift as u8]));
    let two = OneBlock {
        zero_planes: shift - 1,
        passes: 2,
        codeword: blk.codeword.clone(),
    };
    let data = in_layers(&a, &two, &[(2, &blk.codeword)]);
    let what = "a SigProp pass through background bits cut";
    // The cut leaves coefficients the SigProp pass made significant.
    let (samples, _) = decode(&data, Mode::Lenient, 0, u16::MAX);
    let (flat, _) = decode(&data, Mode::Lenient, 0, 0);
    assert_ne!(samples, flat, "{what}: nothing left");
    let warning = Warning::BackgroundPastMb { tile: 0 };
    assert_eq!(strict_refusal(&data, what), Error::Strict(warning.clone()));
    let warned = assert_repaired(&data, what, Repairs::CODE_BLOCKS);
    assert_eq!(warned, [warning]);
}

/// Where the cut leaves coefficients of two bit-planes, a SigProp pass's
/// some of whose significant neighbours it took to zero beside those
/// decoded to the plane above, no HT set codes them: a lenient transcode
/// carries the block's bits from 2^Mb, the block coded as it was, which a
/// lenient decode of the output cuts as one of the input does and a strict
/// one refuses; a strict transcode refuses the input, as a strict decode
/// does. Lone blocks' first passes under zero bit-planes that put the first
/// at 2^Mb, ending with a SigProp pass two or three planes below it: of
/// those, the ones whose cut leaves such a coefficient.
#[test]
fn background_bits_a_cut_block_cannot_code_are_carried() {
    let warning = Warning::BackgroundPastMb { tile: 0 };
    let mut carried = 0;
    for seed in 0..12 {
        let (mut a, blk) = lone_block(BlockStyle::NONE, seed);
        let qcd = a.main.iter().find(|s| marker_of(s) == 0xFF5C).unwrap();
        let mb = u32::from(qcd[4] >> 5) + u32::from(qcd[5] >> 3) - 1;
        let shift = mb + 3;
        a.main.push(segment_of(0xFF5E, &[0, 0, shift as u8]));
        for passes in [5, 8] {
            let first = OneBlock {
                zero_planes: shift - 1,
                passes,
                codeword: blk.codeword.clone(),
            };
            let data = in_layers(&a, &first, &[(passes, &blk.codeword)]);
            if !report_of(&data, Layers::One)
                .repairs
                .contains(Repairs::BACKGROUND_BITS)
            {
                continue;
            }
            carried += 1;
            let what = format!("seed {seed}, {passes} passes");
            assert_eq!(strict_refusal(&data, &what), Error::Strict(warning.clone()));
            let warned = assert_repaired(&data, &what, Repairs::BACKGROUND_BITS);
            assert_eq!(warned, std::slice::from_ref(&warning), "{what}");
        }
    }
    assert!(
        carried > 0,
        "no block whose cut leaves what no HT set codes"
    );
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

/// The repairs a lenient transcode makes of what a decode warns of, as the
/// tests here damage codestreams: the parse's warnings of the codestream's
/// headers have them made again, and a missing tile written.
pub(super) fn expected(warned: &[Warning]) -> Repairs {
    let mut repairs = Repairs::NONE;
    for w in warned {
        repairs |= match w {
            Warning::MissingTile { .. } | Warning::NoTileParts => {
                Repairs::HEADERS | Repairs::MISSING_TILES
            }
            Warning::UnknownMarker { .. }
            | Warning::MisplacedMarker { .. }
            | Warning::DuplicateSegment { .. }
            | Warning::BadSegmentLength { .. }
            | Warning::InvalidSegment { .. }
            | Warning::SegmentOverrun { .. }
            | Warning::LengthMismatch { .. }
            | Warning::TilePartOrder { .. }
            | Warning::BadTileIndex { .. }
            | Warning::ProfileRestriction { .. } => Repairs::HEADERS,
            Warning::ProgressionSampling { .. } => Repairs::HEADERS | Repairs::PROGRESSION_SAMPLING,
            w => repairs_of(std::slice::from_ref(w)),
        };
    }
    repairs
}

/// A marker segment of `marker` and `body`.
fn segment_of(marker: u16, body: &[u8]) -> Vec<u8> {
    let mut s = marker.to_be_bytes().to_vec();
    s.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    s.extend_from_slice(body);
    s
}

/// A codestream of 64 by 48 samples of three components in four tiles of
/// 32 by 24, two decomposition levels and three layers, a tile-part a
/// layer, with TLM: the damaged headers below are made of it.
fn four_tiles() -> Apart {
    let params = EncodeParams::builder()
        .tiles(Tiles::new(32, 24))
        .levels(2)
        .layers(&[Layer::Bytes(600), Layer::Bytes(1800), Layer::All])
        .tile_parts(TileParts::Layers)
        .markers(Markers::TLM | Markers::PLT)
        .build()
        .unwrap();
    take_apart(&encode(params, 64, 48, 3, 41))
}

/// Puts `a` together and checks that a lenient decode warns of a warning
/// of the kind of `kind`, then that a strict decode or parse refuses it and
/// that a lenient transcode of it repairs it ([`assert_repaired`]), its
/// headers made again.
fn assert_headers_repaired(a: &Apart, what: &str, kind: &Warning) -> Vec<u8> {
    let data = put_together(a);
    assert_bytes_repaired(&data, what, kind);
    data
}

/// [`assert_headers_repaired`] of a codestream's bytes.
fn assert_bytes_repaired(data: &[u8], what: &str, kind: &Warning) {
    let (_, warned) = decode(data, Mode::Lenient, 0, u16::MAX);
    let of_kind = |w: &Warning| std::mem::discriminant(w) == std::mem::discriminant(kind);
    assert!(warned.iter().any(of_kind), "{what}: {warned:?}");
    assert!(
        matches!(strict_refusal(data, what), Error::Strict(_)),
        "{what}"
    );
    let repairs = expected(&warned);
    assert!(repairs.contains(Repairs::HEADERS), "{what}");
    assert_eq!(assert_repaired(data, what, repairs), warned, "{what}");
}

/// Damage to marker segments that a lenient parse works around, each made
/// to a codestream of four tiles: a lenient transcode writes the headers
/// again from what the parse took, to a conforming codestream that decodes
/// as the input does at every resolution and layer.
#[test]
fn marker_segments_a_parse_works_around_are_written_again() {
    let base = four_tiles();
    let cod = |a: &Apart| a.main.iter().position(|s| marker_of(s) == 0xFF52).unwrap();
    let mut cases: Vec<(&str, Apart, Warning)> = Vec::new();
    // A second COD in the main header, which takes precedence: the first
    // made of four levels, which the second overrides.
    let mut a = take_apart(&put_together(&base));
    let mut first = a.main[cod(&a)].clone();
    first[9] = 4;
    a.main.insert(cod(&a), first);
    cases.push((
        "a second COD",
        a,
        Warning::DuplicateSegment { code: 0, offset: 0 },
    ));
    // A QCD in a tile's second tile-part, which A.6.4 does not allow there.
    let mut a = take_apart(&put_together(&base));
    let qcd = a
        .main
        .iter()
        .find(|s| marker_of(s) == 0xFF5C)
        .unwrap()
        .clone();
    let second = (0..a.parts.len())
        .filter(|&i| a.parts[i].tile == 0)
        .nth(1)
        .unwrap();
    let mut misplaced = qcd.clone();
    misplaced[4] ^= 0x40;
    a.parts[second].header.insert(0, misplaced);
    cases.push((
        "a QCD out of place",
        a,
        Warning::MisplacedMarker { code: 0, offset: 0 },
    ));
    // Marker segments Part 1 does not define, in the main header and in a
    // tile-part header, skipped by their lengths.
    let mut a = take_apart(&put_together(&base));
    a.main.insert(2, segment_of(0xFF7A, &[1, 2, 3, 4]));
    a.parts[1].header.insert(0, segment_of(0xFF7B, &[9; 5]));
    cases.push((
        "unknown segments",
        a,
        Warning::UnknownMarker {
            code: 0,
            offset: 0,
            defined_by: None,
        },
    ));
    // A bit A.1.3 marks "x" set in COD's code-block width byte, and a
    // comment of a registration Table A.44 reserves.
    let mut a = take_apart(&put_together(&base));
    let at = cod(&a);
    a.main[at][10] |= 0x40;
    a.main.push(segment_of(0xFF64, &[0, 7, b'h', b'i']));
    cases.push((
        "reserved bits and values",
        a,
        Warning::InvalidSegment { code: 0, offset: 0 },
    ));
    // Rsiz of a reserved bit.
    let mut a = take_apart(&put_together(&base));
    a.main[1][4] |= 0x10;
    cases.push((
        "a reserved Rsiz",
        a,
        Warning::InvalidSegment { code: 0, offset: 0 },
    ));
    // TLM giving a tile-part another length.
    let mut a = take_apart(&put_together(&base));
    let tlm = a.main.iter_mut().find(|s| marker_of(s) == 0xFF55).unwrap();
    let last = tlm.len() - 1;
    tlm[last] ^= 1;
    cases.push((
        "a wrong TLM",
        a,
        Warning::InvalidSegment { code: 0, offset: 0 },
    ));
    // Comments' lengths below the least: one of a registration alone,
    // and one short of that.
    let mut a = take_apart(&put_together(&base));
    a.main.push(vec![0xFF, 0x64, 0, 4, 0, 1]);
    a.main.push(vec![0xFF, 0x64, 0, 3, 0]);
    cases.push((
        "a short COM",
        a,
        Warning::BadSegmentLength { code: 0, offset: 0 },
    ));
    // Packet headers in PPT, which the output holds too, so that Ccap15
    // says it is not homogeneous (T.814 A.3.5), and an unknown segment.
    let mut a = take_apart(&marked(TileParts::Layers, Markers::PPT));
    a.main.insert(2, segment_of(0xFF7A, &[1, 2, 3, 4]));
    cases.push((
        "PPT",
        a,
        Warning::UnknownMarker {
            code: 0,
            offset: 0,
            defined_by: None,
        },
    ));
    for (what, a, kind) in &cases {
        let data = assert_headers_repaired(a, what, kind);
        if *what == "reserved bits and values" {
            for form in FORMS {
                let (ht, _) = transcode(&data, TranscodeParams::new().layers(form)).unwrap();
                let out = take_apart(&ht);
                let cod = out.main.iter().find(|s| marker_of(s) == 0xFF52).unwrap();
                assert_eq!(cod[10] & 0xF0, 0, "{form:?}");
                let com = out.main.iter().find(|s| marker_of(s) == 0xFF64).unwrap();
                assert_eq!(com[4..], [0, 0, b'h', b'i'], "{form:?}");
            }
        }
    }
}

/// Tile-parts a lenient parse reads otherwise than as they come: a tile's
/// shuffled whole, their indices kept, which a decode reads in the order
/// of their indices; a tile-part whose length does not end on a marker,
/// which a decode ends at the next; one naming a tile the image lacks,
/// skipped; a tile's first POC in its second tile-part's header, read all
/// the same; and a tile of more tile-parts than Table A.5 numbers. A
/// lenient transcode writes each tile's tile-parts in the order a decode
/// reads them, numbered and of lengths as they are written.
#[test]
fn tile_parts_out_of_place_are_written_in_the_order_a_decode_reads_them() {
    let base = four_tiles();
    let mut cases: Vec<(&str, Apart, Warning)> = Vec::new();
    // Tile 1's first two tile-parts swapped, their indices kept.
    let mut shuffled = take_apart(&put_together(&base));
    let ones: Vec<usize> = (0..shuffled.parts.len())
        .filter(|&i| shuffled.parts[i].tile == 1)
        .collect();
    shuffled.parts.swap(ones[0], ones[1]);
    let mut data = put_together(&shuffled);
    // put_together numbers them as they come: give each its own back.
    let sots: Vec<usize> = (0..data.len() - 3)
        .filter(|&i| data[i..i + 4] == [0xFF, 0x90, 0, 10])
        .collect();
    let of_one: Vec<usize> = sots
        .iter()
        .copied()
        .filter(|&s| data[s + 4..s + 6] == [0, 1])
        .collect();
    data[of_one[0] + 10] = 1;
    data[of_one[1] + 10] = 0;
    assert_bytes_repaired(&data, "shuffled", &Warning::TilePartOrder { offset: 0 });
    // A POC in tile 2's second tile-part's header only.
    let mut poc = take_apart(&put_together(&base));
    let second = (0..poc.parts.len())
        .filter(|&i| poc.parts[i].tile == 2)
        .nth(1)
        .unwrap();
    // RSpoc 0, CSpoc 0, LYEpoc 3, REpoc 3, CEpoc 3, LRCP: the order the
    // packets come in.
    poc.parts[second]
        .header
        .push(segment_of(0xFF5F, &[0, 0, 0, 3, 3, 3, 0]));
    cases.push((
        "a POC out of place",
        poc,
        Warning::MisplacedMarker { code: 0, offset: 0 },
    ));
    for (what, a, kind) in &cases {
        assert_headers_repaired(a, what, kind);
    }

    // A tile-part's length that ends on no marker, and one that names a
    // tile the image lacks: put together by hand.
    let mut bytes = put_together(&base);
    let sots: Vec<usize> = (0..bytes.len() - 3)
        .filter(|&i| bytes[i..i + 4] == [0xFF, 0x90, 0, 10])
        .collect();
    let psot = sots[2] + 6;
    let len = u32::from_be_bytes(bytes[psot..psot + 4].try_into().unwrap());
    bytes[psot..psot + 4].copy_from_slice(&(len - 3).to_be_bytes());
    bytes[sots[5] + 5] = 9;
    for (what, kind) in [
        ("a wrong length", Warning::LengthMismatch { offset: 0 }),
        (
            "a tile the image lacks",
            Warning::BadTileIndex { offset: 0 },
        ),
    ] {
        let (_, warned) = decode(&bytes, Mode::Lenient, 0, u16::MAX);
        let of_kind = |w: &Warning| std::mem::discriminant(w) == std::mem::discriminant(&kind);
        assert!(warned.iter().any(of_kind), "{what}: {warned:?}");
    }
    let (_, warned) = decode(&bytes, Mode::Lenient, 0, u16::MAX);
    assert!(matches!(
        strict_refusal(&bytes, "lengths"),
        Error::Strict(_)
    ));
    assert_repaired(&bytes, "a wrong length and tile", expected(&warned));

    // A tile of 300 tile-parts, most of them empty.
    let mut many = take_apart(&put_together(&base));
    let at = many.parts.iter().position(|p| p.tile == 3).unwrap();
    let empty = super::tests::PartBytes {
        tile: 3,
        header: Vec::new(),
        body: Vec::new(),
    };
    for _ in 0..300 {
        many.parts.insert(at + 1, empty.clone());
    }
    let data = put_together(&many);
    let (_, warned) = decode(&data, Mode::Lenient, 0, u16::MAX);
    assert!(
        warned
            .iter()
            .any(|w| matches!(w, Warning::TilePartOrder { .. })),
        "{warned:?}"
    );
    assert_repaired(&data, "300 tile-parts", expected(&warned));
}

/// A tile the codestream holds no tile-part of, which a decode gives as
/// the middle of each component's range, and a codestream of no tile-part
/// at all: a lenient transcode writes each missing tile as a tile-part of
/// no packets, which decodes alike.
#[test]
fn a_missing_tile_is_written_as_one_of_no_packets() {
    let base = four_tiles();
    let mut a = take_apart(&put_together(&base));
    a.parts.retain(|p| p.tile != 2);
    assert_headers_repaired(&a, "tile 2 missing", &Warning::MissingTile { tile: 2 });
    let none = Apart {
        main: base.main.clone(),
        parts: Vec::new(),
    };
    let data = put_together(&none);
    let (_, warned) = decode(&data, Mode::Lenient, 0, u16::MAX);
    assert!(warned.contains(&Warning::NoTileParts), "{warned:?}");
    assert_repaired(&data, "no tile-part", expected(&warned));
}

/// A codestream that breaks a restriction of the profile its Rsiz declares,
/// here Profile 1's code-blocks of at most 64 by 64 samples: its output's
/// CPF, which names the profile of the codestream it is the transcoding of,
/// names none (Rsiz 0's), and its Rsiz none either.
#[test]
fn a_codestream_that_breaks_its_profile_names_none() {
    let params = EncodeParams::builder()
        .code_blocks(128, 32)
        .layers(&[Layer::Bytes(800), Layer::All])
        .build()
        .unwrap();
    let mut a = take_apart(&encode(params, 64, 64, 1, 43));
    a.main[1][5] = 2;
    let data = put_together(&a);
    assert_headers_repaired(
        &a,
        "Profile 1",
        &Warning::ProfileRestriction {
            profile: 1,
            restriction: "",
        },
    );
    for form in [Layers::Kept, Layers::Exact] {
        let (ht, _) = transcode(&data, TranscodeParams::new().layers(form)).unwrap();
        let out = take_apart(&ht);
        let cpf = out.main.iter().find(|s| marker_of(s) == 0xFF59).unwrap();
        // Lcpf 4 and Pcpf 1: CPFnum + 1.
        assert_eq!(cpf[2..], [0, 4, 0, 1], "{form:?}");
    }
}

/// An input with a CAP marker segment of Part 15's capabilities whose
/// code-blocks are all Part 1's (bit 15 of Ccap15 alone: HTDECLARED, which
/// allows them), which a decode reads with no warning: the output's CAP
/// takes its place.
#[test]
fn an_input_cap_is_replaced_by_the_outputs_own() {
    let mut a = take_apart(&encode(EncodeParams::new(), 32, 32, 1, 44));
    // Rsiz bit 14; CAP after SIZ: Pcap of Part 15, Ccap15 bit 15.
    a.main[1][4] |= 0x40;
    a.main.insert(2, segment_of(0xFF50, &[0, 2, 0, 0, 0x80, 0]));
    let data = put_together(&a);
    let (_, warned) = decode(&data, Mode::Lenient, 0, u16::MAX);
    assert_eq!(warned, [], "a lenient decode");
    assert_eq!(assert_repaired(&data, "an input CAP", Repairs::NONE), []);
    for form in FORMS {
        let (ht, _) = transcode(&data, TranscodeParams::new().layers(form)).unwrap();
        let out = take_apart(&ht);
        let caps = out.main.iter().filter(|s| marker_of(s) == 0xFF50).count();
        assert_eq!(caps, 1, "{form:?}");
    }
}

/// `file` without the box of type `kind` in its header box, whose length
/// is mended.
fn without_header_box(file: &[u8], kind: &[u8; 4]) -> Vec<u8> {
    let jp2h = file.windows(4).position(|w| w == b"jp2h").unwrap() - 4;
    let len = u32::from_be_bytes(file[jp2h..jp2h + 4].try_into().unwrap()) as usize;
    let mut at = jp2h + 8;
    while at < jp2h + len {
        let n = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        if &file[at + 4..at + 8] == kind {
            let mut out = file[..at].to_vec();
            out.extend_from_slice(&file[at + n..]);
            out[jp2h..jp2h + 4].copy_from_slice(&((len - n) as u32).to_be_bytes());
            return out;
        }
        at += n;
    }
    panic!("no {kind:?} box");
}

/// A JP2 file whose header box the JP2 file writer will not write again
/// as it stands, which a lenient parse reads past: a channel definition of
/// a channel the image lacks, which a decode ignores, and a palette without
/// a component mapping, which a decode ignores with it. A lenient transcode
/// writes the boxes a decode uses, to a conforming JPH file whose
/// codestream decodes as the input's does, and whose pixels are the input's
/// where nothing a JPH file cannot say was left out.
#[test]
fn a_jp2_header_the_writer_refuses_is_written_without_what_it_refuses() {
    use crate::jp2::{ChannelDefinition, ComponentMapping, Jp2, Palette};

    // Colours in another order than the components', which a channel
    // definition box is written for.
    let defs = [
        ChannelDefinition::new(0, ChannelDefinition::COLOUR, 3),
        ChannelDefinition::new(1, ChannelDefinition::COLOUR, 2),
        ChannelDefinition::new(2, ChannelDefinition::COLOUR, 1),
    ];
    let params = EncodeParams::builder()
        .layers(&[Layer::Bytes(900), Layer::All])
        .jp2(Jp2::new().channels(&defs))
        .build()
        .unwrap();
    let mut channel = encode(params, 48, 32, 3, 45);
    let cdef = channel.windows(4).position(|w| w == b"cdef").unwrap() + 4;
    // N, then the first definition's channel.
    channel[cdef + 2..cdef + 4].copy_from_slice(&9u16.to_be_bytes());
    let idx: Vec<u8> = (0..32 * 24).map(|i| (i * 5 % 8) as u8).collect();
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
    .encode_components(&Components::new(
        32,
        24,
        &[ComponentRef::new(&*idx, 32, 24, 32).precision(3, false)],
    ))
    .unwrap();
    let no_mapping = without_header_box(&indexed, b"cmap");
    // The palette left without its mapping leaves sRGB over one channel,
    // which a JPH file has no way to say: its colour specification is left
    // out too.
    for (what, file, repairs) in [
        ("a channel the image lacks", channel, Repairs::BOXES),
        (
            "no mapping",
            no_mapping,
            Repairs::BOXES | Repairs::BOXES_LEFT_OUT,
        ),
    ] {
        let cs = Codestream::parse(&file, Mode::Lenient).unwrap();
        assert!(
            cs.warnings().iter().any(super::is_box),
            "{what}: {:?}",
            cs.warnings()
        );
        assert!(
            matches!(strict_refusal(&file, what), Error::Strict(_)),
            "{what}"
        );
        assert_repaired(&file, what, repairs);
        // A decode into pixels, which reads the boxes, gives what one of
        // the input does, where nothing was left out.
        let pixels = |bytes: &[u8], mode| {
            let cs = Codestream::parse(bytes, mode).unwrap();
            let image = Decoder::new()
                .decode(&cs, bytes, &DecodeRequest::new())
                .unwrap();
            image.pixels().clone()
        };
        let want = pixels(&file, Mode::Lenient);
        for form in FORMS {
            let (jph, _) = transcode(&file, TranscodeParams::new().layers(form)).unwrap();
            let out = Codestream::parse(&jph, Mode::Strict).unwrap();
            assert!(out.jp2_header().unwrap().jph, "{what}, {form:?}");
            if !repairs.carried() {
                assert!(
                    pixels(&jph, Mode::Strict) == want,
                    "{what}, {form:?}: pixels"
                );
            }
        }
    }
}

/// A tile whose packets follow RPCL over a component sampled three apart,
/// which T.800 B.12.1.3 does not allow and a decode reads in the order its
/// loops give all the same: a lenient transcode writes the packets in CPRL
/// order, which B.12.1.5 allows over any sampling, under a POC of that one
/// volume, to an output that conforms and decodes alike. (The encoder refuses RPCL there, so the input is CPRL's of
/// one resolution and one precinct a component, whose packets RPCL's loops
/// give in the same order, its COD naming RPCL.)
#[test]
fn a_progression_over_other_sampling_is_written_in_cprl() {
    let (w, h) = (48u32, 36u32);
    let px = texture(w, h, 3, 46);
    let plane = |c: usize, step: u32| -> Vec<u8> {
        let (pw, ph) = (w.div_ceil(step), h.div_ceil(step));
        (0..ph)
            .flat_map(|y| (0..pw).map(move |x| (x, y)))
            .map(|(x, y)| px[3 * (y * step * w + x * step) as usize + c])
            .collect()
    };
    let planes_of = [plane(0, 1), plane(1, 3), plane(2, 1)];
    let comps = [
        ComponentRef::new(&*planes_of[0], w, h, w as usize),
        ComponentRef::new(&*planes_of[1], w / 3, h / 3, (w / 3) as usize).subsampling(3, 3),
        ComponentRef::new(&*planes_of[2], w, h, w as usize),
    ];
    let renamed = |levels: u8| {
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(levels)
            .progression(crate::Progression::Cprl)
            .layers(&[Layer::Bytes(500), Layer::All])
            .build()
            .unwrap();
        let mut data = Encoder::new(params)
            .encode_components(&Components::new(w, h, &comps))
            .unwrap();
        let cod = data.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
        assert_eq!(data[cod + 5], 4, "CPRL");
        data[cod + 5] = 2;
        data
    };
    let data = renamed(0);
    let (_, warned) = decode(&data, Mode::Lenient, 0, u16::MAX);
    assert_eq!(warned, [Warning::ProgressionSampling { tile: 0 }]);
    let refused = strict_refusal(&data, "RPCL");
    assert_eq!(refused, Error::Strict(warned[0].clone()));
    let repairs = Repairs::PROGRESSION_SAMPLING | Repairs::HEADERS;
    let got = assert_repaired(&data, "RPCL", repairs);
    assert_eq!(got, warned);
    // Of two levels, whose CPRL packets RPCL's loops read in another order:
    // what the read takes of them, whatever it is, the output gives in
    // CPRL's order, which its decode reads alike.
    let data = renamed(2);
    let (_, warned) = decode(&data, Mode::Lenient, 0, u16::MAX);
    assert!(
        warned.contains(&Warning::ProgressionSampling { tile: 0 }),
        "{warned:?}"
    );
    assert_repaired(&data, "RPCL of two levels", expected(&warned));
}

/// Progression changes whose volumes pass the codestream's limits, of which
/// a decode walks the first the limits allow and warns: a lenient transcode
/// makes the headers again with those volumes alone, and the packets the
/// read took, so that a decode of the output under the same limits reads
/// them alike with no warning, and so does one under the default limits,
/// strictly: the output conforms.
#[test]
fn progression_changes_past_the_limits_are_cut_to_those_walked() {
    let params = EncodeParams::builder()
        .levels(2)
        .layers(&[Layer::Bytes(600), Layer::Bytes(1500), Layer::All])
        .progression_changes(&[
            ProgressionChange::new(crate::Progression::Lrcp, 0..1, 0..3, 3),
            ProgressionChange::new(crate::Progression::Rlcp, 1..2, 0..3, 3),
            ProgressionChange::new(crate::Progression::Cprl, 2..3, 0..3, 3),
        ])
        .build()
        .unwrap();
    let data = encode(params, 64, 48, 3, 47);
    let limits = crate::Limits::default().max_progression_volumes(2);
    let parse = |bytes: &[u8]| Codestream::parse_with_limits(bytes, Mode::Lenient, limits);
    let samples = |cs: &Codestream, bytes: &[u8]| {
        let req = DecodeRequest::new().float_planes(true);
        let planes = Decoder::new().decode_planes(cs, bytes, &req).unwrap();
        let warnings = planes.warnings().to_vec();
        let values: Vec<Vec<u32>> = planes
            .planes()
            .iter()
            .map(|p| match p.samples() {
                Samples::F32(v) => v.iter().map(|x| x.to_bits()).collect(),
                _ => Vec::new(),
            })
            .collect();
        (values, warnings)
    };
    let cs = parse(&data).unwrap();
    let (want, warned) = samples(&cs, &data);
    let past = Warning::TooManyVolumes { tile: 0 };
    assert_eq!(warned, std::slice::from_ref(&past));
    for form in FORMS {
        let mut ht = Vec::new();
        let report = Transcoder::new(TranscodeParams::new().layers(form))
            .transcode_into(&cs, &data, &mut ht)
            .unwrap();
        assert_eq!(report.warnings, warned, "{form:?}");
        let repairs = Repairs::PROGRESSION_VOLUMES | Repairs::HEADERS;
        assert_eq!(report.repairs, repairs, "{form:?}");
        assert!(!report.repairs.carried(), "{form:?}");
        let out = parse(&ht).unwrap();
        let (got, said) = samples(&out, &ht);
        assert!(got == want, "{form:?}");
        assert_eq!(said, [], "{form:?}");
        let strict = Codestream::parse(&ht, Mode::Strict).unwrap();
        let req = DecodeRequest::new().float_planes(true);
        let decoded = Decoder::new().decode_planes(&strict, &ht, &req).unwrap();
        assert_eq!(decoded.warnings(), [], "{form:?}");
        let (strict, _) = samples(&strict, &ht);
        assert!(strict == want, "{form:?}");
    }
}

/// An input that is HTJ2K already, a codestream of HT code-blocks or a
/// JPH file, passes through as it is: a lenient transcode gives its bytes,
/// the report saying so and giving a lenient decode's warnings, also of an
/// HT code-block damaged, which a strict transcode of the input parsed
/// strictly refuses, as a strict decode does, while it passes a clean one
/// through.
#[test]
fn htj2k_input_passes_through() {
    use crate::jp2::Jp2;
    // Reversible, so that each code-block is its last HT set and ends in
    // its cleanup pass, whose damage a decode finds: an irreversible one's
    // may end in refinement passes, raw bits that decode as any.
    let ht = |jp2: bool| {
        let mut b = EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .reversible(true)
            .layers(&[Layer::Bytes(500), Layer::All]);
        if jp2 {
            b = b.jp2(Jp2::new());
        }
        encode(b.build().unwrap(), 48, 32, 3, 48)
    };
    let clean = ht(false);
    let jph = ht(true);
    // The last bytes of the codestream, an HT code-block's, damaged.
    let mut damaged = clean.clone();
    let n = damaged.len();
    for b in &mut damaged[n - 12..n - 4] {
        *b ^= 0x5A;
    }
    for (what, data) in [("HTJ2K", &clean), ("JPH", &jph), ("damaged", &damaged)] {
        let (_, warned) = decode(data, Mode::Lenient, 0, u16::MAX);
        for form in FORMS {
            let (out, report) = transcode(data, TranscodeParams::new().layers(form)).unwrap();
            assert!(out == *data, "{what}, {form:?}");
            assert_eq!(report.repairs, Repairs::PASSED_THROUGH, "{what}, {form:?}");
            assert!(report.repairs.carried(), "{what}, {form:?}");
            assert_eq!(report.warnings, warned, "{what}, {form:?}");
        }
        let strict = Codestream::parse(data, Mode::Strict).unwrap();
        let decoded = Decoder::new().decode_planes(&strict, data, &DecodeRequest::new());
        let transcoded = Transcoder::new(TranscodeParams::new()).transcode(&strict, data);
        match decoded {
            Ok(_) => assert!(transcoded.unwrap() == *data, "{what}"),
            Err(e) => assert_eq!(transcoded.err(), Some(e), "{what}"),
        }
        if what == "damaged" {
            assert!(!warned.is_empty(), "{what}");
        }
    }
}

/// A prefix that holds no layer whole, as one that has not yet reached
/// every tile, is refused in either mode (Rye: a cache waits for more of
/// it), though a lenient decode decodes it as far as it goes: here one that
/// ends inside the third of four tiles' tile-parts.
#[test]
fn a_prefix_that_holds_no_layer_whole_is_refused() {
    let base = put_together(&four_tiles());
    let a = four_tiles();
    let sots: Vec<usize> = (0..base.len() - 3)
        .filter(|&i| base[i..i + 4] == [0xFF, 0x90, 0, 10])
        .collect();
    let third = (0..a.parts.len()).find(|&i| a.parts[i].tile == 2).unwrap();
    let prefix = &base[..sots[third] + 40];
    decode(prefix, Mode::Lenient, 0, u16::MAX);
    for form in FORMS {
        let e = transcode(prefix, TranscodeParams::new().layers(form)).unwrap_err();
        assert!(matches!(e, Error::InvalidRequest(_)), "{form:?}: {e}");
    }
}
