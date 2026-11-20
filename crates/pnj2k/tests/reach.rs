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

/// A decode that discards levels reads packets only as far as the last it
/// needs. Its pixels are those of a decode of packets read whole (an
/// extended codestream's), its reach counts for its own number of discards
/// and more as the codestream's does, and with three layers in LRCP the
/// last layer's higher resolutions come after, so it is not complete.
#[test]
fn a_reduced_decode_reaches_its_own_discards() {
    let pixels: Vec<u8> = (0..64 * 64 * 3).map(|i| (i * 7 % 251) as u8).collect();
    let bytes = Encoder::new(
        EncodeParams::builder()
            .levels(3)
            .layers(&[Layer::Bytes(800), Layer::Bytes(2000), Layer::All])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 64, 64, 64 * 3, 3))
    .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let whole = cs.reach(&bytes).unwrap();
    assert!(whole.is_complete());
    let mut extended = Codestream::parse(&bytes[..bytes.len() / 2], Mode::Lenient).unwrap();
    extended.extend(&bytes).unwrap();
    let mut decoder = Decoder::new();
    for reduce in 0..=3 {
        let req = DecodeRequest::new().reduce(reduce);
        let image = decoder.decode(&cs, &bytes, &req).unwrap();
        let kept = decoder.decode(&extended, &bytes, &req).unwrap();
        assert_eq!(image.pixels(), kept.pixels(), "reduce {reduce}");
        let reach = image.reach();
        for r in 0..=4 {
            let want = if r < reduce { None } else { whole.layers(r) };
            assert_eq!(reach.layers(r), want, "reduce {reduce}, layers({r})");
        }
        assert_eq!(reach.is_complete(), reduce == 0, "reduce {reduce}");
    }
}
