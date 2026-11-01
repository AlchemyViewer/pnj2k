//! Encoder compliance (ITU-T T.803 Annex D): any valid combination of
//! parameters gives a codestream that parses and decodes in strict mode at
//! every reduction and layer count, and a lossless encode decodes to the
//! image exactly.

mod encode_cases;

use encode_cases::case;
use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};
use proptest::prelude::*;

/// Decodes `bytes` strictly at every reduction the components allow and
/// with every number of layers, and gives the whole decode's planes.
fn decode_everywhere(bytes: &[u8], layers: u16) -> Result<Vec<Vec<i64>>, TestCaseError> {
    let cs = Codestream::parse(bytes, Mode::Strict)
        .map_err(|e| TestCaseError::fail(format!("parse: {e}")))?;
    let mut dec = Decoder::new();
    let info = cs.info();
    let (x0, y0) = (info.x_offset, info.y_offset);
    let (x1, y1) = (x0 + info.width, y0 + info.height);
    // A reduction at which a subsampled component has no sample is not
    // asked for.
    let holds = |reduce: u8| {
        cs.components().iter().all(|c| {
            let (dx, dy) = (u64::from(c.dx) << reduce, u64::from(c.dy) << reduce);
            let span = |a: u32, b: u32, d: u64| u64::from(b).div_ceil(d) > u64::from(a).div_ceil(d);
            span(x0, x1, dx) && span(y0, y1, dy)
        })
    };
    for reduce in (0..=cs.min_levels().min(3)).filter(|&r| holds(r)) {
        for l in 1..=layers {
            let req = DecodeRequest::new().reduce(reduce).layers(l);
            dec.decode_planes(&cs, bytes, &req)
                .map_err(|e| TestCaseError::fail(format!("reduce {reduce} layers {l}: {e}")))?;
        }
    }
    let planes = dec
        .decode_planes(&cs, bytes, &DecodeRequest::new())
        .map_err(|e| TestCaseError::fail(format!("whole: {e}")))?;
    Ok(planes
        .planes()
        .iter()
        .map(|p| {
            (0..p.height())
                .flat_map(|y| (0..p.width()).map(move |x| (x, y)))
                .map(|(x, y)| p.get(x, y))
                .collect()
        })
        .collect())
}

proptest! {
    // Cases the layout or the coefficients rule out, or a decoder cannot
    // take, are rejected rather than drawn around.
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_global_rejects: 1 << 16,
        ..ProptestConfig::default()
    })]

    #[test]
    fn any_valid_parameters_decode_strictly(c in case()) {
        let bytes = c.encode_valid()?;
        let layers = Codestream::parse(&bytes, Mode::Strict).map_or(1, |cs| cs.info().layers);
        let planes = decode_everywhere(&bytes, layers)?;
        prop_assert_eq!(planes.len(), c.components());
        if c.lossless {
            for (k, (plane, want)) in planes.iter().zip(c.samples()).enumerate() {
                prop_assert_eq!(plane.len(), want.len(), "component {}", k);
                for (i, (&v, &w)) in plane.iter().zip(&want).enumerate() {
                    prop_assert_eq!(v, w, "component {} sample {}", k, i);
                }
            }
        }
    }
}
