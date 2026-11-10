//! Code-block sizes and coding styles.

use super::*;

/// The main header's COD body.
fn cod(bytes: &[u8]) -> &[u8] {
    let mut at = 2;
    loop {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if bytes[at..at + 2] == [0xFF, 0x52] {
            return &bytes[at + 4..at + 2 + len];
        }
        at += 2 + len;
    }
}

#[test]
fn every_code_block_style_is_signalled_and_decodes() {
    let (w, h) = (80u32, 72u32);
    let px = texture(w, h, 3, 8);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let flags = [
        BlockStyle::BYPASS,
        BlockStyle::RESET,
        BlockStyle::TERMINATE_ALL,
        BlockStyle::VERTICALLY_CAUSAL,
        BlockStyle::PREDICTABLE,
        BlockStyle::SEGMENTATION,
    ];
    let all = flags.iter().fold(BlockStyle::NONE, |a, &f| a | f);
    for style in flags.into_iter().chain([all]) {
        // Losslessly, every pass; and lossy in three layers, cut short.
        let lossless = EncodeParams::builder()
            .reversible(true)
            .block_style(style)
            .build()
            .unwrap();
        let bytes = Encoder::new(lossless).encode(&image).unwrap();
        assert_eq!(cod(&bytes)[8], style.bits());
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{style:?}");
        let lossy = EncodeParams::builder()
            .block_style(style)
            .layers(&[Layer::Bytes(1500), Layer::Bytes(5000), Layer::Bytes(15_000)])
            .build()
            .unwrap();
        let mut enc = Encoder::new(lossy);
        let bytes = enc.encode(&image).unwrap();
        let ends = enc.working.report.ends.clone();
        assert!(
            ends.iter().zip([1500, 5000, 15_000]).all(|(&e, t)| e <= t),
            "{style:?}: {ends:?}"
        );
        let (out, ..) = decode_all(&bytes, 0);
        assert!(psnr(&out, &px) > 30.0, "{style:?}");
    }
}

#[test]
fn wide_and_tall_code_blocks_round_trip() {
    let (w, h) = (300u32, 200u32);
    let px = texture(w, h, 1, 9);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    for (bw, bh) in [(1024, 4), (4, 1024), (256, 16), (128, 32), (512, 8)] {
        for style in [
            BlockStyle::NONE,
            BlockStyle::BYPASS | BlockStyle::TERMINATE_ALL,
        ] {
            let params = EncodeParams::builder()
                .reversible(true)
                .code_blocks(bw, bh)
                .block_style(style)
                .build()
                .unwrap();
            let bytes = Encoder::new(params).encode(&image).unwrap();
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            assert_eq!(
                (cs.info().code_block_width, cs.info().code_block_height),
                (bw, bh)
            );
            let (out, ..) = decode_all(&bytes, 0);
            assert_eq!(out, px, "{bw}x{bh} {style:?}");
        }
    }
}

#[test]
fn precincts_clip_their_code_blocks() {
    // 16x16 precincts past the lowest resolution clip 64x64 code-blocks to
    // 8x8 in their subbands (T.800 B.7).
    let (w, h) = (96u32, 80u32);
    let px = texture(w, h, 3, 10);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let params = EncodeParams::builder()
        .reversible(true)
        .precincts(&[(5, 5), (4, 4)])
        .progression(crate::Progression::Rpcl)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);
    // COD says precincts are given, one byte a resolution after SPcod.
    let c = cod(&bytes);
    assert_eq!(c[0] & 1, 1);
    assert_eq!(&c[10..16], &[0x55, 0x44, 0x44, 0x44, 0x44, 0x44]);
}

/// Progression changes that leave out packets, of a resolution, a
/// component or a layer, are refused rather than written into a codestream
/// that lacks them; changes that give every packet encode, and decode
/// losslessly.
#[test]
fn progression_changes_must_give_every_packet() {
    use crate::{Progression, ProgressionChange};

    let (w, h) = (64u32, 48u32);
    let px = texture(w, h, 3, 5);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    // Five levels, six resolutions; three components; two layers.
    let with = |changes: &[ProgressionChange]| {
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(5)
            .layers(&[Layer::Bytes(3000), Layer::All])
            .progression_changes(changes)
            .build()
            .unwrap();
        Encoder::new(params).encode(&image)
    };
    let change = ProgressionChange::new;
    for (changes, name) in [
        (
            vec![change(Progression::Lrcp, 0..1, 0..3, 2)],
            "a resolution",
        ),
        (
            vec![change(Progression::Lrcp, 0..6, 0..2, 2)],
            "a component",
        ),
        (vec![change(Progression::Lrcp, 0..6, 0..3, 1)], "a layer"),
        (
            vec![
                change(Progression::Rpcl, 0..3, 0..3, 2),
                change(Progression::Cprl, 3..6, 1..3, 2),
            ],
            "a component of the finer resolutions",
        ),
    ] {
        match with(&changes) {
            Err(Error::InvalidParameter(m)) => {
                assert!(m.contains("leave out packets"), "{name}: {m}");
            }
            other => panic!("{name}: {:?}", other.map(|b| b.len())),
        }
    }
    let bytes = with(&[
        change(Progression::Rpcl, 0..3, 0..3, 2),
        change(Progression::Cprl, 3..6, 0..3, 1),
        change(Progression::Lrcp, 3..6, 0..3, 2),
    ])
    .unwrap();
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);
}

/// A header holds one POC marker segment (T.800 A.6.6), whose length
/// bounds its changes: 9361 of 7 bytes, or 7281 of 9 for more than 256
/// components (Table A.32). As many encode into one segment and decode;
/// one more is refused.
#[test]
fn progression_changes_fill_one_poc_segment_and_no_more() {
    use crate::{Progression, ProgressionChange};

    let px = [100u8; 16];
    for (count, most) in [(1u16, 9361usize), (257, 7281)] {
        let comps = vec![ComponentRef::new(&px[..], 4, 4, 4); usize::from(count)];
        let with = |changes: usize| {
            let all = ProgressionChange::new(Progression::Rlcp, 0..33, 0..count, 1);
            EncodeParams::builder()
                .reversible(true)
                .colour_transform(Some(false))
                .levels(1)
                .progression_changes(&vec![all; changes])
                .build()
                .and_then(|params| {
                    Encoder::new(params).encode_components(&Components::new(4, 4, &comps))
                })
        };
        let bytes = with(most).unwrap();
        let pocs = main_segments(&bytes, 0xFF5F);
        assert_eq!(pocs.len(), 1, "{count} components");
        let entry = if count > 256 { 9 } else { 7 };
        assert_eq!(pocs[0].len(), most * entry, "{count} components");
        assert!(pocs[0].len() + 2 <= 65_535);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.tile_params(0).pocs.len(), most);
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        assert_eq!(planes.planes()[usize::from(count) - 1].get(3, 3), 100);
        match with(most + 1) {
            Err(Error::InvalidParameter(m)) => {
                assert!(
                    m.contains(&format!("holds at most {most}")),
                    "{count} components: {m}"
                );
            }
            other => panic!("{count} components: {:?}", other.map(|b| b.len())),
        }
    }
}

/// The bodies of the main header's marker segments of `code`.
fn main_segments(bytes: &[u8], code: u16) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut at = 2;
    while bytes[at..at + 2] != [0xFF, 0x90] {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if bytes[at..at + 2] == code.to_be_bytes() {
            found.push(&bytes[at + 4..at + 2 + len]);
        }
        at += 2 + len;
    }
    found
}

/// A component's own coding style is a COC whose Ccoc is 8 bits for
/// fewer than 257 components and 16 from there: Lcoc 9, then 10 (T.800
/// Table A.22).
#[test]
fn coc_names_its_component_in_16_bits_from_257_components() {
    let px = [100u8; 16];
    for (count, index) in [(256u16, &[255u8][..]), (257, &[1, 0])] {
        let comps = vec![ComponentRef::new(&px[..], 4, 4, 4); usize::from(count)];
        let last = count - 1;
        let params = EncodeParams::builder()
            .reversible(true)
            .colour_transform(Some(false))
            .levels(2)
            .component(last, ComponentParams::new().levels(1))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode_components(&Components::new(4, 4, &comps))
            .unwrap();
        let cocs = main_segments(&bytes, 0xFF53);
        assert_eq!(cocs.len(), 1, "{count} components");
        let coc = cocs[0];
        assert_eq!(coc.len() + 2, 8 + index.len(), "{count} components");
        // Ccoc; maximal precincts; one level, 64x64 code-blocks of no
        // style, the 5/3 wavelet.
        assert_eq!(coc, [index, &[0, 1, 4, 4, 0, 1]].concat());
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let p = cs.tile_params(0);
        assert_eq!(p.comps[usize::from(last)].style.levels, 1);
        assert_eq!(p.comps[usize::from(last) - 1].style.levels, 2);
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        assert_eq!(planes.planes()[usize::from(last)].get(3, 3), 100);
    }
}
