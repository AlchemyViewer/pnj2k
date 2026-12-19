//! Fuzzes encoding for panics and invalid output. Encoded streams must
//! parse and decode in strict mode at every discard. Lossless output must
//! match the input exactly.
//!
//! The first byte selects the input format. An even value uses Second
//! Life's upload profile. The next five bytes select dimensions from 1 to
//! 128, one to five channels, and options for wavelet, content, weighting,
//! packet lengths, transparent fill, row order, quality cap and resize.
//! Layer ends must match the encoder's report and the reach of each prefix.
//!
//! An odd first byte selects planar input with Part 1 parameters. The next
//! twelve bytes select image geometry, components, precision, signedness,
//! and encoding parameters, including ROI, profile and JP2 output.
//! Rejected parameter combinations are skipped. Remaining bytes supply
//! samples, repeated to fill the image.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode, Progression,
    decode::PixelFormat,
    encode::{
        BlockStyle, ComponentRef, ComponentSamples, Components, Content, HtSets, Layer, Markers,
        Profile, Quantisation, QuantisationStyle, Roi, TileParts, Tiles, Weighting,
    },
    jp2::Jp2,
};

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    match input.split_first() {
        Some((mode, rest)) if mode & 1 == 0 => second_life(rest),
        Some((_, rest)) => part1(rest),
        None => {}
    }
});

fn second_life(input: &[u8]) {
    let [w, h, c, f, g, samples @ ..] = input else {
        return;
    };
    if samples.is_empty() {
        return;
    }
    let (w, h) = (u32::from(w & 127) + 1, u32::from(h & 127) + 1);
    let channels = c % 5 + 1;
    let n = (w * h) as usize * usize::from(channels);
    let px: Vec<u8> = samples.iter().copied().cycle().take(n).collect();
    let reversible = f & 1 != 0;
    let content = [Content::Colour, Content::Data, Content::Normal][usize::from(f >> 1 & 3) % 3];
    let weighting = match f >> 3 & 3 {
        0 => Weighting::Off,
        1 => Weighting::Chroma,
        _ => Weighting::Distance(f32::from(g >> 4) * 8.0 + 4.0),
    };
    let resize = (g & 3 == 3).then(|| (u32::from(g >> 2 & 15) + 1, u32::from(g >> 4) + 1));
    let mut params = EncodeParams::second_life()
        .into_builder()
        .reversible(reversible)
        .content(content)
        .weighting(weighting)
        .markers(if f & 32 != 0 {
            Markers::PLT
        } else {
            Markers::NONE
        })
        .fill_transparent(f & 64 != 0)
        .flip_rows(f & 128 != 0)
        .comment("fuzz");
    if g & 4 != 0 {
        params = params.quality_cap(Some(0.5));
    }
    if let Some((rw, rh)) = resize {
        params = params.resize(rw, rh);
    }
    let image = ImageRef::new(&px, w, h, (w * u32::from(channels)) as usize, channels);
    let params = params.build().expect("parameters within their ranges");
    let mut encoder = Encoder::new(params);
    let bytes = encoder.encode(&image).expect("a valid image encodes");
    let report = encoder.report().clone();
    assert_eq!(*report.ends.last().unwrap() as usize, bytes.len());
    let cs = Codestream::parse(&bytes, Mode::Strict).expect("parses strictly");
    let info = cs.info();
    assert_eq!(info.levels, 5);
    assert_eq!(usize::from(info.layers), report.targets.len());
    let comps = cs.components().len().min(4) as u16;
    let format = PixelFormat::from_channels(usize::from(comps), 8).unwrap();
    let mut decoder = Decoder::new();
    for reduce in 0..=5 {
        let req = DecodeRequest::new()
            .reduce(reduce)
            .components(0..comps)
            .format(format);
        decoder.decode(&cs, &bytes, &req).expect("decodes strictly");
    }
    // Each layer's prefix holds that layer whole.
    for (l, &end) in report.ends.iter().enumerate() {
        let prefix = &bytes[..end as usize];
        let cut = Codestream::parse(prefix, Mode::Lenient).expect("a prefix parses");
        let reach = cut.reach(prefix).expect("a prefix reaches");
        assert!(usize::from(reach.layers(0).unwrap_or(0)) > l);
    }
    // A lossless encode of the image as given decodes to it exactly, an
    // opaque alpha aside, which is dropped.
    if reversible && resize.is_none() && f & 64 == 0 && channels <= 4 {
        let planes = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .expect("decodes to planes");
        let coded = planes.planes().len();
        for y in 0..h {
            let row = if f & 128 != 0 { h - 1 - y } else { y };
            for x in 0..w {
                for (k, plane) in planes.planes().iter().enumerate().take(coded) {
                    let want = px[((row * w + x) * u32::from(channels)) as usize + k];
                    assert_eq!(plane.get(x, y), i64::from(want));
                }
            }
        }
    }
}

fn part1(input: &[u8]) {
    let [w, h, c, lv, cb, st, pr, mk, ly, q, t, fl, samples @ ..] = input else {
        return;
    };
    if samples.is_empty() {
        return;
    }
    // The image: 1 to 48 by 1 to 48 on the grid from up to (7, 7), 1 to
    // 4 components of one precision and sign.
    let (w, h) = (u32::from(w % 48) + 1, u32::from(h % 48) + 1);
    let (x0, y0) = (u32::from(fl >> 2 & 7), u32::from(fl >> 5));
    let n = usize::from(c & 3) + 1;
    let precision = [1u8, 4, 8, 12, 16, 20, 27, 31][usize::from(c >> 2 & 7)];
    let signed = c & 32 != 0;
    let reversible = fl & 1 != 0;
    let lo = if signed {
        -(1i64 << (precision - 1))
    } else {
        0
    };
    let planes: Vec<Vec<i64>> = (0..n)
        .map(|k| {
            samples
                .iter()
                .cycle()
                .skip(k * 7)
                .take((w * h) as usize)
                .enumerate()
                .map(|(i, &b)| {
                    let v = (i64::from(b) << 8 | (i as i64 * 31 + k as i64) & 255)
                        & ((1i64 << precision) - 1);
                    lo + v
                })
                .collect()
        })
        .collect();
    let refs: Vec<ComponentRef<'_>> = planes
        .iter()
        .map(|p| {
            ComponentRef::new(ComponentSamples::I64(p), w, h, w as usize)
                .precision(precision, signed)
        })
        .collect();
    let image = Components::new(w, h, &refs).offset(x0, y0);

    // The parameters.
    let (bw, bh) = (2 + u32::from(cb & 7) % 5, 2 + u32::from(cb >> 3 & 7) % 5);
    // The six flags of Part 1's code-blocks, or HT code-blocks, which take
    // the vertically causal one alone, written with one HT set or several.
    let style = if st & 64 == 0 { st & 63 } else { 0x40 | st & 8 };
    let style = BlockStyle::from_bits(style).expect("a style");
    let sets = if st & 128 == 0 {
        HtSets::Single
    } else {
        HtSets::Multiple
    };
    let progression = [
        Progression::Lrcp,
        Progression::Rlcp,
        Progression::Rpcl,
        Progression::Pcrl,
        Progression::Cprl,
    ][usize::from(pr & 7) % 5];
    let tile_parts = [
        TileParts::One,
        TileParts::Resolutions,
        TileParts::Layers,
        TileParts::Components,
    ][usize::from(pr >> 3 & 3)];
    let mut markers = Markers::NONE;
    for (bit, m) in [
        (1, Markers::SOP),
        (2, Markers::EPH),
        (4, Markers::TLM),
        (8, Markers::PLT),
        (16, Markers::PLM),
    ] {
        if mk & bit != 0 {
            markers |= m;
        }
    }
    markers |= [Markers::NONE, Markers::PPM, Markers::PPT, Markers::NONE][usize::from(mk >> 5 & 3)];
    // One to four layers: byte targets, a PSNR, then every pass where
    // lossless or asked.
    let mut layers: Vec<Layer> = (0..u64::from(ly & 3))
        .map(|k| Layer::Bytes(200 + k * 400 + u64::from(ly >> 2) * 50))
        .collect();
    if ly & 64 != 0 {
        layers.push(Layer::Psnr(30.0 + f64::from(ly >> 2 & 15)));
    }
    if reversible || ly & 128 != 0 || layers.is_empty() {
        layers.push(Layer::All);
    }
    let lossless = reversible && layers.last() == Some(&Layer::All);
    let mut params = EncodeParams::builder()
        .reversible(reversible)
        .levels(lv % 8)
        .code_blocks(1 << bw, 1 << bh)
        .block_style(style)
        .ht_sets(sets)
        .progression(progression)
        .tile_parts(tile_parts)
        .markers(markers)
        .layers(&layers)
        .quantisation(
            Quantisation::new()
                .guard_bits(q & 7)
                .style(if q & 8 != 0 {
                    QuantisationStyle::Derived
                } else {
                    QuantisationStyle::Expounded
                })
                .step([1.0 / 256.0, 1.0 / 64.0, 1.0 / 4096.0, 1.0 / 16.0][usize::from(q >> 4 & 3)]),
        );
    if lv & 8 != 0 {
        params = params.precincts(&[(u8::from(lv >> 4 & 1), 1), (3, 4)]);
    }
    if t & 1 != 0 {
        let (tw, th) = (u32::from(t >> 1 & 7) * 8 + 8, u32::from(t >> 4 & 7) * 8 + 8);
        params = params.tiles(Tiles::new(tw, th).offset(x0.min(u32::from(t >> 7)), y0.min(1)));
    }
    if fl & 2 != 0 {
        let rect = (x0 + u32::from(q >> 6) * 3, y0, w / 2 + 1, h / 3 + 1);
        params = params.roi(Roi::new().rect(rect.0, rect.1, rect.2, rect.3));
    }
    if q & 64 != 0 && q & 128 != 0 {
        params = params.profile(if lv & 128 != 0 {
            Profile::One
        } else {
            Profile::Zero
        });
    }
    let jp2 = st & 64 != 0;
    if jp2 {
        params = params.jp2(Jp2::new());
    }
    let params = match params.build() {
        Ok(params) => params,
        // Skip parameters outside their own ranges.
        Err(Error::InvalidParameter(_)) => return,
        Err(e) => panic!("{e}"),
    };
    let mut encoder = Encoder::new(params);
    let bytes = match encoder.encode(&image) {
        Ok(bytes) => bytes,
        // Skip parameter combinations rejected by the encoder, and more
        // than the image allows.
        Err(Error::InvalidParameter(_) | Error::LimitExceeded { .. }) => return,
        Err(e) => panic!("{e}"),
    };
    let report = encoder.report().clone();
    let codestream = *report.ends.last().unwrap() as usize;
    assert!(codestream <= bytes.len());
    assert_eq!(codestream == bytes.len(), !jp2);
    let cs = Codestream::parse(&bytes, Mode::Strict).expect("parses strictly");
    assert_eq!(cs.jp2_header().is_some(), jp2);
    assert_eq!(usize::from(cs.info().layers), layers.len());
    let mut decoder = Decoder::new();
    for reduce in 0..=cs.max_reduce() {
        // A reduction that leaves a component no sample is not asked for.
        let holds = |lo: u32, n: u32| (lo + n).div_ceil(1 << reduce) > lo.div_ceil(1 << reduce);
        if !holds(x0, w) || !holds(y0, h) {
            break;
        }
        for l in 1..=cs.info().layers {
            let req = DecodeRequest::new().reduce(reduce).layers(l);
            decoder
                .decode_planes(&cs, &bytes, &req)
                .expect("decodes strictly");
        }
    }
    if lossless {
        let decoded = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .expect("decodes to planes");
        // As many planes as components encoded: the zip would pass over one
        // missing.
        assert_eq!(decoded.planes().len(), planes.len(), "planes decoded");
        for (k, (plane, want)) in decoded.planes().iter().zip(&planes).enumerate() {
            for (i, &v) in want.iter().enumerate() {
                let i = i as u32;
                assert_eq!(plane.get(i % w, i / w), v, "component {k} sample {i}");
            }
        }
    }
}
