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
        let lossless = EncodeParams::new().reversible(true).block_style(style);
        let bytes = Encoder::new(lossless).encode(&image).unwrap();
        assert_eq!(cod(&bytes)[8], style.bits());
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{style:?}");
        let lossy = EncodeParams::new().block_style(style).layers(&[
            Layer::Bytes(1500),
            Layer::Bytes(5000),
            Layer::Bytes(15_000),
        ]);
        let mut enc = Encoder::new(lossy);
        let bytes = enc.encode(&image).unwrap();
        let ends = enc.report.ends.clone();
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
            let params = EncodeParams::new()
                .reversible(true)
                .code_blocks(bw, bh)
                .block_style(style);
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
    let params = EncodeParams::new()
        .reversible(true)
        .precincts(&[(5, 5), (4, 4)])
        .progression(crate::Progression::Rpcl);
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);
    // COD says precincts are given, one byte a resolution after SPcod.
    let c = cod(&bytes);
    assert_eq!(c[0] & 1, 1);
    assert_eq!(&c[10..16], &[0x55, 0x44, 0x44, 0x44, 0x44, 0x44]);
}
