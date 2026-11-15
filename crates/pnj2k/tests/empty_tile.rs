//! Tiles that hold no sample of any component, and so no packet.

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Mode,
    encode::{ComponentRef, Components, Markers, Tiles},
};

/// A tile-part of no packets has no packet lengths (PLT) and no packed
/// packet headers (PPT) to give: neither segment is written for it, where
/// one of its index alone would be shorter than T.800 Tables A.37 and A.39
/// allow, and the codestream parses strictly.
#[test]
fn a_tile_of_no_packets_writes_no_plt_or_ppt() {
    // One component of one sample, separated by two across an area two
    // points wide: the second tile, from x = 1, holds none of it.
    let sample = [200u8];
    let components = [ComponentRef::new(&sample[..], 1, 1, 1).subsampling(2, 1)];
    let image = Components::new(2, 1, &components);
    for markers in [Markers::PLT, Markers::PPT, Markers::PLT | Markers::PPT] {
        let params = EncodeParams::builder()
            .tiles(Tiles::new(1, 1))
            .markers(markers)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode_components(&image).unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.info().tiles, 2);
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        assert!(planes.warnings().is_empty(), "{:?}", planes.warnings());
        assert!(planes.reach().is_complete());
    }
}
