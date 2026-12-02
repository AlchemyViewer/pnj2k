//! Regions of interest by maxshift (T.800 Annex H).

use super::*;

/// Each RGN segment of the main header: its component and shift.
fn rgn(bytes: &[u8]) -> Vec<(u8, u8)> {
    let mut at = 2;
    let mut out = Vec::new();
    while bytes[at..at + 2] != [0xFF, 0x90] {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if bytes[at..at + 2] == [0xFF, 0x5E] {
            let body = &bytes[at + 4..at + 2 + len];
            assert_eq!(body[1], 0, "maxshift");
            out.push((body[0], body[2]));
        }
        at += 2 + len;
    }
    out
}

/// The PSNR of `px`'s pixels inside, or outside, the rectangle `r`.
fn psnr_where(
    out: &[u8],
    px: &[u8],
    w: u32,
    n: usize,
    r: (u32, u32, u32, u32),
    inside: bool,
) -> f64 {
    let (mut sum, mut count) = (0.0, 0usize);
    for (i, (&a, &b)) in out.iter().zip(px).enumerate() {
        let p = (i / n) as u32;
        let (x, y) = (p % w, p / w);
        let within = x >= r.0 && y >= r.1 && x < r.0 + r.2 && y < r.1 + r.3;
        if within == inside {
            let d = f64::from(a) - f64::from(b);
            sum += d * d;
            count += 1;
        }
    }
    10.0 * (255.0 * 255.0 / (sum / count as f64).max(1e-9)).log10()
}

#[test]
fn a_region_of_interest_comes_first_and_decodes_whole() {
    let (w, h) = (192u32, 160u32);
    let px = texture(w, h, 3, 21);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let r = (64, 48, 48, 40);
    let roi = Roi::new().rect(r.0, r.1, r.2, r.3);
    // Losslessly, every sample back.
    let lossless = EncodeParams::builder()
        .reversible(true)
        .roi(roi.clone())
        .build()
        .unwrap();
    let bytes = Encoder::new(lossless).encode(&image).unwrap();
    let shifts = rgn(&bytes);
    assert_eq!(shifts.len(), 3, "{shifts:?}");
    assert!(shifts.iter().all(|&(_, s)| s > 0));
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);
    // A region off the image shifts nothing.
    let off = EncodeParams::builder()
        .reversible(true)
        .roi(Roi::new().rect(w, 0, 10, 10))
        .build()
        .unwrap();
    let plain = Encoder::new(EncodeParams::builder().reversible(true).build().unwrap())
        .encode(&image)
        .unwrap();
    assert_eq!(Encoder::new(off).encode(&image).unwrap(), plain);
    // At a small budget the region takes it first.
    let budget = [Layer::Bytes(6_000)];
    let with = Encoder::new(
        EncodeParams::builder()
            .layers(&budget)
            .roi(roi)
            .build()
            .unwrap(),
    )
    .encode(&image)
    .unwrap();
    let without = Encoder::new(EncodeParams::builder().layers(&budget).build().unwrap())
        .encode(&image)
        .unwrap();
    let (a, ..) = decode_all(&with, 0);
    let (b, ..) = decode_all(&without, 0);
    let (inside, outside) = (
        psnr_where(&a, &px, w, 3, r, true),
        psnr_where(&a, &px, w, 3, r, false),
    );
    let plain = psnr_where(&b, &px, w, 3, r, true);
    assert!(
        inside > plain + 5.0,
        "region {inside} dB with it, {plain} dB without"
    );
    assert!(
        inside > outside + 10.0,
        "region {inside} dB, background {outside} dB"
    );
}

#[test]
fn a_region_by_mask_on_some_components_off_the_origin() {
    // A planar image from (5, 3), tiled, the region a disc, on component 1
    // alone.
    let (x0, y0, w, h) = (5u32, 3u32, 90u32, 70u32);
    let a: Vec<u8> = texture(w, h, 1, 22);
    let b: Vec<u8> = texture(w, h, 1, 23);
    let comps = [
        ComponentRef::new(&*a, w, h, w as usize),
        ComponentRef::new(&*b, w, h, w as usize),
    ];
    let image = Components::new(w, h, &comps).offset(x0, y0);
    let disc: Vec<bool> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as i32 - 45, (i / w) as i32 - 35);
            x * x + y * y < 20 * 20
        })
        .collect();
    let roi = Roi::new().mask(w, h, disc).components(&[1]);
    let params = EncodeParams::builder()
        .reversible(true)
        .tiles(Tiles::new(32, 32).offset(1, 1))
        .colour_transform(Some(false))
        .roi(roi)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode_components(&image).unwrap();
    let shifts = rgn(&bytes);
    assert_eq!(shifts.len(), 1);
    assert_eq!(shifts[0].0, 1);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &request())
        .unwrap();
    for (k, want) in [&a, &b].into_iter().enumerate() {
        let p = &planes.planes()[k];
        for (i, &v) in want.iter().enumerate() {
            let i = i as u32;
            assert_eq!(
                p.get(i % w, i / w),
                i64::from(v),
                "component {k} sample {i}"
            );
        }
    }
}

#[test]
fn a_region_of_interest_keeps_to_profile_0() {
    let (w, h) = (128u32, 128u32);
    let px = texture(w, h, 1, 24);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    let params = EncodeParams::builder()
        .profile(Profile::Zero)
        .roi(Roi::new().rect(10, 10, 30, 30))
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let shifts = rgn(&bytes);
    assert!(shifts[0].1 <= 37);
    // Strict mode checks Table A.45, the shift included.
    let (out, ..) = decode_all(&bytes, 0);
    assert!(psnr(&out, &px) > 40.0);
    // A region on a component the image lacks, and a mask of another size.
    let refused = |roi: Roi| {
        matches!(
            Encoder::new(EncodeParams::builder().roi(roi).build().unwrap()).encode(&image),
            Err(Error::InvalidParameter(_))
        )
    };
    assert!(refused(Roi::new().rect(0, 0, 4, 4).components(&[1])));
    assert!(refused(Roi::new().mask(4, 4, vec![true; 16])));
}

/// An HTJ2K codestream holds SPrgn to 37 whatever its profile (T.814
/// A.5), where Part 1's own allows 255: a shift past 37 is refused once
/// any component's code-blocks are HT ones, the region's among them or
/// not. Here signed 38-bit samples, with no decomposition level, are
/// their own coefficients: a background of 37 bit-planes takes a shift of
/// 38, and one of 36 a shift of 37.
#[test]
fn an_htj2k_codestream_holds_the_shift_to_37() {
    let (w, h) = (16u32, 16u32);
    let samples = |top: u32| -> Vec<i64> {
        (0..i64::from(w * h))
            .map(|i| {
                let (x, y) = (i % i64::from(w), i / i64::from(w));
                if x < 4 && y < 4 {
                    // The region's: small, so that shifted they fit.
                    i % 200 - 100
                } else {
                    let big = (1i64 << top) - 1 - i;
                    if i % 2 == 0 { big } else { -big }
                }
            })
            .collect()
    };
    let grey: Vec<u8> = texture(w, h, 1, 26);
    let encode = |top: u32, style: BlockStyle, other: Option<BlockStyle>| {
        let deep = samples(top);
        let mut comps = vec![ComponentRef::new(&*deep, w, h, w as usize).precision(38, true)];
        let mut b = EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .colour_transform(Some(false))
            .block_style(style)
            .roi(Roi::new().rect(0, 0, 4, 4).components(&[0]));
        if let Some(other) = other {
            comps.push(ComponentRef::new(&*grey, w, h, w as usize));
            b = b.component(1, ComponentParams::new().block_style(other));
        }
        let bytes =
            Encoder::new(b.build().unwrap()).encode_components(&Components::new(w, h, &comps));
        bytes.map(|bytes| (bytes, deep))
    };
    let at_37 = |r: Result<(Vec<u8>, Vec<i64>), Error>| match r {
        Err(Error::InvalidParameter(m)) => assert!(m.contains("T.814 A.5"), "{m}"),
        Ok(_) => panic!("a shift of 38 in an HTJ2K codestream"),
        Err(e) => panic!("{e}"),
    };
    // HT code-blocks alone, and HT ones in another component than the
    // region's.
    at_37(encode(37, BlockStyle::HT, None));
    at_37(encode(37, BlockStyle::NONE, Some(BlockStyle::HT)));
    // Part 1's code-blocks alone take the shift of 38.
    let (bytes, _) = encode(37, BlockStyle::NONE, Some(BlockStyle::NONE)).unwrap();
    assert_eq!(rgn(&bytes), [(0, 38)]);
    // A shift of 37 is taken, and decodes exactly.
    for other in [None, Some(BlockStyle::NONE)] {
        let (bytes, deep) = encode(36, BlockStyle::HT, other).unwrap();
        assert_eq!(rgn(&bytes), [(0, 37)], "{other:?}");
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &request())
            .unwrap();
        let p = &planes.planes()[0];
        for (i, &v) in deep.iter().enumerate() {
            assert_eq!(p.get(i as u32 % w, i as u32 / w), v, "sample {i}");
        }
    }
}

/// An HT code-block in one layer is written with one HT set, the sets
/// before it counted with its zero bit-planes: its packet adds three
/// passes at most, however deep the set lies. Here a region shifts 30-bit
/// samples' blocks past 55 bit-planes, and every one decodes exactly.
#[test]
fn a_deep_ht_block_in_one_layer_holds_every_bit_plane() {
    let (w, h) = (40u32, 24u32);
    let samples: Vec<i32> = texture(w, h, 1, 25)
        .into_iter()
        .enumerate()
        .map(|(i, v)| i32::from(v) << 22 | (i as i32 * 40_503) & 0x3F_FFFF)
        .collect();
    let comps = [ComponentRef::new(&*samples, w, h, w as usize).precision(30, false)];
    let image = Components::new(w, h, &comps);
    let params = EncodeParams::builder()
        .reversible(true)
        .levels(1)
        .code_blocks(8, 8)
        .block_style(BlockStyle::HT)
        .roi(Roi::new().rect(0, 0, 3, 3))
        .build()
        .unwrap();
    let mut enc = Encoder::new(params);
    let bytes = enc.encode_components(&image).unwrap();
    let deepest = enc.working.coded.blocks.iter().map(|b| b.planes).max();
    assert!(deepest >= Some(56), "{deepest:?} bit-planes");
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &request())
        .unwrap();
    let p = &planes.planes()[0];
    for (i, &v) in samples.iter().enumerate() {
        assert_eq!(
            p.get(i as u32 % w, i as u32 / w),
            i64::from(v),
            "sample {i}"
        );
    }
}

#[test]
fn a_packet_adds_at_most_164_passes_to_a_block() {
    // 30-bit samples, a region shifting the deepest blocks past 55
    // bit-planes: more passes than one packet adds.
    let (w, h) = (40u32, 24u32);
    let samples: Vec<i32> = texture(w, h, 1, 25)
        .into_iter()
        .enumerate()
        .map(|(i, v)| i32::from(v) << 22 | (i as i32 * 40_503) & 0x3F_FFFF)
        .collect();
    let comps = [ComponentRef::new(&*samples, w, h, w as usize).precision(30, false)];
    let image = Components::new(w, h, &comps);
    let params = |layers: &[Layer]| {
        EncodeParams::builder()
            .reversible(true)
            .levels(1)
            .code_blocks(8, 8)
            .markers(Markers::EPH)
            .layers(layers)
            .roi(Roi::new().rect(0, 0, 3, 3))
            .build()
            .unwrap()
    };
    // One layer of every pass cannot hold them.
    let err = Encoder::new(params(&[Layer::All]))
        .encode_components(&image)
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidParameter(ref m) if m.contains("Table B.4")),
        "{err}"
    );
    // One layer of some passes holds no more than it can; two of every
    // pass hold all of them.
    for layers in [
        &[Layer::Bytes(4_000)][..],
        &[Layer::Bytes(1_500), Layer::All],
    ] {
        let bytes = Encoder::new(params(layers))
            .encode_components(&image)
            .unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &request())
            .unwrap();
        if layers.len() == 2 {
            let p = &planes.planes()[0];
            for (i, &v) in samples.iter().enumerate() {
                assert_eq!(
                    p.get(i as u32 % w, i as u32 / w),
                    i64::from(v),
                    "sample {i}"
                );
            }
        }
    }
}
