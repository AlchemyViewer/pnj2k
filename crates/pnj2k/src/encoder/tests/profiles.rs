//! Profiles 0 and 1 (T.800 Table A.45), and the optional markers.

use super::*;
use crate::Progression;

fn rsiz(bytes: &[u8]) -> u16 {
    u16::from_be_bytes([bytes[6], bytes[7]])
}

#[test]
fn a_codestream_that_keeps_to_its_profile_declares_it() {
    let (w, h) = (300u32, 200u32);
    let px = texture(w, h, 3, 16);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let zero = EncodeParams::new()
        .profile(Profile::Zero)
        .code_blocks(32, 32)
        .block_style(BlockStyle::TERMINATE_ALL | BlockStyle::SEGMENTATION | BlockStyle::PREDICTABLE)
        .precincts(&[(7, 7)]);
    for params in [
        zero.clone(),
        zero.clone()
            .tiles(Tiles::new(128, 128))
            .tile_parts(TileParts::Layers),
        EncodeParams::new()
            .profile(Profile::One)
            .tiles(Tiles::new(96, 96)),
        EncodeParams::new()
            .profile(Profile::One)
            .markers(Markers::PPM),
    ] {
        let want = if params.profile == Profile::Zero {
            1
        } else {
            2
        };
        let bytes = Encoder::new(params).encode(&image).unwrap();
        assert_eq!(rsiz(&bytes), want);
        let (out, ..) = decode_all(&bytes, 0);
        assert!(psnr(&out, &px) > 40.0);
    }
}

#[test]
fn what_breaks_a_profile_is_refused() {
    let (w, h) = (256u32, 256u32);
    let px = texture(w, h, 1, 17);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    let zero = || EncodeParams::new().profile(Profile::Zero);
    let one = || EncodeParams::new().profile(Profile::One);
    for (what, params) in [
        ("tiles", zero().tiles(Tiles::new(64, 64))),
        ("code-blocks", zero().code_blocks(64, 32)),
        ("code-blocks", zero().code_blocks(16, 16)),
        ("bypass", zero().block_style(BlockStyle::BYPASS)),
        (
            "vertically causal",
            zero().block_style(BlockStyle::VERTICALLY_CAUSAL),
        ),
        ("packed", zero().markers(Markers::PPT)),
        ("lowest resolution", zero().levels(0)),
        ("precincts", zero().precincts(&[(6, 6)])),
        (
            "progression change",
            zero().progression_changes(&[ProgressionChange::new(
                Progression::Rpcl,
                1..33,
                0..1,
                1,
            )]),
        ),
        ("code-blocks", one().code_blocks(128, 32)),
        ("tiles", one().tiles(Tiles::new(64, 128))),
        (
            "tiles",
            one()
                .tiles(Tiles::new(2048, 2048).offset(0, 0))
                .tiles(Tiles::new(128, 96)),
        ),
    ] {
        let err = Encoder::new(params).encode(&image).unwrap_err();
        match err {
            Error::InvalidParameter(m) => assert!(m.contains("Profile"), "{what}: {m}"),
            e => panic!("{what}: {e}"),
        }
    }
    // Off the origin, and subsampled past 4.
    let a = vec![0u8; 64 * 64];
    let b = [0u8; 8 * 8];
    let comps = [
        ComponentRef::new(&a[..], 64, 64, 64),
        ComponentRef::new(&b[..], 8, 8, 8).subsampling(8, 8),
    ];
    let err = Encoder::new(zero())
        .encode_components(&Components::new(64, 64, &comps))
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidParameter(ref m) if m.contains("sampled")),
        "{err}"
    );
    let comps = [ComponentRef::new(&a[..], 64, 64, 64)];
    let err = Encoder::new(zero())
        .encode_components(&Components::new(64, 64, &comps).offset(1, 0))
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidParameter(ref m) if m.contains("origin")),
        "{err}"
    );
}

/// The marker segments of `code` in the main and tile-part headers.
fn markers_of(bytes: &[u8], code: u16) -> usize {
    let at = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
    let mut count = 0;
    let mut i = 2;
    while at(i) != 0xFF90 {
        count += usize::from(at(i) == code);
        i += 2 + usize::from(at(i + 2));
    }
    while at(i) == 0xFF90 {
        let psot =
            u32::from_be_bytes([bytes[i + 6], bytes[i + 7], bytes[i + 8], bytes[i + 9]]) as usize;
        let mut m = i + 12;
        while at(m) != 0xFF93 {
            count += usize::from(at(m) == code);
            m += 2 + usize::from(at(m + 2));
        }
        i += psot;
    }
    count
}

/// The SOP marker segments in the packets.
fn sops(bytes: &[u8]) -> usize {
    bytes
        .windows(4)
        .filter(|w| *w == [0xFF, 0x91, 0, 4])
        .count()
}

#[test]
fn optional_markers_are_written_and_decode() {
    let (w, h) = (128u32, 96u32);
    let px = texture(w, h, 3, 18);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let base = EncodeParams::new()
        .tiles(Tiles::new(64, 64))
        .tile_parts(TileParts::Layers)
        .layers(&[Layer::Bytes(3000), Layer::Bytes(9000), Layer::All])
        .reversible(true);
    for markers in [
        Markers::SOP | Markers::EPH,
        Markers::PLM,
        Markers::PLT | Markers::PLM | Markers::TLM,
        Markers::PPT | Markers::EPH,
        Markers::PPM | Markers::SOP | Markers::EPH,
    ] {
        let mut enc = Encoder::new(base.clone().markers(markers));
        let bytes = enc.encode(&image).unwrap();
        let ends = enc.working.report.ends.clone();
        for (&e, t) in ends.iter().zip([3000, 9000]) {
            assert!(e <= t, "{markers:?}: {e} over {t}");
        }
        assert_eq!(*ends.last().unwrap() as usize, bytes.len(), "{markers:?}");
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{markers:?}");
        let packets = 4 * 3 * 6 * 3; // tiles, layers, resolutions, components
        if markers.contains(Markers::SOP) {
            assert_eq!(sops(&bytes), packets, "{markers:?}");
        }
        for (marker, code) in [
            (Markers::PLM, 0xFF57),
            (Markers::PPM, 0xFF60),
            (Markers::PPT, 0xFF61),
            (Markers::TLM, 0xFF55),
        ] {
            assert_eq!(
                markers.contains(marker),
                markers_of(&bytes, code) > 0,
                "{markers:?}"
            );
        }
    }
}
