//! The encoder's parameters the `encode` target leaves alone, and its
//! encodes against each other. With subsampled components, parameters of
//! their own for some (COC and QCC), progression changes (POC), tiles
//! sharing the bytes out each on its own, or the colour transform turned
//! on or off, an encode parses and decodes in strict mode at every discard
//! and with every number of layers, and a lossless one decodes to the
//! image. An encoder that encoded another image with other parameters
//! first, given these, writes the bytes a new encoder writes, and so does
//! it on threads.
//!
//! The input's first byte: the width less 1, modulo 40; its second the
//! height. The third: bits 0-2 the image's left edge on the grid, bits 3-5
//! its top. The fourth: bits 0-1 the components less 1, bits 2-4 their
//! precision (1, 5, 8, 10, 12, 16, 24 or 30 bits), bit 5 signed samples,
//! bit 6 HT code-blocks. Bytes 5 to 8: each component's separation, bits
//! 0-1 across less 1 and bits 2-3 down, where byte 21's bit 4 says. Bytes
//! 9 to 16: two for each component, its own parameters (levels,
//! wavelet, code-blocks, style, precincts, guard bits) where the first's
//! bit 0 says. Byte 17: bits 0-2 the progression, bits 3-4 the colour
//! transform (asked on, off, or left to the wavelet), bit 5 tiles
//! allocated each on its own, bits 6-7 the second progression change's
//! order. Byte 18: bits 0-2 the first change's order, bit 3 and byte 19's
//! bit 7 how the changes split the packets (none, by resolution, by
//! component, by layer), bits 4-7 where. Byte 19: bit 0 tiles, bits 1-2
//! and 3-5 their width and height. Byte 20: bits 0-1 the layers given in
//! bytes, bits 2-5 their size, bit 6 a last layer of every pass. Byte 21:
//! bit 0 the reversible wavelet, bits 1-3 the levels, bit 4 separations,
//! bits 5-6 the threads less 2. Byte 22: bits 0-1 what the encoder
//! encoded first (Second Life's preset, the defaults, small tiles each
//! allocated on its own, or these parameters and this image), bits 2-7 the
//! side of the RGB image it encoded, less 1. The rest: samples, repeated
//! to fill each component.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::encode::{
    BlockStyle, ComponentParams, ComponentRef, ComponentSamples, Components, Layer,
    ProgressionChange, Quantisation, ScopedThreads, TileAllocation, Tiles,
};
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode, Progression,
};

const PROGRESSIONS: [Progression; 5] = [
    Progression::Lrcp,
    Progression::Rlcp,
    Progression::Rpcl,
    Progression::Pcrl,
    Progression::Cprl,
];

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [
        w,
        h,
        org,
        c,
        s0,
        s1,
        s2,
        s3,
        p0,
        p1,
        p2,
        p3,
        p4,
        p5,
        p6,
        p7,
        pr,
        poc,
        t,
        ly,
        fl,
        before,
        samples @ ..,
    ] = input
    else {
        return;
    };
    if samples.is_empty() {
        return;
    }

    // The image: each component sized on the grid from (x0, y0) to
    // (x0 + w, y0 + h) by its separation.
    let (w, h) = (u32::from(w % 40) + 1, u32::from(h % 40) + 1);
    let (x0, y0) = (u32::from(org & 7), u32::from(org >> 3 & 7));
    let n = usize::from(c & 3) + 1;
    let precision = [1u8, 5, 8, 10, 12, 16, 24, 30][usize::from(c >> 2 & 7)];
    let signed = c & 32 != 0;
    let lo = if signed {
        -(1i64 << (precision - 1))
    } else {
        0
    };
    let mut planes = Vec::new();
    let mut dims = Vec::new();
    for (k, s) in [s0, s1, s2, s3].into_iter().take(n).enumerate() {
        let (dx, dy) = if fl & 16 != 0 {
            ((s & 3) + 1, (s >> 2 & 3) + 1)
        } else {
            (1, 1)
        };
        let cw = (x0 + w).div_ceil(u32::from(dx)) - x0.div_ceil(u32::from(dx));
        let ch = (y0 + h).div_ceil(u32::from(dy)) - y0.div_ceil(u32::from(dy));
        if cw == 0 || ch == 0 {
            return;
        }
        let plane: Vec<i64> = samples
            .iter()
            .cycle()
            .skip(k * 5)
            .take((cw * ch) as usize)
            .enumerate()
            .map(|(i, &b)| {
                let v =
                    ((i64::from(b) << 7) ^ (i as i64 * 13 + k as i64)) & ((1i64 << precision) - 1);
                lo + v
            })
            .collect();
        planes.push(plane);
        dims.push((cw, ch, dx, dy));
    }
    let refs: Vec<ComponentRef<'_>> = planes
        .iter()
        .zip(&dims)
        .map(|(p, &(cw, ch, dx, dy))| {
            ComponentRef::new(ComponentSamples::I64(p), cw, ch, cw as usize)
                .precision(precision, signed)
                .subsampling(dx, dy)
        })
        .collect();
    let image = Components::new(w, h, &refs).offset(x0, y0);

    // The parameters.
    let reversible = fl & 1 != 0;
    let levels = (fl >> 1) & 7;
    let mut layers: Vec<Layer> = (0..u64::from(ly & 3))
        .map(|k| Layer::Bytes(150 + k * 300 + u64::from(ly >> 2 & 15) * 40))
        .collect();
    if reversible || ly & 64 != 0 || layers.is_empty() {
        layers.push(Layer::All);
    }
    let layer_count = u16::try_from(layers.len()).expect("up to four layers");
    let ht = c & 64 != 0;
    let mut builder = EncodeParams::builder()
        .reversible(reversible)
        .levels(levels)
        .code_blocks(16, 16)
        .layers(&layers)
        .progression(PROGRESSIONS[usize::from(pr & 7) % 5])
        .colour_transform([None, Some(false), Some(true), None][usize::from(pr >> 3 & 3)])
        .tile_allocation(if pr & 32 != 0 {
            TileAllocation::PerTile
        } else {
            TileAllocation::Global
        });
    if ht {
        builder = builder.block_style(BlockStyle::HT);
    }
    // Each component's own parameters, from two bytes, and whether each
    // takes the reversible wavelet.
    let mut wavelets = vec![reversible; n];
    for (k, [a, z]) in [[p0, p1], [p2, p3], [p4, p5], [p6, p7]]
        .into_iter()
        .take(n)
        .enumerate()
    {
        if a & 1 == 0 {
            continue;
        }
        let mut own = ComponentParams::new();
        if a & 2 != 0 {
            own = own.levels(a >> 2 & 7);
        }
        if a & 32 != 0 {
            wavelets[k] = a & 64 != 0;
            own = own.reversible(wavelets[k]);
        }
        if z & 1 != 0 {
            own = own.code_blocks(4 << (z >> 1 & 3), 4 << (z >> 3 & 3));
        }
        if z & 32 != 0 {
            // Part 1's flags, or HT code-blocks, which take the
            // vertically causal one alone.
            let bits = if a & 128 != 0 {
                0x40 | z & 0x08
            } else {
                z & 0x1F
            };
            own = own.block_style(BlockStyle::from_bits(bits).expect("a style"));
        }
        if z & 64 != 0 {
            own = own.precincts(&[(1, 1), (2, 3)]);
        }
        if z & 128 != 0 {
            own = own.quantisation(
                Quantisation::new()
                    .guard_bits(1 + (z >> 1 & 3))
                    .step(1.0 / 128.0),
            );
        }
        builder = builder.component(k as u16, own);
    }
    // Progression changes: none, or the packets split in two by
    // resolution, component or layer, each part in an order of its own.
    let resolutions = levels + 1;
    let at = poc >> 4;
    let first = PROGRESSIONS[usize::from(poc & 7) % 5];
    let second = PROGRESSIONS[usize::from(pr >> 6) % 5];
    let nc = n as u16;
    let changes: Vec<ProgressionChange> = match (poc >> 3 & 1) | (t >> 6 & 2) {
        0 => vec![],
        1 => {
            let r = at % (resolutions + 1);
            vec![
                ProgressionChange::new(first, 0..r, 0..nc, layer_count),
                ProgressionChange::new(second, r..resolutions, 0..nc, layer_count),
            ]
        }
        2 => {
            let k = u16::from(at) % (nc + 1);
            vec![
                ProgressionChange::new(first, 0..resolutions, 0..k, layer_count),
                ProgressionChange::new(second, 0..resolutions, k..nc, layer_count),
            ]
        }
        _ => {
            let l = u16::from(at) % (layer_count + 1);
            vec![
                ProgressionChange::new(first, 0..resolutions, 0..nc, l),
                ProgressionChange::new(second, 0..resolutions, 0..nc, layer_count),
            ]
        }
    };
    if !changes.is_empty() {
        builder = builder.progression_changes(&changes);
    }
    if t & 1 != 0 {
        let (tw, th) = (u32::from(t >> 1 & 3) * 8 + 8, u32::from(t >> 3 & 7) * 4 + 8);
        builder = builder.tiles(Tiles::new(tw, th).offset(x0.min(1), y0.min(1)));
    }
    let params = match builder.build() {
        Ok(params) => params,
        // Parameters outside their own ranges.
        Err(Error::InvalidParameter(_)) => return,
        Err(e) => panic!("{e}"),
    };
    let bytes = match Encoder::new(params.clone()).encode(&image) {
        Ok(bytes) => bytes,
        // A combination the encoder refuses, or more than the image allows.
        Err(Error::InvalidParameter(_) | Error::LimitExceeded { .. }) => return,
        Err(e) => panic!("{e}"),
    };

    // An encoder that encoded first, then with these parameters, on one
    // thread and on several: the same bytes, or on threads a refusal of
    // the memory they take.
    let side = u32::from(before >> 2) + 1;
    let rgb: Vec<u8> = samples
        .iter()
        .cycle()
        .take((side * side * 3) as usize)
        .copied()
        .collect();
    let mut encoder = match before & 3 {
        0 => Encoder::new(EncodeParams::second_life()),
        1 => Encoder::new(EncodeParams::new()),
        2 => Encoder::new(
            EncodeParams::builder()
                .levels(2)
                .code_blocks(4, 4)
                .tiles(Tiles::new(8, 8))
                .tile_allocation(TileAllocation::PerTile)
                .layers(&[Layer::Bytes(100), Layer::Bytes(400), Layer::All])
                .build()
                .expect("the parameters are in range"),
        ),
        _ => Encoder::new(params.clone()),
    };
    if before & 3 == 3 {
        assert!(
            encoder.encode(&image).as_ref() == Ok(&bytes),
            "an encoder encoding again wrote other bytes"
        );
    } else {
        let _ = encoder.encode(&ImageRef::new(&rgb, side, side, side as usize * 3, 3));
        encoder.set_params(params);
    }
    match encoder.encode(&image) {
        Ok(again) => assert!(
            again == bytes,
            "an encoder that encoded before wrote other bytes"
        ),
        Err(e) => panic!("an encoder that encoded before: {e}"),
    }
    let threads = usize::from(fl >> 5 & 3) + 2;
    let pool = ScopedThreads::new(threads);
    match encoder.on(&pool).encode(&image) {
        Ok(spread) => assert!(spread == bytes, "{threads} threads wrote other bytes"),
        Err(Error::LimitExceeded { .. }) => {}
        Err(e) => panic!("on {threads} threads: {e}"),
    }

    // The codestream parses and decodes strictly at every discard that
    // leaves every component a sample, with every number of layers.
    let cs = match Codestream::parse(&bytes, Mode::Strict) {
        Ok(cs) => cs,
        Err(e) => panic!("the output does not parse strictly: {e}"),
    };
    assert_eq!(cs.info().layers, layer_count);
    let mut decoder = Decoder::new();
    for reduce in 0..=cs.max_reduce() {
        let holds = |lo: u32, len: u32, d: u8| {
            let step = u32::from(d) << reduce;
            (lo + len).div_ceil(step) > lo.div_ceil(step)
        };
        if !dims
            .iter()
            .all(|&(_, _, dx, dy)| holds(x0, w, dx) && holds(y0, h, dy))
        {
            break;
        }
        for l in 1..=layer_count {
            let req = DecodeRequest::new().reduce(reduce).layers(l);
            if let Err(e) = decoder.decode_planes(&cs, &bytes, &req) {
                panic!("discarding {reduce} levels, {l} layers: {e}");
            }
        }
    }
    // Every component reversible and every pass kept: the image again.
    if wavelets.iter().all(|&r| r) && layers.last() == Some(&Layer::All) {
        let decoded = decoder
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .expect("decodes to planes");
        assert_eq!(decoded.planes().len(), planes.len(), "planes decoded");
        for (k, (plane, want)) in decoded.planes().iter().zip(&planes).enumerate() {
            let (cw, ch, _, _) = dims[k];
            assert_eq!((plane.width(), plane.height()), (cw, ch), "component {k}");
            for (i, &v) in want.iter().enumerate() {
                let i = i as u32;
                assert_eq!(plane.get(i % cw, i / cw), v, "component {k} sample {i}");
            }
        }
    }
});
