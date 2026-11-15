//! An alpha channel left out for being opaque everywhere.

use pnj2k::{
    Codestream, EncodeParams, Encoder, ImageRef, Mode,
    encode::{ComponentParams, Roi},
};

/// Parameters that address the alpha encode an image whatever its alpha
/// holds: where the channel is dropped for being opaque they apply to
/// nothing, rather than failing the encode for what its pixels are.
#[test]
fn parameters_for_a_dropped_alpha_are_passed_over() {
    let rgba = |alpha: u8| -> Vec<u8> {
        (0..16 * 16)
            .flat_map(|i| [i as u8, (i * 3) as u8, (i * 7) as u8, alpha])
            .collect()
    };
    let params = [
        EncodeParams::second_life()
            .into_builder()
            .component(3, ComponentParams::new().reversible(true))
            .build()
            .unwrap(),
        EncodeParams::second_life()
            .into_builder()
            .roi(Roi::new().rect(0, 0, 8, 8).components(&[3]))
            .build()
            .unwrap(),
        EncodeParams::second_life()
            .into_builder()
            .registration(&[(0, 0); 4])
            .build()
            .unwrap(),
    ];
    for (i, p) in params.into_iter().enumerate() {
        for (alpha, components) in [(128, 4), (255, 3)] {
            let pixels = rgba(alpha);
            let bytes = Encoder::new(p.clone())
                .encode(&ImageRef::new(&pixels, 16, 16, 16 * 4, 4))
                .unwrap_or_else(|e| panic!("parameters {i}, alpha {alpha}: {e}"));
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            assert_eq!(cs.info().components, components, "parameters {i}");
        }
    }
}
