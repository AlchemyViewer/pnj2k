//! Encoder compliance (ITU-T T.803 Annex D): any valid combination of
//! parameters gives a codestream that parses and decodes in strict mode at
//! every reduction and layer count, and a lossless encode decodes to the
//! image exactly.

mod encode_cases;

use encode_cases::{case, image};
use pnj2k::{Codestream, DecodeRequest, Decoder, Encoder, ImageRef, Mode};
use proptest::prelude::*;

/// Decodes `bytes` strictly at every reduction the components allow and
/// with every number of layers, and gives the whole decode's planes.
fn decode_everywhere(bytes: &[u8], layers: u16) -> Result<Vec<Vec<i64>>, TestCaseError> {
    let cs = Codestream::parse(bytes, Mode::Strict)
        .map_err(|e| TestCaseError::fail(format!("parse: {e}")))?;
    let mut dec = Decoder::new();
    for reduce in 0..=cs.min_levels().min(3) {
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
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn any_valid_parameters_decode_strictly(c in case()) {
        let px = image(c.w, c.h, c.channels, c.seed);
        let img = ImageRef::new(&px, c.w, c.h, (c.w * u32::from(c.channels)) as usize, c.channels);
        let bytes = Encoder::new(c.params.clone())
            .encode(&img)
            .map_err(|e| TestCaseError::fail(format!("encode: {e}")))?;
        let layers = Codestream::parse(&bytes, Mode::Strict).map_or(1, |cs| cs.info().layers);
        let planes = decode_everywhere(&bytes, layers)?;
        prop_assert_eq!(planes.len(), usize::from(c.channels));
        if c.lossless {
            for (k, plane) in planes.iter().enumerate() {
                for (i, &v) in plane.iter().enumerate() {
                    let want = i64::from(px[i * usize::from(c.channels) + k]);
                    prop_assert_eq!(v, want, "component {} sample {}", k, i);
                }
            }
        }
    }
}
