//! Transcoding any bytes to HTJ2K never panics. A transcode that succeeds
//! writes a codestream or JPH file that parses in strict mode and decodes,
//! of every layer it writes, to the samples the input decodes to of the
//! layers it held whole, bit for bit in floating point, unless passes were
//! dropped to a magnitude bound; and on threads it writes the bytes it
//! writes on one. A codestream parsed strictly transcodes strictly, refusing
//! what a strict decode refuses: where it transcodes, it decodes strictly
//! too, and it transcodes to the bytes it transcodes to parsed leniently,
//! there being nothing to work around.
//!
//! The input's first byte chooses the layers written, a magnitude bound
//! and the threads, and its second where the data is cut: 254 keeps it
//! whole, as 255 does, and parses it strictly, a strict parse refusing a
//! prefix. The rest is the Part 1 codestream or JP2 file.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::decode::{Planes, Samples, ScopedThreads};
use pnj2k::transcode::{Layers, TranscodeParams, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Limits, Mode};

/// Every component of `layers` layers, unrounded.
fn planes(cs: &Codestream, data: &[u8], layers: u16) -> Result<Planes, Error> {
    let req = DecodeRequest::new().layers(layers).float_planes(true);
    Decoder::new().decode_planes(cs, data, &req)
}

/// Whether two planes hold the same samples, bit for bit.
fn same(a: &Samples, b: &Samples) -> bool {
    match (a, b) {
        (Samples::F32(a), Samples::F32(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (Samples::F64(a), Samples::F64(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (Samples::I32(a), Samples::I32(b)) => a == b,
        (Samples::I64(a), Samples::I64(b)) => a == b,
        _ => false,
    }
}

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, b, data @ ..] = input else {
        return;
    };
    let layers = match a & 3 {
        1 => Layers::Kept,
        2 => Layers::Exact,
        _ => Layers::One,
    };
    // A bound from 8 to 36 in fours, or none.
    let bound = (a & 4 != 0).then_some(8 + ((a >> 3) & 7) * 4);
    let threads = usize::from(a >> 6) + 1;
    // Cut the data at a fraction of its length, or not at all.
    let strict = *b == 254;
    let len = if *b >= 254 {
        data.len()
    } else {
        data.len() * usize::from(*b) / 255
    };
    let mode = if strict { Mode::Strict } else { Mode::Lenient };
    let data = &data[..len];
    let limits = Limits::default()
        .max_area(1 << 18)
        .max_components(4)
        .max_tiles(256)
        .max_code_blocks(1 << 12)
        .max_decoded_bytes(16 << 20);
    let Ok(cs) = Codestream::parse_with_limits(data, mode, limits) else {
        return;
    };
    let params = TranscodeParams::new().layers(layers).magnitude_bound(bound);
    let mut out = Vec::new();
    let Ok(report) = Transcoder::new(params).transcode_into(&cs, data, &mut out) else {
        return;
    };
    if threads > 1 {
        let executor = ScopedThreads::new(threads);
        let mut transcoder = Transcoder::new(params);
        let mut spread = Vec::new();
        let again = transcoder
            .on(&executor)
            .transcode_into(&cs, data, &mut spread);
        assert_eq!(again, Ok(report.clone()));
        assert!(spread == out, "{threads} threads wrote other bytes");
    }
    let ht = match Codestream::parse_with_limits(&out, Mode::Strict, limits) {
        Ok(ht) => ht,
        Err(error) => panic!("the output does not parse in strict mode: {error}"),
    };
    let before = planes(&cs, data, report.layers_held);
    if let Err(error @ Error::Strict(_)) = &before {
        assert!(
            !strict,
            "a strict transcode wrote what a strict decode refuses: {error}"
        );
    }
    if strict {
        let lenient = Codestream::parse_with_limits(data, Mode::Lenient, limits)
            .expect("what parses strictly parses leniently");
        let mut again = Vec::new();
        let report_again = Transcoder::new(params).transcode_into(&lenient, data, &mut again);
        assert_eq!(report_again, Ok(report.clone()));
        assert!(
            again == out,
            "a strict transcode wrote other bytes than a lenient one"
        );
    }
    let after = planes(&ht, &out, report.layers);
    match (before, after) {
        (Ok(before), Ok(after)) => {
            if report.passes_dropped == 0 {
                assert_eq!(before.planes().len(), after.planes().len());
                for (x, y) in before.planes().iter().zip(after.planes()) {
                    assert!(
                        same(x.samples(), y.samples()),
                        "the output decodes otherwise than the input"
                    );
                }
            }
        }
        // The output takes what the input takes to decode, but for the
        // working memory of its code-blocks.
        (Ok(_), Err(error)) => assert!(
            matches!(error, Error::LimitExceeded { .. } | Error::OutOfMemory),
            "the output does not decode: {error}"
        ),
        (Err(_), _) => {}
    }
});
