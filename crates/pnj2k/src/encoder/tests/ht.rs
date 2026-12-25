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
    // With no target, every pass of each block to where its error is
    // least: near the image.
    let params = EncodeParams::builder()
        .block_style(BlockStyle::HT)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let (out, ..) = decode_all(&bytes, 0);
    assert!(psnr(&out, &px) > 45.0, "{}", psnr(&out, &px));
}

/// A layer of every pass sends an irreversible HT block to the cut where
/// its error is least, as it sends a Part 1 block, not to its last set: an
/// image decoded from an encode at twice the step, whose coefficients sit
/// near odd multiples of the step, decodes from HT code-blocks as well as
/// from Part 1's, where the last set left every coefficient half a step
/// out. Reversible HT blocks still send their last set, which is exact.
#[test]
fn every_pass_of_an_irreversible_ht_block_ends_where_its_error_is_least() {
    let (w, h) = (192u32, 128u32);
    let px = texture(w, h, 3, 9);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let at = |step: f64, style: BlockStyle| {
        EncodeParams::builder()
            .quantisation(Quantisation::new().step(step))
            .block_style(style)
            .build()
            .unwrap()
    };
    let first = Encoder::new(at(8.0 / 256.0, BlockStyle::NONE))
        .encode(&image)
        .unwrap();
    let (again, ..) = decode_all(&first, 0);
    let image = ImageRef::new(&again, w, h, (w * 3) as usize, 3);
    let decoded = |style: BlockStyle| {
        let bytes = Encoder::new(at(4.0 / 256.0, style)).encode(&image).unwrap();
        decode_all(&bytes, 0).0
    };
    let part1 = psnr(&decoded(BlockStyle::NONE), &again);
    let ht = psnr(&decoded(BlockStyle::HT), &again);
    // Both exact (infinite) passes too.
    assert!(ht >= part1 - 0.1, "HT {ht:.2} dB, Part 1 {part1:.2} dB");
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
    refused(EncodeParams::builder().component(
        0,
        ComponentParams::new().block_style(BlockStyle::HT | BlockStyle::RESET),
    ));
    assert_eq!(BlockStyle::from_bits(0x48), Some(ht(true)));
    assert_eq!(BlockStyle::from_bits(0x80), None);
    assert_eq!(Markers::from_bits(0x80), None);
    let named = [
        Markers::SOP,
        Markers::EPH,
        Markers::TLM,
        Markers::PLT,
        Markers::PLM,
        Markers::PPM,
        Markers::PPT,
    ];
    for (i, flag) in named.into_iter().enumerate() {
        assert_eq!(flag.bits(), 1 << i);
        assert_eq!(Markers::from_bits(1 << i), Some(flag));
    }
    assert_eq!(Markers::from_bits(0x09), Some(Markers::SOP | Markers::PLT));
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

/// HT code-blocks over several quality layers, written with one HT set
/// each or with several: each layer ends within its size, its prefix
/// decodes, to a better image than the layer before, and the last, of
/// every pass, to the image itself. Ccap15 says whether a code-block may
/// hold more than one HT set (T.814 A.3.3).
#[test]
fn ht_layers_land_on_their_sizes_and_rise_in_quality() {
    for (w, h, n, seed) in [
        (192u32, 160u32, 3u8, 31u32),
        (128, 96, 1, 32),
        (300, 200, 3, 33),
    ] {
        let px = texture(w, h, n, seed);
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let raw = u64::from(w * h * u32::from(n));
        let sizes = [raw / 40, raw / 12, raw / 4];
        let mut layers: Vec<Layer> = sizes.iter().map(|&b| Layer::Bytes(b)).collect();
        layers.push(Layer::All);
        for sets in [HtSets::Single, HtSets::Multiple] {
            let params = EncodeParams::builder()
                .reversible(true)
                .block_style(ht(seed % 2 == 0))
                .ht_sets(sets)
                .layers(&layers)
                .build()
                .unwrap();
            let mut enc = Encoder::new(params);
            let bytes = enc.encode(&image).unwrap();
            let report = enc.working.report.clone();
            let at = format!("{w}x{h}x{n} {sets:?}");
            let cap = segment(&bytes, [0xFF, 0x50]).unwrap();
            let several = if sets == HtSets::Multiple { 0x20 } else { 0 };
            assert_eq!(cap[4] & 0x20, several, "{at}: {cap:02X?}");
            let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
            assert_eq!(cs.warnings(), &[] as &[Warning]);
            assert_eq!(cs.info().layers, 4);
            check_layer_ends(&report).unwrap();
            let mut last = 0.0;
            for (l, &end) in report.ends.iter().enumerate() {
                if let Some(&size) = sizes.get(l) {
                    assert!(end <= size, "{at} layer {l}: {end} over {size}");
                    assert!(
                        end as f64 >= size as f64 * 0.9,
                        "{at} layer {l}: {end} well under {size}"
                    );
                }
                // The layer's prefix, and the whole codestream decoded to
                // it.
                let (prefix, ..) = decode_in(&bytes[..end as usize], 0, Mode::Lenient);
                let channels = cs.components().len() as u16;
                let req = request()
                    .layers(l as u16 + 1)
                    .components(0..channels)
                    .format(PixelFormat::from_channels(usize::from(channels), 8).unwrap());
                let img = Decoder::new().decode(&cs, &bytes, &req).unwrap();
                assert_eq!(img.as_u8().unwrap(), prefix, "{at} layer {l}");
                let quality = psnr(&prefix, &px);
                assert!(quality > last, "{at} layer {l}: {quality} dB after {last}");
                last = quality;
            }
            let (out, ..) = decode_all(&bytes, 0);
            assert_eq!(out, px, "{at}");
        }
    }
}

/// What HT's layers cost, in a lossy encode of three. An HT set codes its
/// block over again. Written with one set each, the blocks of a layer
/// before the last are those of the last or none: the last layer is as
/// good as one layer of its size, and the first poorer than one of its
/// own. Written with several, a layer's bytes hold what the layers before
/// sent of the blocks it sends another set: the first layer is as good as
/// one of its size, and the last within three decibels of one of its own.
#[test]
fn ht_layers_cost_the_first_or_the_last() {
    let (w, h) = (256u32, 256u32);
    let px = texture(w, h, 3, 9);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let encode = |layers: &[Layer], sets: HtSets| {
        let params = EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .ht_sets(sets)
            .layers(layers)
            .build()
            .unwrap();
        let mut enc = Encoder::new(params);
        let bytes = enc.encode(&image).unwrap();
        (bytes, enc.working.report.clone())
    };
    let sizes = [3_000u64, 12_000, 40_000];
    let layers: Vec<Layer> = sizes.iter().map(|&b| Layer::Bytes(b)).collect();
    // Each size in one layer.
    let alone: Vec<f64> = sizes
        .iter()
        .map(|&size| {
            let (bytes, _) = encode(&[Layer::Bytes(size)], HtSets::Single);
            psnr(&decode_all(&bytes, 0).0, &px)
        })
        .collect();
    for sets in [HtSets::Single, HtSets::Multiple] {
        let (bytes, report) = encode(&layers, sets);
        assert!(bytes.len() as u64 <= sizes[2]);
        check_layer_ends(&report).unwrap();
        let got: Vec<f64> = report
            .ends
            .iter()
            .map(|&end| psnr(&decode_in(&bytes[..end as usize], 0, Mode::Lenient).0, &px))
            .collect();
        let at = format!("{sets:?}: {got:.2?} against {alone:.2?} alone");
        assert!(got[0] + 1.0 < got[1] && got[1] + 1.0 < got[2], "{at}");
        if sets == HtSets::Single {
            assert!(got[2] > alone[2] - 0.3, "{at}");
            assert!(got[0] < alone[0] - 1.0, "{at}");
        } else {
            assert!(got[0] > alone[0] - 0.01, "{at}");
            assert!(got[2] > alone[2] - 3.0 && got[2] < alone[2] - 1.0, "{at}");
        }
    }
}

/// HT code-blocks over layers of a quality each, four decibels apart, and
/// a last of every pass: each layer comes as near its quality as one
/// layer asked for it does, and the last holds the image.
#[test]
fn ht_layers_meet_their_psnr() {
    let (w, h) = (160u32, 120u32);
    let px = texture(w, h, 3, 77);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let wanted = [26.0, 30.0, 34.0, 38.0, 42.0];
    let mut layers: Vec<Layer> = wanted.iter().map(|&db| Layer::Psnr(db)).collect();
    layers.push(Layer::All);
    for sets in [HtSets::Single, HtSets::Multiple] {
        let params = EncodeParams::builder()
            .reversible(true)
            .block_style(BlockStyle::HT)
            .ht_sets(sets)
            .code_blocks(16, 16)
            .layers(&layers)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), &[] as &[Warning]);
        let mut last = 0.0;
        for (l, db) in wanted.into_iter().enumerate() {
            let req = request()
                .layers(l as u16 + 1)
                .components(0..3)
                .format(PixelFormat::Rgb8);
            let img = Decoder::new().decode(&cs, &bytes, &req).unwrap();
            let quality = psnr(img.as_u8().unwrap(), &px);
            assert!(
                quality >= db - 1.5,
                "{sets:?} layer {l}: {quality} dB for {db}"
            );
            assert!(
                quality > last,
                "{sets:?} layer {l}: {quality} dB after {last}"
            );
            last = quality;
        }
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px, "{sets:?}");
    }
}

/// HT code-blocks written with one HT set each take what the last layer
/// leaves them, and no layer takes back what one before it took, so the
/// last layer leaves a block the most any layer's target asks: a layer of
/// every pass before a lossy one takes every pass, as it would last, and
/// a slope or a size before one that asks for less has its passes, as it
/// would alone. Each layer then decodes as that of the targets without
/// those after it that add nothing, a size's layer lands on it, and a
/// PSNR before a lower one is reached as it is alone.
#[test]
fn ht_blocks_of_one_set_take_the_most_any_layer_asks() {
    let (w, h) = (64u32, 64u32);
    let px = texture(w, h, 3, 1);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let encode = |reversible: bool, layers: &[Layer]| {
        let params = EncodeParams::builder()
            .reversible(reversible)
            .block_style(BlockStyle::HT)
            .layers(layers)
            .build()
            .unwrap();
        let mut enc = Encoder::new(params);
        let bytes = enc
            .encode(&image)
            .unwrap_or_else(|e| panic!("{layers:?}: {e}"));
        (bytes, enc.working.report.clone())
    };
    // The image a codestream's first `l` layers decode to.
    let layers_of = |bytes: &[u8], l: u16| {
        let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
        let req = request()
            .layers(l)
            .components(0..3)
            .format(PixelFormat::Rgb8);
        let img = Decoder::new().decode(&cs, bytes, &req).unwrap();
        img.as_u8().unwrap().to_vec()
    };
    for reversible in [false, true] {
        for (layers, alone) in [
            (&[Layer::All, Layer::Bytes(3000)][..], &[Layer::All][..]),
            (&[Layer::All, Layer::Slope(100.0)], &[Layer::All]),
            (
                &[Layer::Bytes(1000), Layer::All, Layer::Psnr(30.0)],
                &[Layer::Bytes(1000), Layer::All],
            ),
            (
                &[Layer::Slope(1.0), Layer::Slope(100.0)],
                &[Layer::Slope(1.0)],
            ),
        ] {
            let at = format!("reversible {reversible} {layers:?}");
            let (bytes, _) = encode(reversible, layers);
            let (fewer, _) = encode(reversible, alone);
            for l in 1..=layers.len() {
                let as_alone = l.min(alone.len()) as u16;
                assert!(
                    layers_of(&bytes, l as u16) == layers_of(&fewer, as_alone),
                    "{at}: layer {l} against {as_alone} of {alone:?}"
                );
            }
            if reversible && alone.contains(&Layer::All) {
                assert_eq!(decode_all(&bytes, 0).0, px, "{at}");
            }
        }
        // A PSNR before a lower one: both layers reach about the higher, as
        // it does alone (40.2 and 40.3 dB here, 39.7 reversible), and not
        // the lower (30.2).
        let (bytes, _) = encode(reversible, &[Layer::Psnr(40.0), Layer::Psnr(30.0)]);
        let (alone, _) = encode(reversible, &[Layer::Psnr(40.0)]);
        let score = |b: &[u8], l: u16| psnr(&layers_of(b, l), &px);
        for l in 1..=2 {
            let (got, want) = (score(&bytes, l), score(&alone, 1));
            assert!(
                got > want - 0.5,
                "reversible {reversible}: layer {l} of PSNR 40 then 30 at {got:.2} dB,                  PSNR 40 alone at {want:.2}"
            );
        }
        // A size before a smaller one: its layer takes about its size.
        let (bytes, report) = encode(reversible, &[Layer::Bytes(6000), Layer::Bytes(3000)]);
        let first = report.ends[0];
        assert!(
            (5400..=6000).contains(&first),
            "reversible {reversible}: the first layer ends at {first} of 6000, {} in all",
            bytes.len()
        );
    }
}

/// HT code-blocks under a profile: Rsiz says Part 15 alone, and a CPF
/// marker segment after CAP names the profile as that of the Part 1
/// codestream this one corresponds to (T.814 A.6). The profile's
/// restrictions hold all the same.
#[test]
fn ht_under_a_profile_names_it_in_cpf() {
    let (w, h) = (128u32, 128u32);
    let px = texture(w, h, 3, 5);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for (profile, num) in [(Profile::Zero, 1u8), (Profile::One, 2)] {
        let params = EncodeParams::builder()
            .reversible(true)
            .block_style(BlockStyle::HT)
            .profile(profile)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let siz = segment(&bytes, [0xFF, 0x51]).unwrap();
        assert_eq!(siz[..2], [0x40, 0x00]);
        // SOC, SIZ, CAP, CPF, in that order.
        let cap = 4 + siz.len() + 2;
        assert_eq!(bytes[cap..cap + 4], [0xFF, 0x50, 0, 8]);
        assert_eq!(bytes[cap + 10..cap + 16], [0xFF, 0x59, 0, 4, 0, num + 1]);
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), &[] as &[Warning]);
        assert_eq!(cs.info().corresponding_profile, Some(u32::from(num)));
        assert_eq!(
            crate::probe(&bytes).unwrap().corresponding_profile,
            Some(u32::from(num))
        );
        let (out, ..) = decode_all(&bytes, 0);
        assert_eq!(out, px);
    }
    // With no profile, no CPF.
    let params = EncodeParams::builder()
        .block_style(BlockStyle::HT)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    assert!(segment(&bytes, [0xFF, 0x59]).is_none());
    assert_eq!(crate::probe(&bytes).unwrap().corresponding_profile, None);
    // Profile 0 takes no vertically causal code-blocks, HT or not, nor
    // code-blocks other than 32 or 64 square.
    for b in [
        EncodeParams::builder().block_style(ht(true)),
        EncodeParams::builder()
            .block_style(BlockStyle::HT)
            .code_blocks(16, 16),
    ] {
        let refused = b.profile(Profile::Zero).build().unwrap_err();
        assert!(matches!(refused, crate::Error::InvalidParameter(_)));
    }
}

/// A precinct of many HT code-blocks that its layers include a few at a
/// time, as code-blocks four samples high make one. A precinct's tag tree
/// gives a node the least of its leaves' zero bit-planes when the first of
/// them is coded, so a block a later layer includes must say then how
/// many bit-planes its HT set skips: among its zero bit-planes where one
/// set is written, and as placeholder passes where several may be.
#[test]
fn ht_blocks_a_later_layer_includes_keep_their_tag_trees() {
    let (w, h) = (48u32, 100u32);
    let px = texture(w, h, 3, 3);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for sets in [HtSets::Single, HtSets::Multiple] {
        for last in [Layer::Slope(45.0), Layer::All] {
            for allocation in [TileAllocation::PerTile, TileAllocation::Global] {
                let layers = [
                    Layer::Psnr(24.0),
                    Layer::Psnr(30.0),
                    Layer::Psnr(36.0),
                    last,
                ];
                let params = EncodeParams::builder()
                    .reversible(true)
                    .tile_allocation(allocation)
                    .levels(1)
                    .code_blocks(64, 4)
                    .block_style(ht(true))
                    .ht_sets(sets)
                    .progression(Progression::Pcrl)
                    .layers(&layers)
                    .build()
                    .unwrap();
                let bytes = Encoder::new(params).encode(&image).unwrap();
                let at = format!("{sets:?}, {last:?}, {allocation:?}");
                assert!(bytes.len() < px.len() * 2, "{at}: {} bytes", bytes.len());
                let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
                assert_eq!(cs.warnings(), &[] as &[Warning], "{at}");
                let mut quality = 0.0;
                for l in 1..=4 {
                    let req = request()
                        .layers(l)
                        .components(0..3)
                        .format(PixelFormat::Rgb8);
                    let img = Decoder::new().decode(&cs, &bytes, &req).unwrap();
                    let now = psnr(img.as_u8().unwrap(), &px);
                    assert!(now >= quality, "{at} layer {l}: {now} dB after {quality}");
                    quality = now;
                }
                if last == Layer::All {
                    assert_eq!(decode_all(&bytes, 0).0, px, "{at}");
                } else {
                    assert!(quality > 36.0, "{at}: {quality} dB");
                }
            }
        }
    }
}

/// How many of the HT sets `encoder` coded of its last image have their
/// refinement passes.
fn sets_refined(encoder: &Encoder) -> usize {
    let values = encoder
        .working
        .coded
        .lens
        .chunks(crate::encoder::ht::SET_VALUES);
    values.filter(|v| v[3] > 0).count()
}

/// How many HT sets `encoder` coded of each code-block of its last image.
fn sets_coded(encoder: &Encoder) -> Vec<usize> {
    let coded = &encoder.working.coded;
    let mut starts: Vec<usize> = coded.blocks.iter().map(|b| b.lens as usize).collect();
    starts.sort_unstable();
    starts.push(coded.lens.len());
    let sets = |at: &[usize]| {
        let values = coded.lens[at[0]..at[1]].chunks(crate::encoder::ht::SET_VALUES);
        values.filter(|v| v[1] > 0).count()
    };
    starts.windows(2).map(sets).collect()
}

/// An HT encode of `px` under `builder`'s parameters, every set of its
/// blocks coded, or those near the threshold its estimate expects, or the
/// one set the estimate chooses: its bytes, how many sets it coded of each
/// block, whether it coded them again, and how many of the sets have
/// their refinement passes.
fn coded(
    builder: EncodeParamsBuilder,
    px: &[u8],
    w: u32,
    h: u32,
    sets: &str,
) -> (Vec<u8>, Vec<usize>, u32, usize) {
    let image = ImageRef::new(px, w, h, (w * 3) as usize, 3);
    let mut params = builder.block_style(BlockStyle::HT).build().unwrap();
    params.skip_passes = sets != "every";
    let mut encoder = Encoder::new(params);
    encoder.working.no_trust = sets == "near";
    let bytes = encoder.encode(&image).unwrap();
    let refined = sets_refined(&encoder);
    (
        bytes,
        sets_coded(&encoder),
        encoder.working.recoded,
        refined,
    )
}

/// Under a size, an HT block is coded as the one set its estimate
/// chooses at the threshold the size is expected to come to, rather than
/// as every one, or as each of those near the threshold: the encode lands
/// on its size as coding every set does, and within a few tenths of a
/// decibel of it. The lowest band's blocks alone, one to a component
/// here, are coded as each set down to the threshold. A set is coded
/// without its refinement passes where the next is expected well below
/// the threshold.
#[test]
fn a_block_is_coded_as_the_one_set_its_estimate_chooses() {
    let (w, h) = (768u32, 768u32);
    let px = texture(w, h, 3, 13);
    let raw = u64::from(w * h * 3);
    let quality = |bytes: &[u8]| psnr(&decode_all(bytes, 0).0, &px);
    let total = |sets: &[usize]| sets.iter().sum::<usize>();
    for size in [raw / 24, raw / 8, raw / 3] {
        // In one layer, and in three written with one set to a block,
        // whose last is allocated before the others.
        for layers in [
            vec![Layer::Bytes(size)],
            vec![
                Layer::Bytes(size / 9),
                Layer::Bytes(size / 3),
                Layer::Bytes(size),
            ],
        ] {
            let at = format!("{size} in {} layers", layers.len());
            let encode = |sets| coded(EncodeParams::builder().layers(&layers), &px, w, h, sets);
            let (one, near, every) = (encode("one"), encode("near"), encode("every"));
            assert_eq!(one.2, 0, "{at}");
            assert!(one.1.iter().filter(|&&n| n > 1).count() <= 3, "{at}");
            // Some of the sets with the passes that take a block towards
            // the next, and some without.
            assert!(one.3 > 0 && one.3 < total(&one.1), "{at}: {}", one.3);
            assert!(total(&one.1) < total(&near.1), "{at}");
            assert!(total(&near.1) < total(&every.1), "{at}");
            assert!(one.0.len() as u64 <= size, "{at}");
            assert!(one.0.len() as f64 >= size as f64 * 0.97, "{at}");
            assert!(quality(&one.0) > quality(&every.0) - 0.3, "{at}");
        }
    }
}

/// An estimate that puts the threshold well below where the allocation
/// comes to has chosen sets that take more than the size, and a block
/// coded as one set has no shorter one to fall back to: the blocks are
/// coded again, every set of each, to what coding every set gives. The
/// strokes here are a few large magnitudes among small ones, whose bytes
/// the estimate counts least well. Over several layers the threshold is
/// the one the last came to as its passes were chosen, before the others'.
#[test]
fn an_estimate_far_from_the_allocation_is_not_trusted() {
    let (w, h) = (256u32, 256u32);
    let mut px = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let stroke = (x / 3 + y / 5) % 11 == 0 && (x * 7 + y * 3) % 5 < 2;
            px.extend(
                [if stroke {
                    255
                } else {
                    u32::midpoint(x, y) as u8
                }; 3],
            );
        }
    }
    let size = u64::from(w * h * 3) / 16;
    let quality = |bytes: &[u8]| psnr(&decode_all(bytes, 0).0, &px);
    for layers in [
        vec![Layer::Bytes(size)],
        vec![
            Layer::Bytes(size / 9),
            Layer::Bytes(size / 3),
            Layer::Bytes(size),
        ],
    ] {
        let encode = |sets| coded(EncodeParams::builder().layers(&layers), &px, w, h, sets);
        let (one, every) = (encode("one"), encode("every"));
        let at = layers.len();
        assert_eq!(one.2, 1, "{at} layers");
        assert!(one.1.iter().filter(|&&n| n > 1).count() > 3, "{at} layers");
        assert!(one.0.len() as u64 <= size, "{at} layers");
        assert!(quality(&one.0) > quality(&every.0) - 0.05, "{at} layers");
    }
}

/// Under a quality cap a block's passes end where the cap does, and a
/// size that takes every pass left takes each block to there: the block
/// is coded as the last set its estimate has above the cap, alone, and
/// comes near what coding every set gives it.
#[test]
fn under_a_quality_cap_a_block_is_coded_as_the_set_the_cap_ends_at() {
    let (w, h) = (512u32, 384u32);
    let px = texture(w, h, 3, 21);
    let size = u64::from(w * h * 3);
    let quality = |bytes: &[u8]| psnr(&decode_all(bytes, 0).0, &px);
    for layers in [
        vec![Layer::Bytes(size)],
        vec![
            Layer::Bytes(size / 40),
            Layer::Bytes(size / 10),
            Layer::Bytes(size),
        ],
    ] {
        let capped = || {
            EncodeParams::builder()
                .layers(&layers)
                .quality_cap(Some(4.0))
        };
        let (one, every) = (
            coded(capped(), &px, w, h, "one"),
            coded(capped(), &px, w, h, "every"),
        );
        let at = layers.len();
        assert_eq!(one.2, 0, "{at} layers");
        assert!(one.1.iter().filter(|&&n| n > 1).count() <= 3, "{at} layers");
        assert!(quality(&one.0) > quality(&every.0) - 1.0, "{at} layers");
        assert!(
            (one.0.len() as f64) < every.0.len() as f64 * 1.2,
            "{at} layers"
        );
    }
}

/// The set a block is coded as on trust is the last of its estimated
/// hull at or above the threshold, or the one before where it lies above
/// by less than three eighths of an octave; and the first where none
/// does and it lies near. It is coded with its refinement passes where it
/// is the one before such a choice, or the set after it lies within
/// three eighths of an octave below the threshold, or there is none
/// after it. Without trust the
/// sets are those from two octaves above the threshold to an octave and
/// a half below, each with its passes.
#[test]
fn the_sets_to_code_follow_the_threshold_expected() {
    use crate::encoder::ht::Sets;
    use crate::encoder::window;
    // The cleanup passes of sets 0 to 4, an octave and a half apart.
    let slopes = [40_000u16, 39_616, 39_232, 38_848, 38_464];
    let points = || {
        slopes
            .iter()
            .enumerate()
            .map(|(set, &slope)| (3 * set as u8 + 1, slope))
    };
    let one = |set: u32, refined: bool| {
        Some(Sets {
            first: set,
            last: set,
            refined,
        })
    };
    // Well above the threshold, the last such set alone.
    assert_eq!(window(points(), 39_000, true), one(2, false));
    assert_eq!(window(points(), 39_232 - 96, true), one(2, false));
    // Above it by less than the margin, the set before, with the passes
    // that take the block towards the choice.
    assert_eq!(window(points(), 39_232 - 95, true), one(1, true));
    assert_eq!(window(points(), 39_232, true), one(1, true));
    // The set after the choice within the margin below: the choice, with
    // the passes that take the block towards it.
    assert_eq!(window(points(), 38_848 + 96, true), one(2, true));
    assert_eq!(window(points(), 38_848 + 97, true), one(2, false));
    // The first has none before it.
    assert_eq!(window(points(), 40_000, true), one(0, false));
    // None above: the first where it lies within an octave and a half,
    // with its passes where it lies within the margin.
    assert_eq!(window(points(), 40_000 + 96, true), one(0, true));
    assert_eq!(window(points(), 40_000 + 384, true), one(0, false));
    assert_eq!(window(points(), 40_000 + 385, true), None);
    assert_eq!(window(points().take(0), 39_000, true), None);
    // No threshold takes every point, and the last is the one chosen:
    // with its passes, there being no set after it to say otherwise.
    assert_eq!(window(points(), 1, true), one(4, true));
    // Without trust, each set near the threshold.
    let near = Sets {
        first: 1,
        last: 3,
        refined: true,
    };
    assert_eq!(window(points(), 39_000, false), Some(near));
    assert_eq!(window(points(), 40_000 + 385, false), None);
}

/// A size that takes every pass of every block gives the codestream that
/// no size gives, each HT block coded as its last set alone, where one
/// tile is allocated: the image that coding every set gives. A size the
/// estimate takes for such a one, which is not, is coded again, to what
/// it would have been coded to at first. Over several layers of one set
/// to a block the size is the last layer's, and the codestream the one
/// that a last layer of every pass gives.
#[test]
fn a_size_that_takes_every_pass_codes_each_block_once() {
    let (w, h) = (256u32, 192u32);
    let px = texture(w, h, 3, 5);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for before in [vec![], vec![Layer::Bytes(4000), Layer::Bytes(16_000)]] {
        let params = |last: Layer| {
            let layers: Vec<Layer> = before.iter().copied().chain([last]).collect();
            EncodeParams::builder()
                .block_style(BlockStyle::HT)
                .layers(&layers)
                .build()
                .unwrap()
        };
        let whole = Encoder::new(params(Layer::All)).encode(&image).unwrap();
        let mut again = 0;
        for permille in [2000u64, 1010, 1000, 995, 980, 960, 930, 850] {
            let at = format!("{permille} after {} layers", before.len());
            let size = whole.len() as u64 * permille / 1000;
            let mut encoder = Encoder::new(params(Layer::Bytes(size)));
            let bytes = encoder.encode(&image).unwrap();
            assert!(bytes.len() as u64 <= size, "{at}");
            // The same, with no block coded as its last set alone.
            let mut every = Encoder::new(params(Layer::Bytes(size)));
            every.working.no_fit = true;
            let every = every.encode(&image).unwrap();
            if permille >= 1000 {
                assert_eq!(encoder.working.recoded, 0, "{at}");
                assert_eq!(bytes, whole, "{at}");
                assert_eq!(decode_all(&bytes, 0).0, decode_all(&every, 0).0, "{at}");
            } else {
                assert_eq!(bytes, every, "{at}");
                again += encoder.working.recoded;
            }
        }
        // Some of them the estimate took for sizes that take every pass.
        assert!(again >= 2, "{again} after {} layers", before.len());
    }
}

/// A byte of an HT code-block's MagSgn bit-stream after one of 0xFF with
/// its stuffed bit set breaks T.814 7.1.2: strict mode refuses the
/// codestream, and a lenient decode warns of it and gives the image, the
/// bit dropped as a stuffed bit is.
#[test]
fn a_stuffed_bit_set_in_an_ht_block_fails_strict_mode() {
    let (w, h) = (64u32, 64u32);
    let found = (1..100u32).find_map(|seed| {
        let mut s = seed;
        let px: Vec<u8> = (0..w * h)
            .map(|_| {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (s >> 16) as u8
            })
            .collect();
        let image = ImageRef::new(&px, w, h, w as usize, 1);
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .code_blocks(64, 64)
            .block_style(BlockStyle::HT)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        // The one code-block's cleanup segment ends at EOC, and its MagSgn
        // bytes where its suffix begins: the last 500 of them lie past the
        // headers. A byte after 0xFF of the first sixteen values leaves no
        // marker with its top bit set.
        let end = bytes.len() - 2;
        let prefix = end - 16 * usize::from(bytes[end - 1]) - usize::from(bytes[end - 2] & 15);
        let at = (prefix - 500..prefix - 1).find(|&i| bytes[i - 1] == 0xFF && bytes[i] <= 0x0F)?;
        Some((px, bytes, at))
    });
    let (px, bytes, at) = found.expect("an image of 0xFF among its MagSgn bytes");
    let decode = |bytes: &[u8], mode| {
        let cs = Codestream::parse(bytes, mode)?;
        Decoder::new().decode(&cs, bytes, &DecodeRequest::new())
    };
    let image = decode(&bytes, Mode::Strict).unwrap();
    assert_eq!(image.as_u8().unwrap(), px);
    let mut stuffed = bytes.clone();
    stuffed[at] |= 0x80;
    let warning = Warning::BadHtCodeBlock { tile: 0 };
    assert_eq!(
        decode(&stuffed, Mode::Strict).err(),
        Some(crate::Error::Strict(warning.clone()))
    );
    let image = decode(&stuffed, Mode::Lenient).unwrap();
    assert_eq!(image.warnings(), [warning]);
    assert_eq!(image.as_u8().unwrap(), px);
}
