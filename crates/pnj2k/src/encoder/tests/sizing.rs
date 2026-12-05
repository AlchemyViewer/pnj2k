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
