//! A layer sized again only where its packets could have changed gives
//! what sizing every packet every time gives: the same bytes, and the same
//! steps counted against what the image allows, under every kind of
//! layer target, marker, precinct and code-block style.

use super::*;

/// What an encode gives: its bytes, the allocation's steps, and the
/// packets it took from what it kept rather than sized again.
type Encoded = (Vec<u8>, u64, u64);

/// Encodes `image` with `params` sizing every packet every time, and as
/// an encode does: what each gives, or the error.
fn both(params: &EncodeParams, image: &ImageRef<'_>) -> [Result<Encoded, Error>; 2] {
    [true, false].map(|uncached| {
        let mut encoder = Encoder::new(params.clone());
        encoder.working.alloc.uncached = uncached;
        let bytes = encoder.encode(image)?;
        let alloc = &encoder.working.alloc;
        Ok((bytes, alloc.work(), alloc.reused))
    })
}

/// Over parameters that reach every path of the allocation, the bytes and
/// the steps are those of sizing every packet: layers by size, slope,
/// PSNR and every pass; tiles together and one by one; precincts of a few
/// code-blocks, which make many packets; the markers that put packet
/// lengths and headers out of the packets, which allocate again; HT
/// code-blocks with one set and with several; and the preset. Sizing
/// every packet takes none from what it kept, and an encode as it runs
/// takes some.
#[test]
fn sizing_again_only_where_packets_change_changes_nothing() {
    let sl = || EncodeParams::second_life().into_builder();
    let new = EncodeParams::builder;
    let sizes = [Layer::Bytes(1500), Layer::Bytes(6000), Layer::Bytes(30_000)];
    let mixed = [
        Layer::Bytes(2000),
        Layer::Slope(0.5),
        Layer::Psnr(36.0),
        Layer::Bytes(40_000),
        Layer::All,
    ];
    let sets: Vec<(&str, u8, EncodeParamsBuilder)> = vec![
        ("the preset", 3, sl()),
        ("the preset with alpha", 4, sl()),
        ("the preset lossless", 3, sl().reversible(true)),
        ("sizes", 3, new().layers(&sizes)),
        (
            "sizes, slopes, PSNR and all",
            3,
            new().reversible(true).layers(&mixed),
        ),
        (
            "small precincts",
            3,
            new().layers(&sizes).precincts(&[(5, 5), (4, 4)]),
        ),
        (
            "PLT, PPT, SOP and EPH",
            3,
            sl().markers(Markers::PLT | Markers::PPT | Markers::SOP | Markers::EPH),
        ),
        (
            "tiles, PPM and PLM",
            3,
            sl().tiles(Tiles::new(96, 64))
                .markers(Markers::PPM | Markers::PLM | Markers::TLM),
        ),
        (
            "tiles one by one",
            3,
            new()
                .layers(&sizes)
                .tiles(Tiles::new(128, 96))
                .tile_allocation(TileAllocation::PerTile),
        ),
        (
            "HT, one set",
            3,
            new().block_style(BlockStyle::HT).layers(&sizes),
        ),
        (
            "HT, sets added",
            3,
            new()
                .block_style(BlockStyle::HT)
                .ht_sets(HtSets::Multiple)
                .layers(&sizes),
        ),
        (
            "every style",
            1,
            new()
                .layers(&sizes)
                .block_style(BlockStyle::from_bits(0x3F).unwrap())
                .code_blocks(16, 16),
        ),
        (
            "a region of interest",
            3,
            sl().roi(Roi::new().rect(40, 30, 90, 70)),
        ),
    ];
    let mut reused = 0;
    for (name, channels, params) in sets {
        let params = params.build().unwrap();
        for (w, h, seed) in [(256u32, 192u32, 3u32), (203, 137, 8)] {
            let px = texture(w, h, channels, seed);
            let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
            let [every, cached] = both(&params, &image);
            let (bytes, work, none) = every.unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(none, 0, "{name}, {w}x{h}: sizing every packet");
            assert!(
                cached.as_ref().is_ok_and(|c| c.0 == bytes),
                "{name}, {w}x{h}: {} bytes against {}",
                cached.as_ref().map_or(0, |c| c.0.len()),
                bytes.len()
            );
            let cached = cached.unwrap();
            assert_eq!(cached.1, work, "{name}, {w}x{h}: steps");
            reused += cached.2;
        }
    }
    assert!(reused > 0, "no packet was taken from what a sizing kept");
}

/// The bytes of `encoder`'s tiles' layouts as its last encode counted
/// them, the kept layout's copy of the bands aside.
fn layouts(encoder: &Encoder) -> u64 {
    encoder
        .working
        .coded
        .tiles
        .iter()
        .map(|t| t.layout.layout_bytes() + items::<Block>(t.layout.blocks.len() as u64))
        .sum()
}

/// The layout kept for the next encode is counted with the layouts while
/// it is held, and kept only where it fits with them, and with what the
/// encode's threads reserve, in what the image allows. Under an allowance
/// that holds the layouts and the threads' reserve but not the copy, the
/// encode is taken as it was without one, keeps none and codes the bytes
/// a new encoder does; with the allowance back, it keeps one again.
#[test]
fn a_kept_layout_is_counted_and_kept_where_it_fits() {
    let params = EncodeParams::second_life();
    let threads = crate::encode::ScopedThreads::new(16);
    for (w, h, spread) in [(96u32, 64u32, false), (512, 512, true)] {
        let px = texture(w, h, 3, 7);
        let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
        let encode = |e: &mut Encoder| {
            if spread {
                e.parallel_in(&threads).encode(&image)
            } else {
                e.encode(&image)
            }
        };
        let want = encode(&mut Encoder::new(params.clone())).unwrap();
        let mut encoder = Encoder::new(params.clone());
        for _ in 0..2 {
            assert!(encode(&mut encoder).unwrap() == want, "{w}x{h}");
            let copy = encoder.working.laid.held();
            let bands = encoder.working.coded.bands.len() as u64;
            assert_eq!(copy, items::<Band>(bands), "{w}x{h}");
            assert!(copy > 0, "{w}x{h}");
            assert_eq!(
                encoder.working.counted.0,
                layouts(&encoder) + copy,
                "{w}x{h}"
            );
        }
        let (bytes, reserved) = (layouts(&encoder), encoder.working.counted.1);
        let copy = encoder.working.laid.held();
        assert_eq!(reserved > 0, spread, "{w}x{h}");
        // Room for the layouts, which take a few bytes more while they
        // are laid out, and the threads' reserve, but a byte short of the
        // copy as well.
        encoder.working.most_laid = Some(bytes + reserved + copy - 1);
        for _ in 0..2 {
            assert!(encode(&mut encoder).unwrap() == want, "{w}x{h}, tight");
            assert_eq!(encoder.working.laid.held(), 0, "{w}x{h}, tight");
            assert!(!encoder.working.laid.valid, "{w}x{h}, tight");
            assert_eq!(encoder.working.counted, (bytes, reserved), "{w}x{h}, tight");
        }
        encoder.working.most_laid = None;
        assert!(encode(&mut encoder).unwrap() == want, "{w}x{h}");
        assert!(encoder.working.laid.held() > 0, "{w}x{h}");
    }
}

/// An encoder that takes images and parameters in turn, the layout of the
/// last encode taken as it is where the plan, the layers and the weights
/// are its, encodes each to the bytes a new encoder does: images of one
/// size and others, parameters that differ in the weights, the
/// tile-parts or the profile alone, lossless ones (whose guard bits
/// change the bands' exponents) and a region of interest (whose shift
/// changes the bands').
#[test]
fn a_reused_encoder_lays_out_as_a_new_one() {
    let sl = || EncodeParams::second_life().into_builder();
    let mut params: Vec<EncodeParams> = [
        sl(),
        sl().weighting_strength(0.5),
        sl(),
        sl().alpha_weight(1.0),
        sl().tile_parts(TileParts::Resolutions),
        sl().reversible(true),
        sl().roi(Roi::new().rect(8, 8, 40, 24)),
        sl(),
        sl().block_style(BlockStyle::HT),
        sl().profile(Profile::One),
    ]
    .into_iter()
    .map(|b| b.build().unwrap())
    .collect();
    params[2].chroma_weights = Some([0.2, 0.4, 0.5, 0.6, 0.7]);
    let images: Vec<(u32, u32, u8, Vec<u8>)> = [(96, 64, 3, 1), (96, 64, 4, 2), (64, 64, 3, 3)]
        .into_iter()
        .map(|(w, h, c, seed)| (w, h, c, texture(w, h, c, seed)))
        .collect();
    let mut reused = Encoder::new(params[0].clone());
    let mut encodes = 0;
    for round in 0..3 {
        // An image under every set of parameters in turn, each twice in a
        // row the first time; then some of them.
        for (i, (w, h, c, px)) in images.iter().enumerate() {
            for (k, p) in params.iter().enumerate() {
                if (i + k + round) % 2 == 1 && round > 0 {
                    continue;
                }
                let image = ImageRef::new(px, *w, *h, (*w * u32::from(*c)) as usize, *c);
                let fresh = Encoder::new(p.clone()).encode(&image);
                reused.set_params(p.clone());
                for _ in 0..=usize::from(round == 0) {
                    let again = reused.encode(&image);
                    assert_eq!(
                        again.as_ref().map(Vec::len),
                        fresh.as_ref().map(Vec::len),
                        "parameters {k}, image {i}, round {round}"
                    );
                    assert!(again == fresh, "parameters {k}, image {i}, round {round}");
                    encodes += 1;
                }
            }
        }
    }
    assert!(encodes > 50, "{encodes}");
}

/// A search that sizes its layer between the ends stops at a threshold
/// whose layer fits its room, and where it leaves more of the room than
/// its tolerance, at the lowest such threshold: the one below it was sized
/// and does not fit.
#[test]
fn a_search_stops_where_its_layer_fits() {
    let sl = || EncodeParams::second_life().into_builder();
    let new = EncodeParams::builder;
    let sizes = [Layer::Bytes(1500), Layer::Bytes(6000), Layer::Bytes(30_000)];
    let sets: Vec<(&str, u8, EncodeParamsBuilder)> = vec![
        ("the preset", 3, sl()),
        ("the preset with alpha", 4, sl()),
        ("the preset lossless", 3, sl().reversible(true)),
        ("sizes", 3, new().layers(&sizes)),
        (
            "HT, one set",
            3,
            new().block_style(BlockStyle::HT).layers(&sizes),
        ),
    ];
    let mut searches = 0;
    for (name, channels, params) in sets {
        let params = params.build().unwrap();
        for (w, h, seed) in [(256u32, 192u32, 3u32), (203, 137, 8)] {
            let px = texture(w, h, channels, seed);
            let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
            let mut encoder = Encoder::new(params.clone());
            encoder
                .encode(&image)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            for s in &encoder.working.alloc.searched {
                let at = format!("{name}, {w}x{h}: {s:?}");
                assert!(s.s_hi <= s.room && s.s_lo > s.room, "{at}");
                assert!(s.room - s.s_hi <= s.slack || s.hi - s.lo == 1, "{at}");
                searches += 1;
            }
        }
    }
    assert!(searches >= 20, "{searches} searches");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_global_rejects: 1 << 16,
        ..ProptestConfig::default()
    })]

    /// Any valid combination of parameters encodes, its packets sized
    /// again only where they could have changed, to what it encodes to
    /// with every packet sized every time, or fails with the same error.
    /// A case that fails is compared, then put aside and another drawn, so
    /// that every case counted encodes: an error compared with itself
    /// shows nothing of the sizing.
    #[test]
    fn any_parameters_size_as_every_packet_sized(c in encode_cases::case()) {
        let encode = |uncached: bool| {
            let mut encoder = Encoder::new(c.params.clone());
            encoder.working.alloc.uncached = uncached;
            let bytes = c.encode_with(&mut encoder, None);
            (bytes, encoder.working.alloc.work())
        };
        let (every, cached) = (encode(true), encode(false));
        prop_assert!(every.0 == cached.0, "{:?}", cached.0.map(|b| b.len()));
        prop_assert_eq!(every.1, cached.1);
        prop_assume!(every.0.is_ok(), "fails with every packet sized");
    }
}
