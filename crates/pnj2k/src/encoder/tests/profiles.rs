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
    let zero = EncodeParams::builder()
        .profile(Profile::Zero)
        .code_blocks(32, 32)
        .block_style(BlockStyle::TERMINATE_ALL | BlockStyle::SEGMENTATION | BlockStyle::PREDICTABLE)
        .precincts(&[(7, 7)])
        .build()
        .unwrap();
    for params in [
        zero.clone(),
        zero.clone()
            .into_builder()
            .tiles(Tiles::new(128, 128))
            .tile_parts(TileParts::Layers)
            .build()
            .unwrap(),
        EncodeParams::builder()
            .profile(Profile::One)
            .tiles(Tiles::new(96, 96))
            .build()
            .unwrap(),
        EncodeParams::builder()
            .profile(Profile::One)
            .markers(Markers::PPM)
            .build()
            .unwrap(),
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

/// What the parameters break alone is refused when they are built, and what
/// they break with the image when it is encoded.
#[test]
fn what_breaks_a_profile_is_refused() {
    let (w, h) = (256u32, 256u32);
    let px = texture(w, h, 1, 17);
    let image = ImageRef::new(&px, w, h, w as usize, 1);
    let zero = || EncodeParams::builder().profile(Profile::Zero);
    let one = || EncodeParams::builder().profile(Profile::One);
    // Each with the profile and the restriction its refusal names, and
    // whether the parameters tell alone.
    for (profile, alone, what, params) in [
        (0, false, "tiles of 64x64", zero().tiles(Tiles::new(64, 64))),
        (0, true, "code-blocks of 64x32", zero().code_blocks(64, 32)),
        (0, true, "code-blocks of 16x16", zero().code_blocks(16, 16)),
        (
            0,
            true,
            "bypass, reset or vertically causal",
            zero().block_style(BlockStyle::BYPASS),
        ),
        (
            0,
            true,
            "bypass, reset or vertically causal",
            zero().block_style(BlockStyle::RESET),
        ),
        (
            0,
            true,
            "bypass, reset or vertically causal",
            zero().block_style(BlockStyle::VERTICALLY_CAUSAL),
        ),
        (
            0,
            true,
            "packed packet headers",
            zero().markers(Markers::PPT),
        ),
        (
            0,
            true,
            "packed packet headers",
            zero().markers(Markers::PPM),
        ),
        (0, false, "lowest resolution of 256x256", zero().levels(0)),
        (0, false, "precincts", zero().precincts(&[(6, 6)])),
        (
            0,
            true,
            "first progression change",
            zero().progression_changes(&[ProgressionChange::new(
                Progression::Rpcl,
                1..33,
                0..1,
                1,
            )]),
        ),
        (1, true, "code-blocks of 128x32", one().code_blocks(128, 32)),
        (
            1,
            false,
            "tiles of 64x128",
            one().tiles(Tiles::new(64, 128)),
        ),
        (
            1,
            false,
            "lowest resolution of component 0, 256x256",
            one().levels(0),
        ),
    ] {
        let built = params.build();
        assert_eq!(built.is_err(), alone, "{what}");
        let err = built
            .and_then(|params| Encoder::new(params).encode(&image))
            .unwrap_err();
        match err {
            Error::InvalidParameter(m) => {
                assert!(
                    m.starts_with(&format!("Profile {profile}: ")),
                    "{what}: {m}"
                );
                assert!(m.contains(what), "{what}: {m}");
                assert!(m.contains("Table A.45"), "{what}: {m}");
            }
            e => panic!("{what}: {e}"),
        }
    }
    // Off the origin, and subsampled past 4.
    let a = vec![0u8; 64 * 64];
    let b = [0u8; 8 * 8];
    let comps = [
        ComponentRef::new(&*a, 64, 64, 64),
        ComponentRef::new(&b[..], 8, 8, 8).subsampling(8, 8),
    ];
    let err = Encoder::new(zero().build().unwrap())
        .encode(&Components::new(64, 64, &comps))
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidParameter(ref m) if m.contains("sampled")),
        "{err}"
    );
    let comps = [ComponentRef::new(&*a, 64, 64, 64)];
    let err = Encoder::new(zero().build().unwrap())
        .encode(&Components::new(64, 64, &comps).offset(1, 0))
        .unwrap_err();
    assert!(
        matches!(err, Error::InvalidParameter(ref m) if m.contains("origin")),
        "{err}"
    );
}

/// Profile 1's tiles are square and at most 1024 times the finest sample
/// separation a side, or one tile for the image (T.800 Table A.45): tiles
/// of 2048 hold components sampled every 2, and none sampled every 1.
#[test]
fn profile_1_bounds_its_tiles_by_the_finest_sample_separation() {
    // Two tiles of 2048 across a grid of 2049 by 4, 128 at their lowest
    // resolution.
    let params = EncodeParams::builder()
        .profile(Profile::One)
        .reversible(true)
        .tiles(Tiles::new(2048, 2048))
        .levels(4)
        .build()
        .unwrap();
    let full = vec![0u8; 2049 * 4];
    let half = vec![0u8; 1025 * 4];
    let every = |dx: u8, dy: u8| {
        let (w, h) = (2049u32.div_ceil(dx.into()), 4u32.div_ceil(dy.into()));
        let samples = if dx == 1 { &full } else { &half };
        ComponentRef::new(&samples[..(w * h) as usize], w, h, w as usize).subsampling(dx, dy)
    };
    let encode = |comps: &[ComponentRef<'_>]| {
        Encoder::new(params.clone()).encode(&Components::new(2049, 4, comps))
    };
    let bytes = encode(&[every(2, 2), every(2, 4)]).unwrap();
    assert_eq!(rsiz(&bytes), 2);
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!((cs.info().tile_width, cs.info().tiles), (2048, 2));
    for comps in [
        &[every(1, 1)][..],
        &[every(2, 2), every(1, 2)],
        &[every(2, 1)],
    ] {
        match encode(comps).unwrap_err() {
            Error::InvalidParameter(m) => {
                assert!(m.starts_with("Profile 1: tiles of 2048x2048"), "{m}");
            }
            e => panic!("{e}"),
        }
    }
    // One tile for the image may be any size.
    let one = params
        .clone()
        .into_builder()
        .tiles(Tiles::new(2049, 4))
        .levels(5)
        .build()
        .unwrap();
    let bytes = Encoder::new(one)
        .encode(&Components::new(2049, 4, &[every(1, 1)]))
        .unwrap();
    assert_eq!(rsiz(&bytes), 2);
    Codestream::parse(&bytes, Mode::Strict).unwrap();
}

/// Each tile-part's tile index (Isot) and index in its tile (TPsot), in
/// the order the codestream holds them.
fn tile_part_order(bytes: &[u8]) -> Vec<(u16, u8)> {
    let at = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
    let mut i = 2;
    while at(i) != 0xFF90 {
        i += 2 + usize::from(at(i + 2));
    }
    let mut order = Vec::new();
    while at(i) == 0xFF90 {
        order.push((at(i + 4), bytes[i + 10]));
        i += u32::from_be_bytes([bytes[i + 6], bytes[i + 7], bytes[i + 8], bytes[i + 9]]) as usize;
    }
    order
}

/// Profile 0 has every tile's first tile-part (TPsot 0) before any other,
/// in the order of the tiles (T.800 Table A.45). Written tile by tile, a
/// split that gives a tile before the last a second tile-part puts it
/// before the next tile's first, and is refused; a split that gives each
/// tile one tile-part keeps the rule and is taken, as the first of these
/// is, one of the review's random encodes (a component of 268x30 in tiles
/// of 128x128, split by components). Over every tile, every split keeps
/// it.
#[test]
fn profile_0_refuses_tile_by_tile_only_a_second_tile_part_before_a_first() {
    let zero = |w: u32, n: u8, parts: TileParts| {
        EncodeParams::builder()
            .profile(Profile::Zero)
            .tiles(Tiles::new(128, 128))
            .tile_parts(parts)
            .tile_allocation(TileAllocation::PerTile)
            .layers(&[Layer::Bytes(u64::from(w) * 30 * u64::from(n) / 2)])
    };
    let one_layer = [Layer::Bytes(4000)];
    let two_layers = [Layer::Bytes(2000), Layer::All];
    // An image's width and channels, and the parameters; whether each tile
    // has one tile-part.
    let cases = [
        (268, 1, zero(268, 1, TileParts::Components), true),
        (300, 3, zero(300, 3, TileParts::Components), false),
        (
            300,
            3,
            zero(300, 3, TileParts::Layers).layers(&one_layer),
            true,
        ),
        (
            300,
            3,
            zero(300, 3, TileParts::Layers).layers(&two_layers),
            false,
        ),
        (300, 1, zero(300, 1, TileParts::Resolutions).levels(0), true),
        (300, 1, zero(300, 1, TileParts::Resolutions), false),
    ];
    for (w, n, params, one_each) in cases {
        let px = texture(w, 30, n, 31);
        let image = ImageRef::new(&px, w, 30, (w * u32::from(n)) as usize, n);
        let tiles = w.div_ceil(128) as u16;
        let at = format!("{w}x30x{n}, {params:?}");
        let per_tile = Encoder::new(params.clone().build().unwrap()).encode(&image);
        if one_each {
            let bytes = per_tile.unwrap();
            assert_eq!(rsiz(&bytes), 1, "{at}");
            let order: Vec<(u16, u8)> = (0..tiles).map(|t| (t, 0)).collect();
            assert_eq!(tile_part_order(&bytes), order, "{at}");
            // A strict parse holds a codestream of Profile 0 to the table.
            Codestream::parse(&bytes, Mode::Strict).unwrap();
        } else {
            match per_tile.unwrap_err() {
                Error::InvalidParameter(m) => {
                    assert!(
                        m.starts_with("Profile 0: tile 0's ") && m.contains("Table A.45"),
                        "{at}: {m}"
                    );
                }
                e => panic!("{at}: {e}"),
            }
        }
        // Every tile's first tile-part, then every second.
        let global = params
            .tile_allocation(TileAllocation::Global)
            .build()
            .unwrap();
        let bytes = Encoder::new(global).encode(&image).unwrap();
        assert_eq!(rsiz(&bytes), 1, "{at}");
        let order = tile_part_order(&bytes);
        let firsts = order.iter().take_while(|&&(_, k)| k == 0).count();
        assert_eq!(firsts, usize::from(tiles), "{at}: {order:?}");
        assert_eq!(order.len() > firsts, !one_each, "{at}: {order:?}");
        Codestream::parse(&bytes, Mode::Strict).unwrap();
    }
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
    let base = EncodeParams::builder()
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
        let mut enc = Encoder::new(base.clone().markers(markers).build().unwrap());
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

/// Nsop numbers a tile's packets from 0, through all its tile-parts (T.800
/// A.8.1).
#[test]
fn nsop_counts_each_tile_s_packets_across_its_tile_parts() {
    let (w, h) = (128u32, 96u32);
    let px = texture(w, h, 3, 19);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let params = EncodeParams::builder()
        .tiles(Tiles::new(64, 64))
        .tile_parts(TileParts::Layers)
        .layers(&[Layer::Bytes(3000), Layer::Bytes(9000), Layer::All])
        .reversible(true)
        .markers(Markers::SOP)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let at = |i: usize| u16::from_be_bytes([bytes[i], bytes[i + 1]]);
    let mut i = 2;
    while at(i) != 0xFF90 {
        i += 2 + usize::from(at(i + 2));
    }
    // Each tile's Nsop, in the order the codestream holds them, and where
    // each of its tile-parts starts among them.
    let mut counts = vec![Vec::new(); 4];
    let mut starts = vec![Vec::new(); 4];
    while at(i) == 0xFF90 {
        let tile = usize::from(at(i + 4));
        let psot =
            u32::from_be_bytes([bytes[i + 6], bytes[i + 7], bytes[i + 8], bytes[i + 9]]) as usize;
        starts[tile].push(counts[tile].len());
        // Neither a packet header nor a code-block's bytes hold 0xFF91.
        for sop in bytes[i..i + psot].windows(6) {
            if sop[..4] == [0xFF, 0x91, 0, 4] {
                counts[tile].push(u16::from_be_bytes([sop[4], sop[5]]));
            }
        }
        i += psot;
    }
    // Three layers, six resolutions and three components a tile.
    let want: Vec<u16> = (0..3 * 6 * 3).collect();
    for (tile, (counts, starts)) in counts.iter().zip(&starts).enumerate() {
        assert_eq!(*counts, want, "tile {tile}");
        assert_eq!(*starts, [0, 18, 36], "tile {tile}");
    }
}
