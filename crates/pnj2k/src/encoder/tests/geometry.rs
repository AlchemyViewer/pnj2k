//! Tiles, tile-parts, offsets, subsampling and planar images.

use super::*;
use crate::Progression;

/// The tile-parts of a codestream, in order: SOT's tile index, tile-part
/// index, tile-part count and length.
fn tile_parts(bytes: &[u8]) -> Vec<(u16, u8, u8, u32)> {
    let mut at = main_header_end(bytes);
    let mut parts = Vec::new();
    while bytes[at..at + 2] == [0xFF, 0x90] {
        let sot = &bytes[at + 4..at + 12];
        let psot = u32::from_be_bytes([sot[2], sot[3], sot[4], sot[5]]);
        parts.push((u16::from_be_bytes([sot[0], sot[1]]), sot[6], sot[7], psot));
        at += psot as usize;
    }
    assert_eq!(bytes[at..], [0xFF, 0xD9], "EOC after the last tile-part");
    parts
}

/// Where the first SOT starts.
fn main_header_end(bytes: &[u8]) -> usize {
    let mut at = 2;
    while bytes[at..at + 2] != [0xFF, 0x90] {
        at += 2 + usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
    }
    at
}

/// Every TLM entry of the main header: tile index and tile-part length.
fn tlm(bytes: &[u8]) -> Vec<(u16, u32)> {
    let mut at = 2;
    let mut out = Vec::new();
    while bytes[at..at + 2] != [0xFF, 0x90] {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if bytes[at..at + 2] == [0xFF, 0x55] {
            let body = &bytes[at + 4..at + 2 + len];
            let st = usize::from(body[1] >> 4 & 3);
            assert_eq!(body[1] >> 6 & 1, 1, "32-bit lengths");
            for e in body[2..].chunks_exact(st + 4) {
                let t = if st == 2 {
                    u16::from_be_bytes([e[0], e[1]])
                } else {
                    u16::from(e[0])
                };
                out.push((
                    t,
                    u32::from_be_bytes([e[st], e[st + 1], e[st + 2], e[st + 3]]),
                ));
            }
        }
        at += 2 + len;
    }
    out
}

#[test]
fn tile_parts_follow_their_index_across_tiles_and_tlm_lists_them() {
    let (w, h) = (64u32, 48u32);
    let px = texture(w, h, 3, 1);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let params = EncodeParams::builder()
        .tiles(Tiles::new(16, 16))
        .tile_parts(TileParts::Layers)
        .layers(&[Layer::Bytes(2000), Layer::Bytes(6000), Layer::All])
        .markers(Markers::TLM)
        .build()
        .unwrap();
    let bytes = Encoder::new(params.clone()).encode(&image).unwrap();
    let parts = tile_parts(&bytes);
    // Every tile's first tile-part, then every second, then every third.
    let want: Vec<(u16, u8, u8)> = (0..3u8)
        .flat_map(|k| (0..12u16).map(move |t| (t, k, 3)))
        .collect();
    let got: Vec<(u16, u8, u8)> = parts.iter().map(|&(t, k, n, _)| (t, k, n)).collect();
    assert_eq!(got, want);
    let listed = tlm(&bytes);
    let actual: Vec<(u16, u32)> = parts.iter().map(|&(t, _, _, l)| (t, l)).collect();
    assert_eq!(listed, actual);
    let (out, ..) = decode_all(&bytes, 0);
    assert!(psnr(&out, &px) > 40.0);
    // Tile by tile, each tile's tile-parts in turn.
    let per_tile = params
        .into_builder()
        .tile_allocation(TileAllocation::PerTile)
        .build()
        .unwrap();
    let bytes = Encoder::new(per_tile).encode(&image).unwrap();
    let parts = tile_parts(&bytes);
    let want: Vec<(u16, u8, u8)> = (0..12u16)
        .flat_map(|t| (0..3u8).map(move |k| (t, k, 3)))
        .collect();
    let got: Vec<(u16, u8, u8)> = parts.iter().map(|&(t, k, n, _)| (t, k, n)).collect();
    assert_eq!(got, want);
    assert_eq!(
        tlm(&bytes),
        parts.iter().map(|&(t, _, _, l)| (t, l)).collect::<Vec<_>>()
    );
}

#[test]
fn tlm_takes_two_byte_tile_indices_past_255_tiles() {
    // 15 by 17 tiles, then 16 by 16: an 8-bit Ttlm runs 0 to 254 (T.800
    // Table A.33), so the 256th tile needs 16 bits.
    for (w, h, st) in [(60u32, 68u32, 1u8), (64, 64, 2)] {
        let px = texture(w, h, 1, 6);
        let image = ImageRef::new(&px, w, h, w as usize, 1);
        let params = EncodeParams::builder()
            .tiles(Tiles::new(4, 4))
            .markers(Markers::TLM)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let at = bytes.windows(2).position(|b| b == [0xFF, 0x55]).unwrap();
        assert_eq!(bytes[at + 5] >> 4 & 3, st, "{w}x{h}");
        let parts = tile_parts(&bytes);
        assert_eq!(parts.len(), (w * h / 16) as usize);
        assert_eq!(
            tlm(&bytes),
            parts.iter().map(|&(t, _, _, l)| (t, l)).collect::<Vec<_>>()
        );
    }
}

#[test]
fn layers_land_on_their_targets_across_tiles() {
    let (w, h) = (256u32, 192u32);
    let px = texture(w, h, 3, 2);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let targets = [2_000u64, 8_000, 30_000];
    let layers: Vec<Layer> = targets.iter().map(|&b| Layer::Bytes(b)).collect();
    let mut enc = Encoder::new(
        EncodeParams::builder()
            .tiles(Tiles::new(64, 64).offset(0, 0))
            .layers(&layers)
            .markers(Markers::PLT)
            .build()
            .unwrap(),
    );
    let bytes = enc.encode(&image).unwrap();
    let report = enc.working.report.clone();
    assert_eq!(*report.ends.last().unwrap() as usize, bytes.len());
    for (&t, &e) in targets.iter().zip(&report.ends) {
        assert!(e <= t, "{e} over {t}");
        assert!(e as f64 >= t as f64 * 0.98, "{e} well under {t}");
    }
    // Decoding fewer layers gives less of the image, every tile alike.
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let mut last = 0.0;
    for l in 1..=3 {
        let req = request()
            .layers(l)
            .format(PixelFormat::from_channels(3, 8).unwrap());
        let img = Decoder::new().decode(&cs, &bytes, &req).unwrap();
        let q = psnr(img.as_u8().unwrap(), &px);
        assert!(q > last, "layer {l}: {q} dB after {last}");
        last = q;
    }
}

#[test]
fn a_tile_by_tile_encode_gives_each_tile_its_share() {
    let (w, h) = (192u32, 128u32);
    let px = texture(w, h, 3, 3);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    // Tiles of 128x128 and 64x128: two shares of two thirds and a third.
    let target = 24_000u64;
    let mut enc = Encoder::new(
        EncodeParams::builder()
            .tiles(Tiles::new(128, 128))
            .tile_allocation(TileAllocation::PerTile)
            .layers(&[Layer::Bytes(target)])
            .build()
            .unwrap(),
    );
    let bytes = enc.encode(&image).unwrap();
    assert!(
        bytes.len() as u64 <= target,
        "{} over {target}",
        bytes.len()
    );
    assert!(
        bytes.len() as f64 >= target as f64 * 0.97,
        "{} well under {target}",
        bytes.len()
    );
    let parts = tile_parts(&bytes);
    let main = main_header_end(&bytes) as f64;
    let available = target as f64 - main - 2.0;
    for (t, share) in [(0u16, 2.0 / 3.0), (1, 1.0 / 3.0)] {
        let got: u32 = parts.iter().filter(|p| p.0 == t).map(|p| p.3).sum();
        let want = available * share;
        assert!(
            (f64::from(got) - want).abs() < want * 0.03,
            "tile {t}: {got} bytes for a share of {want}"
        );
    }
    let (out, ..) = decode_all(&bytes, 0);
    assert!(psnr(&out, &px) > 30.0);
}

/// A tile whose headers and empty packets take more than its area's share
/// of a size, as a small tile's or an edge tile's may, takes what it must,
/// and the tiles after it share what that leaves: every layer of a size
/// ends within it, as when every tile is allocated together, where much
/// smaller layers fit. With PLM and PPM, whose segments the main header
/// gains as each tile is written, as well.
#[test]
fn a_tile_by_tile_encode_takes_what_a_tile_overspends_from_the_rest() {
    // An image, its tiles, the markers and the sizes.
    let none = Markers::NONE;
    let cases = [
        ((520, 260, 3), (256, 256), none, &[5000][..]),
        ((500, 90, 4), (124, 9), none, &[3000]),
        ((500, 90, 4), (124, 9), none, &[2400, 4500, 9000]),
        (
            (300, 200, 3),
            (64, 64),
            Markers::PLM | Markers::PPM,
            &[4000, 9000],
        ),
        (
            (300, 200, 3),
            (64, 64),
            Markers::PLT | Markers::SOP,
            &[3500],
        ),
    ];
    for ((w, h, n), (tw, th), markers, sizes) in cases {
        let px = texture(w, h, n, 21);
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let layers: Vec<Layer> = sizes.iter().map(|&b| Layer::Bytes(b)).collect();
        let params = EncodeParams::builder()
            .tiles(Tiles::new(tw, th))
            .tile_allocation(TileAllocation::PerTile)
            .markers(markers)
            .layers(&layers)
            .build()
            .unwrap();
        let mut enc = Encoder::new(params);
        let bytes = enc.encode(&image).unwrap();
        let ends = enc.working.report.ends.clone();
        let at = format!("{w}x{h}x{n} in {tw}x{th} tiles, {sizes:?}: {ends:?}");
        assert_eq!(*ends.last().unwrap(), bytes.len() as u64, "{at}");
        for (&end, &size) in ends.iter().zip(sizes) {
            assert!(end <= size, "{at}");
        }
        let last = *sizes.last().unwrap();
        assert!(bytes.len() as f64 >= last as f64 * 0.97, "{at}");
        Codestream::parse(&bytes, Mode::Strict).unwrap();
    }
}

/// A planar image's components, and their samples as decoded back.
fn planar_round_trip(
    params: EncodeParams,
    comps: &[ComponentRef<'_>],
    image: Components<'_>,
) -> Vec<Vec<i64>> {
    let bytes = Encoder::new(params).encode_components(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.components().len(), comps.len());
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &request())
        .unwrap();
    planes
        .planes()
        .iter()
        .map(|p| {
            (0..p.height())
                .flat_map(|y| (0..p.width()).map(move |x| (x, y)))
                .map(|(x, y)| p.get(x, y))
                .collect()
        })
        .collect()
}

/// T.800 B.12.1.3 has XRsiz and YRsiz powers of two for each component
/// to use RPCL ("must"), and B.12.1.4 to use PCRL ("shall"): an image a
/// component of which is sampled otherwise is refused them, whether COD
/// or a progression change orders its packets so, and even where every
/// component is sampled alike. The other progressions take it, as RPCL
/// and PCRL take separations that are powers of two, and a COD of RPCL
/// that progression changes override orders no packet.
#[test]
fn rpcl_and_pcrl_take_sample_separations_that_are_powers_of_two() {
    let (width, height) = (24u32, 18u32);
    let a: Vec<u8> = texture(width, height, 1, 27);
    let round_trip = |sep: (u8, u8), only: bool, b: EncodeParamsBuilder| {
        let (w1, h1) = (
            width.div_ceil(u32::from(sep.0)),
            height.div_ceil(u32::from(sep.1)),
        );
        let s: Vec<u8> = (0..w1 * h1).map(|i| (i * 37 % 256) as u8).collect();
        let second = ComponentRef::new(&*s, w1, h1, w1 as usize).subsampling(sep.0, sep.1);
        let comps = if only {
            vec![second]
        } else {
            vec![
                ComponentRef::new(&*a, width, height, width as usize),
                second,
            ]
        };
        let image = Components::new(width, height, &comps);
        let params = b.reversible(true).levels(2).build().unwrap();
        let got = Encoder::new(params.clone())
            .encode_components(&image)
            .map(|_| planar_round_trip(params, &comps, image));
        got.map(|got| {
            let want = s.iter().map(|&v| i64::from(v)).collect::<Vec<_>>();
            assert_eq!(got[comps.len() - 1], want, "{sep:?}");
        })
    };
    let refused = |r: Result<(), Error>| match r {
        Err(Error::InvalidParameter(m)) => assert!(m.contains("T.800 B.12.1.3"), "{m}"),
        other => panic!("{other:?}"),
    };
    let order = |p: Progression| EncodeParams::builder().progression(p);
    let changes = |p: Progression, q: Progression| {
        EncodeParams::builder().progression_changes(&[
            ProgressionChange::new(p, 0..1, 0..2, 1),
            ProgressionChange::new(q, 1..33, 0..2, 1),
        ])
    };
    for sep in [(3, 1), (1, 3), (6, 2)] {
        for p in [Progression::Rpcl, Progression::Pcrl] {
            refused(round_trip(sep, false, order(p)));
            refused(round_trip(sep, true, order(p)));
            refused(round_trip(sep, false, changes(Progression::Lrcp, p)));
        }
        for p in [Progression::Lrcp, Progression::Rlcp, Progression::Cprl] {
            round_trip(sep, false, order(p)).unwrap();
        }
        let overridden =
            changes(Progression::Lrcp, Progression::Cprl).progression(Progression::Rpcl);
        round_trip(sep, false, overridden).unwrap();
    }
    for sep in [(2, 1), (1, 4), (2, 2)] {
        for p in [Progression::Rpcl, Progression::Pcrl] {
            round_trip(sep, false, order(p)).unwrap();
            round_trip(sep, false, changes(Progression::Lrcp, p)).unwrap();
        }
    }
}

#[test]
fn a_planar_image_off_the_origin_round_trips_losslessly() {
    // 12-bit unsigned and 10-bit signed components on a grid from (3, 5),
    // the second sampled every 2 across and 3 down.
    let (x0, y0, width, height) = (3u32, 5u32, 37u32, 29u32);
    let (x1, y1) = (x0 + width, y0 + height);
    let w1 = x1.div_ceil(2) - x0.div_ceil(2);
    let h1 = y1.div_ceil(3) - y0.div_ceil(3);
    let a: Vec<u16> = (0..width * height)
        .map(|i| (i * 97 % 4096) as u16)
        .collect();
    let b: Vec<i32> = (0..w1 * h1).map(|i| (i as i32 * 37) % 1024 - 512).collect();
    let comps = [
        ComponentRef::new(&*a, width, height, width as usize).precision(12, false),
        ComponentRef::new(&*b, w1, h1, w1 as usize)
            .precision(10, true)
            .subsampling(2, 3),
    ];
    let image = Components::new(width, height, &comps).offset(x0, y0);
    for params in [
        EncodeParams::builder().reversible(true).build().unwrap(),
        EncodeParams::builder()
            .reversible(true)
            .tiles(Tiles::new(16, 8).offset(1, 2))
            .levels(3)
            .precincts(&[(3, 3), (4, 4)])
            .progression(Progression::Cprl)
            .build()
            .unwrap(),
    ] {
        let got = planar_round_trip(params, &comps, image);
        assert_eq!(got[0], a.iter().map(|&v| i64::from(v)).collect::<Vec<_>>());
        assert_eq!(got[1], b.iter().map(|&v| i64::from(v)).collect::<Vec<_>>());
    }
}

#[test]
fn an_interleaved_image_off_the_origin_round_trips_and_resizes() {
    let (w, h) = (37u32, 29u32);
    let px = texture(w, h, 4, 2);
    let image = ImageRef::new(&px, w, h, w as usize * 4, 4).offset(3, 5);
    let origin = |bytes: &[u8]| {
        let siz = &Codestream::parse(bytes, Mode::Strict).unwrap().siz;
        (siz.x0, siz.y0, siz.x1, siz.y1)
    };
    for params in [
        EncodeParams::builder().reversible(true).build().unwrap(),
        EncodeParams::builder()
            .reversible(true)
            .tiles(Tiles::new(16, 8).offset(1, 2))
            .levels(3)
            .build()
            .unwrap(),
    ] {
        let bytes = Encoder::new(params).encode(&image).unwrap();
        assert_eq!(origin(&bytes), (3, 5, 40, 34));
        assert_eq!(decode_all(&bytes, 0), (px.clone(), w, h));
    }
    // A resize, and a fill under alpha, keep the origin.
    let params = EncodeParams::builder()
        .reversible(true)
        .resize(20, 15)
        .content(crate::encode::Content::Data)
        .build()
        .unwrap();
    let resized = crate::encode::resize(&image, 20, 15, crate::encode::Content::Data).unwrap();
    let bytes = Encoder::new(params.clone()).encode(&image).unwrap();
    assert_eq!(origin(&bytes), (3, 5, 23, 20));
    assert_eq!(decode_all(&bytes, 0), (resized, 20, 15));
    let filled = params
        .into_builder()
        .fill_transparent(true)
        .build()
        .unwrap();
    let bytes = Encoder::new(filled).encode(&image).unwrap();
    assert_eq!(origin(&bytes), (3, 5, 23, 20));
    // A far corner past the reference grid.
    let err = Encoder::new(EncodeParams::new())
        .encode(&image.offset(u32::MAX - 10, 0))
        .unwrap_err();
    assert!(matches!(err, Error::InvalidParameter(_)), "{err}");
}

/// An image whose far corner is 2^32 - 1 on both axes, the most SIZ holds
/// (T.800 Table A.9), encodes as it was given, interleaved, of 16 bits or
/// planar, over tiles that reach the grid's end; and decodes back without
/// loss in strict mode and in lenient, at every resolution, in fixed and
/// floating point, on one thread and on several alike, and a region that
/// reaches the far corner as the whole decode has it there: a level whose
/// last line is 2^32 - 2 is synthesised line by line as any other. One a
/// point past the end on either axis, or more, is refused by a message
/// that says where it reaches.
#[test]
fn an_image_whose_far_corner_is_2_32_less_1_round_trips_losslessly() {
    let end = u32::MAX;
    let (w, h) = (10u32, 7u32);
    let (x0, y0) = (end - w, end - h);
    let px = texture(w, h, 3, 9);
    let wide: Vec<u16> = px.iter().map(|&v| u16::from(v) << 4).collect();
    // A second component sampled every 3 across and 2 down.
    let (w2, h2) = (
        end.div_ceil(3) - x0.div_ceil(3),
        end.div_ceil(2) - y0.div_ceil(2),
    );
    let sub: Vec<u8> = (0..w2 * h2).map(|i| (i * 37 % 251) as u8).collect();
    let comps = [
        ComponentRef::new(&*px, w, h, w as usize),
        ComponentRef::new(&*sub, w2, h2, w2 as usize).subsampling(3, 2),
    ];
    let stride = (w * 3) as usize;
    let threads = crate::encode::ScopedThreads::new(4);
    let channel = |c: usize, v: &[u16]| -> Vec<i64> {
        v.iter().skip(c).step_by(3).map(|&s| i64::from(s)).collect()
    };
    let px16: Vec<u16> = px.iter().map(|&v| u16::from(v)).collect();
    // The first component of the planar image is the interleaved one's
    // first w by h bytes, row after row.
    let first: Vec<i64> = px[..(w * h) as usize]
        .iter()
        .map(|&v| i64::from(v))
        .collect();
    let want: [Vec<Vec<i64>>; 3] = [
        (0..3).map(|c| channel(c, &px16)).collect(),
        (0..3).map(|c| channel(c, &wide)).collect(),
        vec![first, sub.iter().map(|&v| i64::from(v)).collect()],
    ];
    let samples = |p: &crate::decode::Planes| -> Vec<Vec<i64>> {
        p.planes()
            .iter()
            .map(|q| {
                (0..q.height())
                    .flat_map(|y| (0..q.width()).map(move |x| q.get(x, y)))
                    .collect()
            })
            .collect()
    };
    for (levels, tiles) in [
        (5u8, None),
        (2, Some(Tiles::new(8, 4).offset(x0 - 3, y0 - 1))),
    ] {
        let mut params = EncodeParams::builder().reversible(true).levels(levels);
        if let Some(tiles) = tiles {
            params = params.tiles(tiles);
        }
        let params = params.build().unwrap();
        let at = format!("{levels} levels, {tiles:?}");
        let encodes = [
            Encoder::new(params.clone())
                .encode(&ImageRef::new(&px, w, h, stride, 3).offset(x0, y0)),
            Encoder::new(params.clone()).encode16(
                &ImageRef16::new(&wide, w, h, stride, 3)
                    .precision(12)
                    .offset(x0, y0),
            ),
            Encoder::new(params.clone())
                .encode_components(&Components::new(w, h, &comps).offset(x0, y0)),
        ];
        for (k, (got, want)) in encodes.into_iter().zip(&want).enumerate() {
            let bytes = got.unwrap_or_else(|e| panic!("{at}, image {k}: {e}"));
            for mode in [Mode::Strict, Mode::Lenient] {
                let cs = Codestream::parse(&bytes, mode).unwrap();
                assert_eq!((cs.siz.x0, cs.siz.y0), (x0, y0), "{at}");
                assert_eq!((cs.siz.x1, cs.siz.y1), (end, end), "{at}");
                for reduce in 0..=levels {
                    let req = DecodeRequest::new().reduce(reduce);
                    let one = Decoder::new().decode_planes(&cs, &bytes, &req).unwrap();
                    let many = Decoder::new()
                        .decode_planes(&cs, &bytes, &req.clone().executor(&threads))
                        .unwrap();
                    assert!(one.warnings().is_empty(), "{at}, image {k}");
                    assert_eq!(samples(&one), samples(&many), "{at}, image {k}, {reduce}");
                    if reduce == 0 {
                        assert_eq!(samples(&one), *want, "{at}, image {k}, {mode:?}");
                    }
                    // Pixels, in fixed point and in floating point, of the
                    // images whose components are of one size.
                    for fixed in [false, true].into_iter().filter(|_| k < 2) {
                        let req = DecodeRequest::new()
                            .reduce(reduce)
                            .fixed_point(fixed)
                            .components(0..3)
                            .format(PixelFormat::from_channels(3, 8).unwrap());
                        let one = Decoder::new().decode(&cs, &bytes, &req).unwrap();
                        let many = Decoder::new()
                            .decode(&cs, &bytes, &req.clone().executor(&threads))
                            .unwrap();
                        assert!(one.warnings().is_empty(), "{at}, image {k}");
                        assert!(one.as_u8() == many.as_u8(), "{at}, image {k}, {reduce}");
                        // Regions that reach the grid's far corner, the
                        // whole decode's pixels there: its last rows and
                        // columns, and from the middle on. (At the coarsest
                        // resolutions the image can hold no sample.)
                        let (iw, ih) = (one.width(), one.height());
                        if iw == 0 || ih == 0 {
                            continue;
                        }
                        let whole = one.as_u8().unwrap();
                        for (rx, ry) in [
                            (iw.saturating_sub(3), ih.saturating_sub(2)),
                            (iw / 3, ih / 3),
                        ] {
                            let region = req.clone().region(rx, ry, iw, ih);
                            let part = Decoder::new().decode(&cs, &bytes, &region).unwrap();
                            let (pw, ph) = (part.width(), part.height());
                            assert_eq!((rx + pw, ry + ph), (iw, ih), "{at}, image {k}");
                            let want: Vec<u8> = (ry..ih)
                                .flat_map(|y| {
                                    let at = ((y * iw + rx) * 3) as usize;
                                    whole[at..at + (pw * 3) as usize].to_vec()
                                })
                                .collect();
                            assert!(
                                part.as_u8() == Some(want.as_slice()),
                                "{at}, image {k}, {reduce}"
                            );
                        }
                    }
                }
            }
        }
    }
    // A point past the end, on either axis, or more.
    let comps = [ComponentRef::new(&*px, w, h, w as usize)];
    for (x0, y0) in [(end - w + 1, 0), (0, end - h + 1), (end - 3, end)] {
        let reach = |o: u32, side: u32| u64::from(o) + u64::from(side);
        let want = format!(
            "an image of {w}x{h} from ({x0}, {y0}), reaching {}x{} on the reference grid: at most \
             2^32 - 1 each (T.800 Table A.9)",
            reach(x0, w),
            reach(y0, h)
        );
        let params = || EncodeParams::builder().reversible(true).build().unwrap();
        for got in [
            Encoder::new(params()).encode(&ImageRef::new(&px, w, h, stride, 3).offset(x0, y0)),
            Encoder::new(params())
                .encode16(&ImageRef16::new(&wide, w, h, stride, 3).offset(x0, y0)),
            Encoder::new(params()).encode_components(&Components::new(w, h, &comps).offset(x0, y0)),
        ] {
            match got.unwrap_err() {
                Error::InvalidParameter(m) => assert_eq!(m, want),
                e => panic!("({x0}, {y0}): {e}"),
            }
        }
    }
}

#[test]
fn planar_images_that_do_not_fit_are_refused() {
    let px = [0u8; 64];
    let wide = [0u16; 64];
    let refused = |comps: &[ComponentRef<'_>], params: EncodeParams| {
        Encoder::new(params)
            .encode_components(&Components::new(8, 8, comps))
            .unwrap_err()
    };
    let p = EncodeParams::new;
    // A component the size of another grid.
    let bad = [ComponentRef::new(&px[..], 8, 8, 8).subsampling(2, 1)];
    assert!(matches!(refused(&bad, p()), Error::InvalidParameter(_)));
    // More bits than the samples hold, signed bytes.
    let deep = [ComponentRef::new(&px[..], 8, 8, 8).precision(9, false)];
    assert!(matches!(refused(&deep, p()), Error::InvalidParameter(_)));
    let signed = [ComponentRef::new(&wide[..], 8, 8, 8).precision(12, true)];
    assert!(matches!(refused(&signed, p()), Error::InvalidParameter(_)));
    // A sample past its precision.
    let mut over = wide;
    over[9] = 4096;
    let past = [ComponentRef::new(&over[..], 8, 8, 8).precision(12, false)];
    assert!(matches!(refused(&past, p()), Error::InvalidRequest(_)));
    // A resize or a fill, which take interleaved 8-bit images.
    let fine = [ComponentRef::new(&px[..], 8, 8, 8)];
    assert!(matches!(
        refused(&fine, EncodeParams::builder().resize(4, 4).build().unwrap()),
        Error::InvalidParameter(_)
    ));
    assert!(matches!(
        refused(
            &fine,
            EncodeParams::builder()
                .fill_transparent(true)
                .build()
                .unwrap()
        ),
        Error::InvalidParameter(_)
    ));
    // A short buffer.
    let short = [ComponentRef::new(&px[..60], 8, 8, 8)];
    assert!(matches!(refused(&short, p()), Error::InvalidRequest(_)));
}

#[test]
fn tile_grids_that_miss_the_image_are_refused() {
    let px = texture(32, 32, 1, 4);
    let comps = [ComponentRef::new(&*px, 32, 32, 32)];
    let image = Components::new(32, 32, &comps).offset(10, 10);
    for tiles in [
        // Past the image's origin, or not reaching it.
        Tiles::new(16, 16).offset(11, 0),
        Tiles::new(4, 4).offset(0, 0),
    ] {
        let err = Encoder::new(EncodeParams::builder().tiles(tiles).build().unwrap())
            .encode_components(&image)
            .unwrap_err();
        assert!(
            matches!(err, Error::InvalidParameter(_)),
            "{tiles:?}: {err}"
        );
    }
    // 65,536 tiles of one sample.
    let big = vec![0u8; 256 * 256];
    let comps = [ComponentRef::new(&*big, 256, 256, 256)];
    let err = Encoder::new(
        EncodeParams::builder()
            .tiles(Tiles::new(1, 1))
            .build()
            .unwrap(),
    )
    .encode_components(&Components::new(256, 256, &comps))
    .unwrap_err();
    assert!(matches!(err, Error::InvalidParameter(_)), "{err}");
}

/// SIZ holds three bytes a component after its 38 of length and fields:
/// Ssiz, the sign in bit 7 over the depth less one, then XRsiz and YRsiz
/// (T.800 Tables A.9 and A.11).
#[test]
fn siz_gives_each_component_its_sign_depth_and_separation() {
    let a = [0u8; 16 * 8];
    let b = [-2048i32; 8 * 8];
    let c = [0u16; 16 * 4];
    let comps = [
        ComponentRef::new(&a[..], 16, 8, 16),
        ComponentRef::new(&b[..], 8, 8, 8)
            .precision(12, true)
            .subsampling(2, 1),
        ComponentRef::new(&c[..], 16, 4, 16)
            .precision(16, false)
            .subsampling(1, 2),
    ];
    let params = EncodeParams::builder()
        .reversible(true)
        .colour_transform(Some(false))
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode_components(&Components::new(16, 8, &comps))
        .unwrap();
    assert_eq!(bytes[..4], [0xFF, 0x4F, 0xFF, 0x51]);
    let lsiz = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    assert_eq!(lsiz, 38 + 3 * 3);
    let word =
        |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    // Xsiz, Ysiz, XOsiz, YOsiz.
    assert_eq!([word(8), word(12), word(16), word(20)], [16, 8, 0, 0]);
    assert_eq!(bytes[40..42], [0, 3]);
    assert_eq!(bytes[42..4 + lsiz], [0x07, 1, 1, 0x8B, 2, 1, 0x0F, 1, 2]);
    // The next marker follows the last component.
    assert_eq!(bytes[4 + lsiz], 0xFF);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let c = cs.components()[1];
    assert_eq!((c.precision, c.signed, c.dx, c.dy), (12, true, 2, 1));
}

/// A tile-part's header: the bodies of its marker segments of `code`, and
/// where its packet data starts.
fn tile_part_segments(bytes: &[u8], sot: usize, code: u16) -> (Vec<&[u8]>, usize) {
    let at = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
    let mut found = Vec::new();
    let mut m = sot + 12;
    while at(m) != 0xFF93 {
        let len = usize::from(at(m + 2));
        if at(m) == code {
            found.push(&bytes[m + 4..m + 2 + len]);
        }
        m += 2 + len;
    }
    (found, m + 2)
}

/// The packet lengths a tile-part's PLT marker segments list, in the
/// order of their index: seven bits a byte from the most significant, the
/// high bit set on all but a length's last (T.800 Table A.36). Also
/// whether any length took more than a byte.
fn plt_lengths(segments: &[&[u8]]) -> (Vec<u64>, bool) {
    let mut ordered = segments.to_vec();
    ordered.sort_by_key(|s| s[0]);
    let (mut lengths, mut long) = (Vec::new(), false);
    let mut length = 0u64;
    for &b in ordered.iter().flat_map(|s| &s[1..]) {
        length = length << 7 | u64::from(b & 0x7F);
        if b & 0x80 == 0 {
            lengths.push(length);
            length = 0;
        } else {
            long = true;
        }
    }
    assert_eq!(length, 0, "the last length is whole");
    (lengths, long)
}

/// PLT lists the length of each packet of its tile-part, which counts the
/// packet's header where the packet holds it and not where a PPT does
/// (T.800 A.7.3).
#[test]
fn plt_lengths_are_the_packets_of_their_tile_part() {
    let (w, h) = (128u32, 96u32);
    let px = texture(w, h, 3, 7);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    // Every pass in one layer, so that packing headers changes no packet.
    let base = EncodeParams::builder()
        .reversible(true)
        .layers(&[Layer::All])
        .tiles(Tiles::new(64, 64));
    // Each tile-part's packet lengths, its packet data's length and its
    // packed headers'.
    let measure = |markers: Markers| {
        let bytes = Encoder::new(base.clone().markers(markers).build().unwrap())
            .encode(&image)
            .unwrap();
        Codestream::parse(&bytes, Mode::Strict).unwrap();
        let mut sot = main_header_end(&bytes);
        let mut parts = Vec::new();
        let mut any_long = false;
        for &(.., psot) in &tile_parts(&bytes) {
            let (plt, data) = tile_part_segments(&bytes, sot, 0xFF58);
            let (ppt, _) = tile_part_segments(&bytes, sot, 0xFF61);
            let (lengths, long) = plt_lengths(&plt);
            any_long |= long;
            let packed: usize = ppt.iter().map(|s| s.len() - 1).sum();
            parts.push((lengths, (sot + psot as usize - data) as u64, packed as u64));
            sot += psot as usize;
        }
        assert!(any_long, "a packet of 128 bytes or more");
        parts
    };
    let inline = measure(Markers::PLT);
    let packed = measure(Markers::PLT | Markers::PPT);
    assert_eq!(inline.len(), 4);
    for (t, (a, b)) in inline.iter().zip(&packed).enumerate() {
        // Six resolutions of three components.
        assert_eq!((a.0.len(), b.0.len()), (18, 18), "tile {t}");
        assert_eq!(a.0.iter().sum::<u64>(), a.1, "tile {t}");
        assert_eq!(a.2, 0);
        assert_eq!(b.0.iter().sum::<u64>(), b.1, "tile {t}, headers in PPT");
        // The headers a PPT holds are what its packets' lengths lose.
        assert!(b.2 > 0);
        assert_eq!(a.1, b.1 + b.2, "tile {t}");
        assert!(a.0.iter().zip(&b.0).all(|(a, b)| a > b), "tile {t}");
    }
}

/// The packet lengths the main header's PLM marker segments list, a list
/// for each tile-part in the order the codestream holds them (T.800
/// A.7.2): the segments' bodies after Zplm joined in its order, each
/// tile-part's Nplm and as many bytes of lengths in Table A.36's form, a
/// run of which may go on into the next segment; every segment ends with a
/// whole length.
fn plm_lengths(bytes: &[u8]) -> Vec<Vec<u64>> {
    let at = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
    let mut segments = Vec::new();
    let mut m = 2;
    while at(m) != 0xFF90 {
        let len = usize::from(at(m + 2));
        if at(m) == 0xFF57 {
            segments.push(&bytes[m + 4..m + 2 + len]);
        }
        m += 2 + len;
    }
    segments.sort_by_key(|s| s[0]);
    let zplm: Vec<usize> = segments.iter().map(|s| usize::from(s[0])).collect();
    assert_eq!(zplm, (0..segments.len()).collect::<Vec<_>>(), "Zplm");
    let (mut parts, mut left, mut length) = (Vec::new(), 0, 0u64);
    for segment in &segments {
        for &b in &segment[1..] {
            if left == 0 {
                assert_eq!(length, 0, "a tile-part's lengths end whole");
                left = usize::from(b);
                parts.push(Vec::new());
                continue;
            }
            left -= 1;
            length = length << 7 | u64::from(b & 0x7F);
            if b & 0x80 == 0 {
                parts.last_mut().unwrap().push(length);
                length = 0;
            }
        }
        assert_eq!(length, 0, "a PLM segment ends with a whole length");
    }
    assert_eq!(left, 0, "the last tile-part's Nplm bytes are all there");
    parts
}

/// Each tile-part's tile, where its SOT is and its packet data, in the
/// order the codestream holds them.
fn tile_part_data(bytes: &[u8]) -> Vec<(u16, usize, std::ops::Range<usize>)> {
    let mut sot = main_header_end(bytes);
    let mut data = Vec::new();
    for &(tile, .., psot) in &tile_parts(bytes) {
        let (_, start) = tile_part_segments(bytes, sot, 0xFF57);
        data.push((tile, sot, start..sot + psot as usize));
        sot += psot as usize;
    }
    data
}

/// PLM lists the length of each packet of each tile-part, in the order the
/// codestream holds the tile-parts, which counts the packet's header where
/// the packet holds it and not where PPM or PPT does (T.800 A.7.2).
///
/// Where SOP marker segments begin the packets, numbered through each tile
/// from 0 (A.8.1), each length is held to the packet it describes: walking
/// a tile-part's data by its lengths meets an SOP of the next number at
/// each step, and the data's end at the last. An encode without them, its
/// layers met by PSNR or every pass, which bytes do not move, holds the
/// same packets less their SOP: its tile-parts' data is the other's with
/// them cut out, and its lengths the other's less their six bytes. Over
/// one tile and twelve, each tile-part split, both allocations, the five
/// progressions, PPM, PPT, PLT, TLM and EPH; and, walked by SOP alone,
/// layers of a size, where PLM's own bytes move what the layers take.
#[test]
fn plm_lengths_are_the_packets_of_each_tile_part() {
    let (w, h) = (100u32, 70u32);
    let px = texture(w, h, 3, 41);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let progressions = [
        Progression::Lrcp,
        Progression::Rlcp,
        Progression::Rpcl,
        Progression::Pcrl,
        Progression::Cprl,
    ];
    let encode = |params: &EncodeParamsBuilder, markers: Markers| {
        let bytes = Encoder::new(params.clone().markers(markers).build().unwrap())
            .encode(&image)
            .unwrap();
        Codestream::parse(&bytes, Mode::Strict).unwrap();
        bytes
    };
    // Walks a codestream of SOP by its PLM, giving each tile-part's data
    // with its SOP cut out, and its lengths.
    let walk = |bytes: &[u8], at: &str, tiles: usize| {
        let lengths = plm_lengths(bytes);
        let data = tile_part_data(bytes);
        assert_eq!(lengths.len(), data.len(), "{at}");
        let mut nsop = vec![0u16; tiles];
        let mut cut = Vec::new();
        for (k, ((tile, sot, range), lens)) in data.iter().zip(&lengths).enumerate() {
            let n = &mut nsop[usize::from(*tile)];
            let mut pos = range.start;
            let mut without = Vec::new();
            for (j, &l) in lens.iter().enumerate() {
                let sop = [0xFF, 0x91, 0, 4, (*n >> 8) as u8, *n as u8];
                assert_eq!(
                    bytes.get(pos..pos + 6),
                    Some(&sop[..]),
                    "{at}: tile-part {k}, packet {j}"
                );
                *n += 1;
                let end = pos + l as usize;
                assert!(end <= range.end, "{at}: tile-part {k}, packet {j}");
                without.extend_from_slice(&bytes[pos + 6..end]);
                pos = end;
            }
            assert_eq!(pos, range.end, "{at}: tile-part {k}");
            // PLT, where it is there too, lists the same.
            let (plt, _) = tile_part_segments(bytes, *sot, 0xFF58);
            if !plt.is_empty() {
                assert_eq!(plt_lengths(&plt).0, *lens, "{at}: tile-part {k}");
            }
            cut.push(without);
        }
        // Three layers, four resolutions and three components a tile, each
        // resolution of every tile one precinct.
        assert!(nsop.iter().all(|&n| n == 3 * 4 * 3), "{at}: {nsop:?}");
        (cut, lengths)
    };
    let splits = [
        TileParts::One,
        TileParts::Resolutions,
        TileParts::Layers,
        TileParts::Components,
    ];
    let markers = [
        Markers::NONE,
        Markers::PPM,
        Markers::PPT,
        Markers::PLT | Markers::EPH,
        Markers::TLM | Markers::EPH,
        Markers::PPM | Markers::EPH,
    ];
    for tiles in [None, Some(Tiles::new(32, 32))] {
        let count = if tiles.is_some() { 12 } else { 1 };
        for (s, &split) in splits.iter().enumerate() {
            for (i, &extra) in markers.iter().enumerate() {
                let allocation = if (s + i) % 2 == 0 {
                    TileAllocation::Global
                } else {
                    TileAllocation::PerTile
                };
                let mut params = EncodeParams::builder()
                    .levels(3)
                    .layers(&[Layer::Psnr(30.0), Layer::Psnr(38.0), Layer::All])
                    .tile_parts(split)
                    .tile_allocation(allocation)
                    .progression(progressions[(s + i) % 5]);
                if let Some(tiles) = tiles {
                    params = params.tiles(tiles);
                }
                let at = format!("{tiles:?}, {split:?}, {allocation:?}, {extra:?}");
                let markers = Markers::PLM | extra;
                let with = encode(&params, markers | Markers::SOP);
                let (cut, lengths) = walk(&with, &at, count);
                let bytes = encode(&params, markers);
                let plain = plm_lengths(&bytes);
                let less: Vec<Vec<u64>> = lengths
                    .iter()
                    .map(|lens| lens.iter().map(|l| l - 6).collect())
                    .collect();
                assert_eq!(plain, less, "{at}");
                let data = tile_part_data(&bytes);
                assert_eq!(data.len(), cut.len(), "{at}");
                for (k, ((.., range), cut)) in data.iter().zip(&cut).enumerate() {
                    assert!(bytes[range.clone()] == cut[..], "{at}: tile-part {k}");
                }
            }
        }
    }
    // Layers of a size, which the bytes of PLM, and of PPM, move.
    for (markers, allocation) in [
        (Markers::PLM | Markers::PPM, TileAllocation::PerTile),
        (Markers::PLM | Markers::EPH, TileAllocation::Global),
        (Markers::PLM | Markers::PLT, TileAllocation::PerTile),
    ] {
        let params = EncodeParams::builder()
            .levels(3)
            .layers(&[Layer::Bytes(2500), Layer::Bytes(6000), Layer::Bytes(12_000)])
            .tiles(Tiles::new(32, 32))
            .tile_parts(TileParts::Layers)
            .tile_allocation(allocation);
        let at = format!("{markers:?}, {allocation:?}, sizes");
        walk(&encode(&params, markers | Markers::SOP), &at, 12);
    }
}

/// Zppt counts a PPT segment among those of its own tile-part header
/// (T.800 A.7.5), so every header's first is 0, whichever of its tile's
/// tile-parts it is. The decoder orders a tile's packed headers by their
/// tile-parts and then by the index, so it also reads one counted through
/// the tile, as earlier versions of this encoder wrote them.
#[test]
fn ppt_indices_begin_again_in_each_tile_part_header() {
    let (w, h) = (96u32, 80u32);
    let px = texture(w, h, 1, 13);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    for tiles in [None, Some(Tiles::new(48, 40))] {
        let mut params = EncodeParams::builder()
            .reversible(true)
            .levels(2)
            .layers(&[Layer::Bytes(900), Layer::All])
            .progression(Progression::Rlcp)
            .tile_parts(TileParts::Resolutions)
            .markers(Markers::PPT);
        if let Some(tiles) = tiles {
            params = params.tiles(tiles);
        }
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap();
        let at = format!("tiles {tiles:?}");
        // Every tile-part header holds its one PPT segment, indexed 0;
        // where each index byte lies, and its tile.
        let mut sot = main_header_end(&bytes);
        let mut indices = Vec::new();
        let parts = tile_parts(&bytes);
        assert_eq!(parts.len(), 3 * tiles.map_or(1, |_| 4), "{at}");
        for &(tile, part, _, psot) in &parts {
            let (ppt, _) = tile_part_segments(&bytes, sot, 0xFF61);
            assert_eq!(ppt.len(), 1, "{at}: tile {tile} part {part}");
            assert_eq!(ppt[0][0], 0, "{at}: tile {tile} part {part}");
            indices.push((ppt[0].as_ptr() as usize - bytes.as_ptr() as usize, part));
            sot += psot as usize;
        }
        assert_eq!(decode_in(&bytes, 0, Mode::Strict).0, px, "{at}");
        // Counted through the tile instead: each tile-part's index its
        // own number, in order within every header all the same.
        let mut through = bytes.clone();
        for &(i, part) in &indices {
            through[i] = part;
        }
        assert_ne!(through, bytes);
        assert_eq!(decode_in(&through, 0, Mode::Strict).0, px, "{at}");
    }
}
