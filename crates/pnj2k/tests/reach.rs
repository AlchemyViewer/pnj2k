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

/// Where marker segment `code` starts, walking the segments from `from`,
/// each by its length.
fn segment_at(bytes: &[u8], mut from: usize, code: u16) -> usize {
    while u16::from_be_bytes([bytes[from], bytes[from + 1]]) != code {
        from += 2 + usize::from(u16::from_be_bytes([bytes[from + 2], bytes[from + 3]]));
    }
    from
}

/// T.800 B.11 lets a tile's last packet be cut short, and whole packets
/// before it dropped, its tile-part's length (Psot) saying where the data
/// ends. Such a codestream conforms: it decodes in strict mode with no
/// warning, to what a prefix cut at the same byte decodes to, and reaches
/// as far as that prefix does, which is not complete.
#[test]
fn a_tile_cut_short_as_b11_allows_decodes_as_its_prefix() {
    let pixels: Vec<u8> = (0..64 * 64).map(|i| (i * 7 % 251) as u8).collect();
    let bytes = Encoder::new(
        EncodeParams::builder()
            .levels(2)
            .code_blocks(16, 16)
            .layers(&[Layer::Bytes(600), Layer::Bytes(1500), Layer::All])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 64, 64, 64, 1))
    .unwrap();
    let sot = segment_at(&bytes, 2, 0xFF90);
    let data = segment_at(&bytes, sot, 0xFF93) + 2;
    let eoc = bytes.len() - 2;
    assert_eq!(bytes[eoc..], [0xFF, 0xD9]);
    let mut decoder = Decoder::new();
    for percent in [10, 33, 50, 77, 95] {
        let end = data + (eoc - data) * percent / 100;
        let mut cut = bytes[..end].to_vec();
        let psot = u32::try_from(end - sot).unwrap();
        cut[sot + 6..sot + 10].copy_from_slice(&psot.to_be_bytes());
        cut.extend_from_slice(&[0xFF, 0xD9]);
        let cs = Codestream::parse(&cut, Mode::Strict).unwrap();
        let image = decoder.decode(&cs, &cut, &DecodeRequest::new()).unwrap();
        assert_eq!(image.warnings(), [], "{percent}%");
        let prefix = Codestream::parse(&bytes[..end], Mode::Lenient).unwrap();
        let req = DecodeRequest::new();
        let short = decoder.decode(&prefix, &bytes[..end], &req).unwrap();
        assert_eq!(image.pixels(), short.pixels(), "{percent}%");
        assert_eq!(image.reach(), short.reach(), "{percent}%");
        assert!(!image.reach().is_complete(), "{percent}%");
        let reach = cs.reach(&cut).unwrap();
        assert_eq!(reach, prefix.reach(&bytes[..end]).unwrap(), "{percent}%");
    }
}
