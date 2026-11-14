//! HT code-blocks (T.814): what the encoder writes of them, and that a
//! decode gives the image back.

use super::*;
use crate::{Progression, Warning};

/// The body of the first marker segment of `code` in the main header.
fn segment(bytes: &[u8], code: [u8; 2]) -> Option<&[u8]> {
    let mut at = 2;
    while bytes[at..at + 2] != [0xFF, 0x90] {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if bytes[at..at + 2] == code {
            return Some(&bytes[at + 4..at + 2 + len]);
        }
        at += 2 + len;
    }
    None
}

fn ht(vcausal: bool) -> BlockStyle {
    if vcausal {
        BlockStyle::HT | BlockStyle::VERTICALLY_CAUSAL
    } else {
        BlockStyle::HT
    }
}

/// A lossless HT encode is declared as T.814 Annex A asks, parses strictly
/// and decodes to the image, at every size and code-block shape.
#[test]
fn lossless_ht_round_trips() {
    for (w, h, n, blocks, levels) in [
        (1u32, 1u32, 1u8, (64, 64), 0u8),
        (5, 3, 3, (64, 64), 1),
        (64, 64, 1, (32, 32), 3),
        (97, 61, 3, (16, 16), 4),
        (130, 70, 3, (4, 256), 5),
        (200, 33, 4, (128, 8), 2),
    ] {
        let mut px = texture(w, h, n, w * 7 + h);
        if n == 4 {
            px[3] = 9;
        }
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(levels)
            .code_blocks(blocks.0, blocks.1)
            .block_style(ht(w % 2 == 0))
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        // Rsiz's bit 14, and a CAP for Part 15 alone: every block an HT
        // block with one HT set, no region of interest, every parameter in
        // the main header, reversible.
        let siz = segment(&bytes, [0xFF, 0x51]).unwrap();
        assert_eq!(siz[..2], [0x40, 0x00]);
        let cap = segment(&bytes, [0xFF, 0x50]).unwrap();
        assert_eq!(cap[..4], [0, 2, 0, 0]);
        assert_eq!(cap[4] | cap[5] & 0xE0, 0, "{cap:02X?}");
        let cod = segment(&bytes, [0xFF, 0x52]).unwrap();
        assert_eq!(cod[8], ht(w % 2 == 0).bits());
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), &[] as &[Warning]);
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{w}x{h} of {n} in {blocks:?} blocks");
    }
}

/// A lossy HT encode meets a byte target by the HT set each block is
/// written with, and a smaller target gives a smaller, worse image.
#[test]
fn lossy_ht_meets_byte_targets() {
    let (w, h) = (192u32, 160u32);
    let px = texture(w, h, 3, 21);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let mut last = (0, 0.0);
    for target in [2_000u64, 6_000, 20_000] {
        let params = EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .layers(&[Layer::Bytes(target)])
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        assert!(bytes.len() as u64 <= target, "{} of {target}", bytes.len());
        assert!(
            bytes.len() as u64 > target * 3 / 4,
            "{} of {target}",
            bytes.len()
        );
        // Irreversible HT code-blocks are flagged in Ccap15.
        let cap = segment(&bytes, [0xFF, 0x50]).unwrap();
        assert_eq!(cap[5] & 0x20, 0x20);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), &[] as &[Warning]);
        let (out, ..) = decode_all(&bytes, 0);
        let quality = psnr(&out, &px);
        assert!(
            bytes.len() > last.0 && quality > last.1,
            "{target}: {quality}"
        );
        last = (bytes.len(), quality);
    }
    assert!(last.1 > 30.0, "{}", last.1);
    // With no target, every block's last set: near the image.
    let params = EncodeParams::builder()
        .block_style(BlockStyle::HT)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let (out, ..) = decode_all(&bytes, 0);
    assert!(psnr(&out, &px) > 45.0, "{}", psnr(&out, &px));
}

/// HT code-blocks beside Part 1's, a component of each kind, and every
/// progression order, tile and precinct size the packets go through.
#[test]
fn ht_components_tiles_and_progressions_round_trip() {
    let (w, h) = (150u32, 110u32);
    let px = texture(w, h, 3, 4);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let orders = [
        Progression::Lrcp,
        Progression::Rlcp,
        Progression::Rpcl,
        Progression::Pcrl,
        Progression::Cprl,
    ];
    for (i, order) in orders.into_iter().enumerate() {
        let mut b = EncodeParams::builder()
            .reversible(true)
            .progression(order)
            .tiles(Tiles::new(64 + 16 * i as u32, 96))
            .precincts(&[(5, 5), (6, 6)])
            .block_style(BlockStyle::HT);
        if i % 2 == 1 {
            // The second component in Part 1's code-blocks.
            b = b
                .colour_transform(Some(false))
                .component(1, ComponentParams::new().block_style(BlockStyle::BYPASS));
        }
        let bytes = Encoder::new(b.build().unwrap()).encode(&image).unwrap();
        let cap = segment(&bytes, [0xFF, 0x50]).unwrap();
        assert_eq!(cap[4] & 0xC0, if i % 2 == 1 { 0x80 } else { 0 });
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), &[] as &[Warning]);
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{order}");
    }
}

/// What HT code-blocks do not take is refused before anything is coded.
#[test]
fn ht_parameters_are_checked() {
    let refused = |b: EncodeParamsBuilder| {
        b.build().unwrap_err();
    };
    refused(EncodeParams::builder().block_style(BlockStyle::HT | BlockStyle::BYPASS));
    refused(
        EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .layers(&[Layer::Bytes(1000), Layer::All]),
    );
    refused(
        EncodeParams::builder()
            .component(0, ComponentParams::new().block_style(BlockStyle::HT))
            .layers(&[Layer::Bytes(1000), Layer::All]),
    );
    assert_eq!(BlockStyle::from_bits(0x48), Some(ht(true)));
    assert_eq!(BlockStyle::from_bits(0x80), None);
}

/// A region of interest's coefficients, shifted above the rest (T.800
/// Annex H), are HT code-blocks' as any are: Ccap15 flags the RGN marker
/// segments, every sample comes back losslessly, and at a small budget
/// the region is the better for it.
#[test]
fn ht_with_a_region_of_interest_round_trips() {
    let (w, h) = (192u32, 160u32);
    let px = texture(w, h, 3, 21);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let roi = Roi::new().rect(64, 48, 48, 40);
    let lossless = EncodeParams::builder()
        .reversible(true)
        .block_style(BlockStyle::HT)
        .roi(roi.clone())
        .build()
        .unwrap();
    let bytes = Encoder::new(lossless).encode(&image).unwrap();
    assert!(segment(&bytes, [0xFF, 0x5E]).is_some());
    let cap = segment(&bytes, [0xFF, 0x50]).unwrap();
    assert_eq!(cap[4] & 0x10, 0x10, "{cap:02X?}");
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.warnings(), &[] as &[Warning]);
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);

    let inside = |out: &[u8]| {
        let mut sum = 0.0;
        for y in 48..88usize {
            for x in 64..112usize {
                for c in 0..3 {
                    let i = (y * w as usize + x) * 3 + c;
                    let d = f64::from(out[i]) - f64::from(px[i]);
                    sum += d * d;
                }
            }
        }
        sum
    };
    let coded = |roi: Option<Roi>| {
        let mut b = EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .layers(&[Layer::Bytes(5_000)]);
        if let Some(roi) = roi {
            b = b.roi(roi);
        }
        let bytes = Encoder::new(b.build().unwrap()).encode(&image).unwrap();
        assert!(bytes.len() <= 5_000);
        decode_all(&bytes, 0).0
    };
    let (with, without) = (coded(Some(roi)), coded(None));
    assert!(
        inside(&with) < inside(&without),
        "{} against {}",
        inside(&with),
        inside(&without)
    );
}
