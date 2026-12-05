//! Lenient transcodes of damaged codestreams: each succeeds where a lenient
//! decode does, reports what the decode warns of, and decodes as the input
//! does at every resolution and every layer it keeps, conforming where
//! nothing is carried.

use super::tests::{FORMS, encode, main_mct, on_every, put_together, take_apart};
use super::{Layers, Repairs, TranscodeParams, TranscodeReport, Transcoder};
use crate::decode::Samples;
use crate::encode::Layer;
use crate::executor::ScopedThreads;
use crate::{Codestream, DecodeRequest, Decoder, EncodeParams, Mode, Warning};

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
