//! What a decode and a codestream report of the layers their data held.

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode, encode::Layer,
};

/// A codestream of 65 535 layers, the most there can be (T.800 Table A.14),
/// reaches every one of them where its data is whole.
#[test]
fn the_most_layers_there_can_be_are_all_reached() {
    let grey = [128u8; 8 * 8];
    let most = usize::from(u16::MAX);
    let bytes = Encoder::new(
        EncodeParams::builder()
            .layers(&vec![Layer::All; most])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&grey, 8, 8, 8, 1))
    .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.info().layers, u16::MAX);

    let whole = cs.reach(&bytes).unwrap();
    assert!(whole.is_complete());
    assert_eq!(whole.layers(0), Some(u16::MAX));

    let image = Decoder::new()
        .decode(&cs, &bytes, &DecodeRequest::new())
        .unwrap();
    assert!(image.reach().is_complete());
    assert_eq!(image.reach().layers(0), Some(u16::MAX));
}
