use super::*;
use crate::{Codestream, DecodeRequest, Decoder, Mode, PixelFormat};
use proptest::prelude::*;

/// A synthetic texture: smooth gradients, a few hard edges and some noise,
/// each channel different.
fn texture(w: u32, h: u32, channels: u8, seed: u32) -> Vec<u8> {
    let mut s = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    let mut out = Vec::with_capacity((w * h * u32::from(channels)) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..u32::from(channels) {
                s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = (s >> 24) as i32 % 9 - 4;
                let (x, y, c) = (x as i32, y as i32, c as i32);
                let span = (w.max(h) / 4 + 1) as i32;
                let grad = (x * (40 + 30 * c) + y * (70 - 20 * c)).abs() / span;
                let edge = if (x / 7 + y / 11 + c) % 3 == 0 { 60 } else { 0 };
                let v = 40 + (grad % 150) + edge + noise;
                out.push(v.clamp(0, 255) as u8);
            }
        }
    }
    out
}

fn decode_all(bytes: &[u8], reduce: u8) -> (Vec<u8>, u32, u32) {
    let cs = Codestream::parse(bytes, Mode::Strict).expect("parses strictly");
    let channels = cs.components().len().min(4) as u16;
    let format = PixelFormat::from_channels(usize::from(channels), 8).unwrap();
    let req = DecodeRequest::new()
        .reduce(reduce)
        .components(0..channels)
        .format(format);
    let img = Decoder::new().decode(&cs, bytes, &req).expect("decodes");
    let (w, h) = (img.width(), img.height());
    (img.as_u8().unwrap().to_vec(), w, h)
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let mse = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| {
            let d = f64::from(x) - f64::from(y);
            d * d
        })
        .sum::<f64>()
        / a.len() as f64;
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0 * 255.0 / mse).log10()
    }
}

#[test]
fn lossless_round_trips() {
    for (w, h, n) in [
        (1, 1, 1),
        (4, 4, 3),
        (17, 5, 4),
        (64, 64, 3),
        (100, 37, 2),
        (130, 70, 5),
    ] {
        let px = texture(w, h, n, w * 31 + h);
        // Opaque alpha is dropped, so give the alpha some transparency.
        let mut px = px;
        if n == 2 || n == 4 {
            px[usize::from(n) - 1] = 0;
        }
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let mut enc = Encoder::new(EncodeParams::second_life().reversible(true));
        let bytes = enc.encode(&image).unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.info().levels, 5);
        assert!(cs.info().reversible);
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &DecodeRequest::new())
            .unwrap();
        for c in 0..usize::from(n) {
            let plane = &planes.planes()[c];
            for y in 0..h {
                for x in 0..w {
                    let want = px[((y * w + x) * u32::from(n)) as usize + c];
                    assert_eq!(
                        plane.get(x, y),
                        i64::from(want),
                        "{w}x{h}x{n} component {c} at ({x}, {y})"
                    );
                }
            }
        }
    }
}

#[test]
fn layers_land_on_their_sizes() {
    let (w, h, n) = (256u32, 256u32, 3u8);
    let px = texture(w, h, n, 7);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, n);
    let params = EncodeParams::second_life()
        .quality_cap(None)
        .weighting(Weighting::Off);
    let mut enc = Encoder::new(params);
    let bytes = enc.encode(&image).unwrap();
    let report = enc.report().clone();
    assert_eq!(
        report.targets,
        [Some(600), Some(2000), Some(8000), Some(24576)]
    );
    assert_eq!(*report.ends.last().unwrap() as usize, bytes.len());
    for (t, &e) in report.targets.iter().zip(&report.ends) {
        let t = t.unwrap();
        assert!(e <= t, "{e} over {t}");
        assert!(e as f64 >= t as f64 * 0.98, "{e} well under {t}");
    }
    // Each layer's prefix holds that layer whole.
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.info().layers, 4);
    for (l, &e) in report.ends.iter().enumerate() {
        let prefix = &bytes[..e as usize];
        let cs = Codestream::parse(prefix, Mode::Lenient).unwrap();
        let reach = cs.reach(prefix).unwrap();
        assert!(
            reach.layers(0).unwrap() as usize > l,
            "layer {l}: {reach:?}"
        );
    }
    let (out, ..) = decode_all(&bytes, 0);
    let q = psnr(&out, &px);
    assert!(q > 30.0, "{q} dB");
}

#[test]
fn quality_rises_with_rate_to_the_steps_limit() {
    let (w, h, n) = (128u32, 128u32, 3u8);
    let px = texture(w, h, n, 3);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, n);
    let mut last = 0.0;
    for rate in [0.0625, 0.125, 0.25, 0.5, 2.0] {
        let params = EncodeParams::second_life()
            .quality_cap(None)
            .weighting(Weighting::Off)
            .rate(rate);
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let (out, ..) = decode_all(&bytes, 0);
        let q = psnr(&out, &px);
        assert!(q > last, "{rate}: {q} dB after {last}");
        last = q;
    }
    // Every pass: within the fine steps' error, about 51 dB.
    assert!(last > 49.0, "{last} dB");
}

#[test]
fn skipping_passes_leaves_every_layer_as_it_was() {
    // Small images, which the quality cap ends but skipping must not
    // touch, and one large enough for the last layer's budget to bound
    // what is skipped.
    for (w, h, n, seed) in [
        (64u32, 64u32, 3u8, 1u32),
        (64, 64, 4, 2),
        (128, 128, 3, 3),
        (96, 48, 1, 4),
        (512, 512, 3, 5),
    ] {
        let mut px = texture(w, h, n, seed);
        if n == 4 {
            px[3] = 0;
        }
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let layers = |skip: bool| {
            let params = EncodeParams::second_life().pass_skipping(skip);
            let mut enc = Encoder::new(params);
            let bytes = enc.encode(&image).unwrap();
            enc.report()
                .ends
                .iter()
                .map(|&e| {
                    let prefix = &bytes[..e as usize];
                    let cs = Codestream::parse(prefix, Mode::Lenient).unwrap();
                    let req = DecodeRequest::new()
                        .components(0..u16::from(n.min(4)))
                        .format(PixelFormat::from_channels(usize::from(n.min(4)), 8).unwrap());
                    let img = Decoder::new().decode(&cs, prefix, &req).unwrap();
                    psnr(img.as_u8().unwrap(), &px)
                })
                .collect::<Vec<_>>()
        };
        let (skipped, every) = (layers(true), layers(false));
        assert_eq!(skipped.len(), every.len());
        for (l, (a, b)) in skipped.iter().zip(&every).enumerate() {
            assert!(
                (a - b).abs() < 0.1,
                "{w}x{h}x{n} layer {l}: {a} dB skipping, {b} dB coding every pass"
            );
        }
    }
}

#[test]
fn the_quality_cap_holds_the_image_error_whatever_the_weighting() {
    // A last layer twice the raw image: the cap, not the size, ends it.
    let (w, h, n) = (128u32, 128u32, 3u8);
    let px = texture(w, h, n, 5);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, n);
    let capped = |weighting| {
        let params = EncodeParams::second_life().weighting(weighting).rate(2.0);
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let (out, ..) = decode_all(&bytes, 0);
        (psnr(&out, &px), bytes.len())
    };
    let (plain, plain_len) = capped(Weighting::Off);
    for weighting in [
        Weighting::Chroma,
        Weighting::Distance(17.5),
        Weighting::Distance(52.0),
    ] {
        let (q, len) = capped(weighting);
        assert!(
            (q - plain).abs() < 0.05,
            "{weighting:?}: {q} dB against {plain}"
        );
        assert!(
            len.abs_diff(plain_len) * 100 < plain_len,
            "{weighting:?}: {len} bytes against {plain_len}"
        );
    }
}

/// Each layer ends within its size, or, where even its empty packets
/// overshoot it, takes nothing past them: one byte a packet (one precinct
/// a resolution), and the end of codestream marker after the last.
fn check_layer_ends(report: &Report) -> Result<(), String> {
    let packets = u64::from(report.components) * 6;
    let mut prev = report.header_bytes;
    for (l, (t, &e)) in report.targets.iter().zip(&report.ends).enumerate() {
        let last = l + 1 == report.ends.len();
        let empty = prev + packets + if last { 2 } else { 0 };
        if let Some(t) = *t
            && e > t
            && e != empty
        {
            return Err(format!(
                "layer {l}: {e} over {t}, empty would end at {empty}"
            ));
        }
        prev = e;
    }
    Ok(())
}

#[test]
fn a_layer_its_empty_packets_overshoot_takes_nothing() {
    // An eighth of the raw image 11 bytes past the 2000-byte layer: thirty
    // empty packets and the end marker cannot fit in the last layer.
    let (w, h, n) = (29u32, 111u32, 5u8);
    let px = texture(w, h, n, 0);
    let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
    let mut enc = Encoder::new(EncodeParams::second_life());
    let bytes = enc.encode(&image).unwrap();
    let report = enc.report();
    assert_eq!(report.targets, [Some(600), Some(2000), Some(2011)]);
    assert!(report.ends[2] > 2011);
    check_layer_ends(report).unwrap();
    for reduce in 0..=5 {
        decode_all(&bytes, reduce);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Every image encodes to a codestream that parses and decodes in strict
    /// mode at every discard, of the profile's structure.
    #[test]
    fn any_image_encodes_to_the_profile(
        w in 1u32..140, h in 1u32..140, n in 1u8..=5, seed: u32, reversible: bool,
    ) {
        let px = texture(w, h, n, seed);
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let mut enc = Encoder::new(EncodeParams::second_life().reversible(reversible).comment("pnj2k test"));
        let bytes = enc.encode(&image).unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let info = cs.info();
        prop_assert_eq!((info.width, info.height), (w, h));
        prop_assert_eq!(info.levels, 5);
        prop_assert_eq!(info.tiles, 1);
        prop_assert_eq!((info.code_block_width, info.code_block_height), (64, 64));
        prop_assert_eq!(cs.comments()[0].text(), Some("pnj2k test".into()));
        for reduce in 0..=5 {
            decode_all(&bytes, reduce);
        }
        // Every layer within its size, or empty where its packets alone
        // overshoot it, as a last layer just past the one before can.
        let checked = check_layer_ends(enc.report());
        prop_assert!(checked.is_ok(), "{}", checked.unwrap_err());
    }
}
