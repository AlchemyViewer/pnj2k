//! What a decode and a codestream report of the layers their data held.

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode, Progression,
    decode::{Image, PixelFormat},
    encode::{Layer, Markers, Tiles},
    jp2::Jp2,
};

/// A codestream of 65 535 layers, the most there can be (T.800 Table A.14),
/// reaches every one of them where its data is whole.
#[test]
fn the_most_layers_there_can_be_are_all_reached() {
    let grey = [128u8; 8 * 8];
    let most = usize::from(u16::MAX);
    let bytes = Encoder::new(
        EncodeParams::builder()
            .layers(&vec![Layer::All; most])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&grey, 8, 8, 8, 1))
    .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.info().layers, u16::MAX);

    let whole = cs.reach(&bytes).unwrap();
    assert!(whole.is_complete());
    assert_eq!(whole.layers(0), Some(u16::MAX));

    let image = Decoder::new()
        .decode(&cs, &bytes, &DecodeRequest::new())
        .unwrap();
    assert!(image.reach().is_complete());
    assert_eq!(image.reach().layers(0), Some(u16::MAX));
}

/// A decode that discards levels reads packets only as far as the last it
/// needs. Its reach counts for its own number of discards and more as the
/// codestream's does, and with three layers in LRCP the last layer's higher
/// resolutions come after, so it is not complete. A decode of packets read
/// whole (an extended codestream's) gives the same pixels and the same
/// reach.
#[test]
fn a_reduced_decode_reaches_its_own_discards() {
    let pixels: Vec<u8> = (0..64 * 64 * 3).map(|i| (i * 7 % 251) as u8).collect();
    let bytes = Encoder::new(
        EncodeParams::builder()
            .levels(3)
            .layers(&[Layer::Bytes(800), Layer::Bytes(2000), Layer::All])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 64, 64, 64 * 3, 3))
    .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let whole = cs.reach(&bytes).unwrap();
    assert!(whole.is_complete());
    let mut extended = Codestream::parse(&bytes[..bytes.len() / 2], Mode::Lenient).unwrap();
    extended.extend(&bytes).unwrap();
    let mut decoder = Decoder::new();
    for reduce in 0..=3 {
        let req = DecodeRequest::new().reduce(reduce);
        let image = decoder.decode(&cs, &bytes, &req).unwrap();
        let kept = decoder.decode(&extended, &bytes, &req).unwrap();
        assert_eq!(image.pixels(), kept.pixels(), "reduce {reduce}");
        let reach = image.reach();
        for r in 0..=4 {
            let want = if r < reduce { None } else { whole.layers(r) };
            assert_eq!(reach.layers(r), want, "reduce {reduce}, layers({r})");
        }
        assert_eq!(reach.is_complete(), reduce == 0, "reduce {reduce}");
        assert_eq!(kept.reach(), reach, "reduce {reduce}");
    }
}

/// Where marker segment `code` starts, walking the segments from `from`,
/// each by its length.
fn segment_at(bytes: &[u8], mut from: usize, code: u16) -> usize {
    while u16::from_be_bytes([bytes[from], bytes[from + 1]]) != code {
        from += 2 + usize::from(u16::from_be_bytes([bytes[from + 2], bytes[from + 3]]));
    }
    from
}

/// T.800 B.11 lets a tile's last packet be cut short, and whole packets
/// before it dropped, its tile-part's length (Psot) saying where the data
/// ends. Such a codestream conforms: it decodes in strict mode with no
/// warning, to what a prefix cut at the same byte decodes to, and reaches
/// as far as that prefix does, which is not complete.
#[test]
fn a_tile_cut_short_as_b11_allows_decodes_as_its_prefix() {
    let pixels: Vec<u8> = (0..64 * 64).map(|i| (i * 7 % 251) as u8).collect();
    let bytes = Encoder::new(
        EncodeParams::builder()
            .levels(2)
            .code_blocks(16, 16)
            .layers(&[Layer::Bytes(600), Layer::Bytes(1500), Layer::All])
            .build()
            .unwrap(),
    )
    .encode(&ImageRef::new(&pixels, 64, 64, 64, 1))
    .unwrap();
    let sot = segment_at(&bytes, 2, 0xFF90);
    let data = segment_at(&bytes, sot, 0xFF93) + 2;
    let eoc = bytes.len() - 2;
    assert_eq!(bytes[eoc..], [0xFF, 0xD9]);
    let mut decoder = Decoder::new();
    for percent in [10, 33, 50, 77, 95] {
        let end = data + (eoc - data) * percent / 100;
        let mut cut = bytes[..end].to_vec();
        let psot = u32::try_from(end - sot).unwrap();
        cut[sot + 6..sot + 10].copy_from_slice(&psot.to_be_bytes());
        cut.extend_from_slice(&[0xFF, 0xD9]);
        let cs = Codestream::parse(&cut, Mode::Strict).unwrap();
        let image = decoder.decode(&cs, &cut, &DecodeRequest::new()).unwrap();
        assert_eq!(image.warnings(), [], "{percent}%");
        let prefix = Codestream::parse(&bytes[..end], Mode::Lenient).unwrap();
        let req = DecodeRequest::new();
        let short = decoder.decode(&prefix, &bytes[..end], &req).unwrap();
        assert_eq!(image.pixels(), short.pixels(), "{percent}%");
        assert_eq!(image.reach(), short.reach(), "{percent}%");
        assert!(!image.reach().is_complete(), "{percent}%");
        let reach = cs.reach(&cut).unwrap();
        assert_eq!(reach, prefix.reach(&bytes[..end]).unwrap(), "{percent}%");
    }
}

/// A main header read alone (`Codestream::parse_main_header`), which
/// `parse` refuses until the SOT marker that ends it comes, decodes as the
/// prefix that holds that marker's two bytes does once parsed: every tile
/// missing, mid-grey, at the size, in the format and with the reach and
/// warnings that prefix gives, whatever the request asks for. So does the
/// main header of a JP2 file, inside its codestream box.
#[test]
fn a_main_header_alone_decodes_as_its_prefix_with_the_sot_marker() {
    let (w, h) = (40u32, 24u32);
    let pixels: Vec<u8> = (0..w * h * 4).map(|i| (i * 13 % 251) as u8).collect();
    let requests = [
        DecodeRequest::new(),
        DecodeRequest::new().reduce(2),
        DecodeRequest::new().components(3..4),
        DecodeRequest::new().region(4, 2, 16, 8),
        DecodeRequest::new().flip_rows(true),
        DecodeRequest::new().format(PixelFormat::Rgba16),
    ];
    for jp2 in [false, true] {
        let mut params = EncodeParams::builder().levels(3);
        if jp2 {
            params = params.jp2(Jp2::new());
        }
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&ImageRef::new(&pixels, w, h, (w * 4) as usize, 4))
            .unwrap();
        let soc = bytes
            .windows(4)
            .position(|m| m == [0xFF, 0x4F, 0xFF, 0x51])
            .unwrap();
        let sot = segment_at(&bytes, soc + 2, 0xFF90);
        let (header, marked) = (&bytes[..sot], &bytes[..sot + 2]);
        assert_eq!(
            Codestream::parse(header, Mode::Lenient).unwrap_err(),
            pnj2k::Error::Truncated
        );
        let alone = Codestream::parse_main_header(header, Mode::Lenient).unwrap();
        let parsed = Codestream::parse(marked, Mode::Lenient).unwrap();
        assert_eq!(alone.warnings(), parsed.warnings(), "JP2 {jp2}");
        assert_eq!(alone.info(), parsed.info(), "JP2 {jp2}");
        let mut decoder = Decoder::new();
        for req in &requests {
            let at = format!("JP2 {jp2}, {req:?}");
            assert_eq!(
                alone.decoded_shape(req).unwrap(),
                parsed.decoded_shape(req).unwrap(),
                "{at}"
            );
            let image = decoder.decode(&alone, header, req).unwrap();
            let want = decoder.decode(&parsed, marked, req).unwrap();
            assert!(image == want, "{at}: the decodes differ");
            assert_eq!(image.warnings(), [pnj2k::Warning::Truncated], "{at}");
            assert!(!image.reach().is_complete(), "{at}");
        }
        let image = decoder
            .decode(&alone, header, &DecodeRequest::new())
            .unwrap();
        assert!(
            image.as_u8().unwrap().iter().all(|&v| v == 128),
            "JP2 {jp2}"
        );
    }
}

/// A codestream extended over growing prefixes decodes each as a parse of
/// that prefix does: the same samples, reach and warnings, whatever levels,
/// components, layers or region the decode asks for. A decode that
/// discards levels reads a tile's packets only as far as the last of the
/// resolutions it keeps. An extended codestream's packets were read for
/// every resolution, and its decodes once took the warnings of the packets
/// after that point too, and counted the tile whole where the data was.
#[test]
fn an_extended_codestream_decodes_as_a_parse_of_its_prefix() {
    let (w, h) = (64u32, 48u32);
    let pixels: Vec<u8> = (0..w * h * 3)
        .map(|n| ((n * 31) ^ ((n >> 5) * 7)) as u8)
        .collect();
    let requests = [
        DecodeRequest::new().reduce(1),
        DecodeRequest::new().reduce(2),
        DecodeRequest::new().reduce(3),
        DecodeRequest::new().reduce(1).components(1..2),
        DecodeRequest::new().reduce(2).layers(1),
        DecodeRequest::new().layers(1),
        DecodeRequest::new().layers(2),
        // The right-hand tiles, at half size.
        DecodeRequest::new().reduce(1).region(20, 4, 8, 16),
    ];
    // Reduced decodes that read less of the data than a whole one: that
    // warned of less, and that were not complete where it was.
    let (mut fewer_warnings, mut cut_short) = (0, 0);
    for (progression, markers) in [
        (Progression::Lrcp, Markers::SOP | Markers::EPH),
        (Progression::Rlcp, Markers::SOP),
        (
            Progression::Rpcl,
            Markers::PPT | Markers::SOP | Markers::EPH,
        ),
        (Progression::Pcrl, Markers::PPM | Markers::SOP),
        (Progression::Cprl, Markers::NONE),
    ] {
        let bytes = Encoder::new(
            EncodeParams::builder()
                .levels(3)
                .code_blocks(16, 16)
                .tiles(Tiles::new(32, 32))
                .progression(progression)
                .markers(markers)
                .layers(&[Layer::Bytes(700), Layer::Bytes(1800), Layer::All])
                .build()
                .unwrap(),
        )
        .encode(&ImageRef::new(&pixels, w, h, (w * 3) as usize, 3))
        .unwrap();
        // Whole, and damaged where the last tile's highest resolutions lie.
        let mut streams = vec![bytes.clone()];
        for back in [12, 60] {
            let mut damaged = bytes.clone();
            let at = damaged.len() - back;
            damaged[at..at + 6].fill(0xFF);
            streams.push(damaged);
        }
        // And with the second tile-part's SOD marker made an SOT marker. A
        // prefix that ends in the last tile-part cannot rule out a
        // tile-part hidden in the second's length, so its parse takes that
        // marker for one, and gives the tile-parts after it, the third's
        // whole among them, the packed headers (PPM) of the one after each;
        // the codestream whole rules it out, and gives each its own.
        let first = segment_at(&bytes, 2, 0xFF90);
        let psot = u32::from_be_bytes(bytes[first + 6..first + 10].try_into().unwrap());
        let sod = segment_at(&bytes, first + psot as usize, 0xFF93);
        let mut damaged = bytes.clone();
        damaged[sod + 1] = 0x90;
        streams.push(damaged);
        for data in &streams {
            let mut extended: Option<Codestream> = None;
            let mut decoder = Decoder::new();
            let step = data.len() / 12;
            for cut in (step..data.len()).step_by(step).chain([data.len()]) {
                let prefix = &data[..cut];
                let Ok(fresh) = Codestream::parse(prefix, Mode::Lenient) else {
                    continue;
                };
                let extended = extended.get_or_insert_with(|| fresh.clone());
                extended.extend(prefix).unwrap();
                let at = format!(
                    "{progression:?}, {markers:?}, {cut} of {} bytes",
                    data.len()
                );
                assert_eq!(
                    extended.reach(prefix).unwrap(),
                    fresh.reach(prefix).unwrap(),
                    "{at}"
                );
                let mut same = |req: &DecodeRequest<'_>| {
                    let image = decoder.decode(&fresh, prefix, req).unwrap();
                    let again = decoder.decode(extended, prefix, req).unwrap();
                    let report = |i: &Image| (i.reach().clone(), i.warnings().to_vec());
                    assert_eq!(report(&again), report(&image), "{at}, {req:?}");
                    assert!(again == image, "{at}, {req:?}: the samples differ");
                    image
                };
                let whole = same(&DecodeRequest::new());
                for req in &requests {
                    let image = same(req);
                    fewer_warnings += usize::from(image.warnings().len() < whole.warnings().len());
                    cut_short +=
                        usize::from(whole.reach().is_complete() && !image.reach().is_complete());
                }
            }
        }
    }
    assert!(
        fewer_warnings > 0,
        "no damage lay past a reduced decode's packets"
    );
    assert!(
        cut_short > 0,
        "no reduced decode stopped before the data's end"
    );
}

/// A smooth ramp of `channels` channels with a little noise on it, of the
/// kind whose last layer is fine enough for the 9/7 wavelet to run in
/// floating point and whose first is not.
fn ramp(w: u32, h: u32, channels: u32) -> Vec<u8> {
    let mut s = 0x9E37_79B9u32;
    let mut pixels = Vec::with_capacity((w * h * channels) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..channels {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let base = (x * 3 + y * 5 + c * 40 + x * y / 7) as i32;
                pixels.push((base + (s % 17) as i32 - 8).rem_euclid(256) as u8);
            }
        }
    }
    pixels
}

/// A codestream extended past the layers a decode asks for decodes as a
/// parse of the same data does: the same samples, reach and warnings,
/// though its tiles hold every layer's passes. The 9/7 wavelet runs in
/// floating point where the data a decode holds is fine: every layer of
/// these is and the first is not. An extended codestream's decode of the
/// first layer once judged the later layers too, ran in floating point
/// where a parse's keeps fixed point, and came out a code value off in a
/// few samples in a hundred. Grey in one tile, and colour in tiles of 32
/// by 32 with tile and image offsets, both larger than the 32 by 32 that
/// always decodes in floating point.
#[test]
fn an_extended_codestream_decoded_to_fewer_layers_decodes_as_a_parse() {
    let layers = [Layer::Psnr(28.0), Layer::Psnr(38.0), Layer::All];
    let params = |tiles: Option<Tiles>| {
        let builder = EncodeParams::builder()
            .levels(3)
            .code_blocks(16, 16)
            .layers(&layers);
        match tiles {
            Some(tiles) => builder.tiles(tiles),
            None => builder,
        }
        .build()
        .unwrap()
    };
    let grey = ramp(61, 47, 1);
    let colour = ramp(100, 90, 3);
    let streams = [
        Encoder::new(params(None))
            .encode(&ImageRef::new(&grey, 61, 47, 61, 1))
            .unwrap(),
        Encoder::new(params(Some(Tiles::new(32, 32).offset(3, 5))))
            .encode(&ImageRef::new(&colour, 100, 90, 300, 3).offset(7, 11))
            .unwrap(),
    ];
    let requests = [
        DecodeRequest::new().layers(1),
        DecodeRequest::new().layers(2),
        DecodeRequest::new().layers(1).reduce(1),
        DecodeRequest::new().layers(1).region(20, 10, 40, 30),
        DecodeRequest::new().layers(2).components(0..1),
    ];
    let mut decoder = Decoder::new();
    for (s, data) in streams.iter().enumerate() {
        let n = data.len();
        // The first layer keeps fixed point and every layer goes to
        // floating point: the decodes below would tell them apart.
        let fresh = Codestream::parse(data, Mode::Strict).unwrap();
        let mut float = |req: DecodeRequest<'_>| {
            let fixed = decoder.decode(&fresh, data, &req).unwrap();
            let float = decoder.decode(&fresh, data, &req.fixed_point(false));
            fixed == float.unwrap()
        };
        assert!(float(DecodeRequest::new()), "stream {s}: all layers");
        assert!(
            !float(DecodeRequest::new().layers(1)),
            "stream {s}: layer 1"
        );
        for (from, to) in [(n / 2, n), (n / 2, n * 3 / 4), (n * 3 / 4, n)] {
            let data = &data[..to];
            let fresh = Codestream::parse(data, Mode::Lenient).unwrap();
            let mut extended = Codestream::parse(&data[..from], Mode::Lenient).unwrap();
            extended.extend(data).unwrap();
            for req in &requests {
                let at = format!("stream {s}, {from} to {to} of {n} bytes, {req:?}");
                let image = decoder.decode(&fresh, data, req).unwrap();
                let again = decoder.decode(&extended, data, req).unwrap();
                assert_eq!(again.reach(), image.reach(), "{at}");
                assert_eq!(again.warnings(), image.warnings(), "{at}");
                assert!(again == image, "{at}: the samples differ");
            }
        }
    }
}
