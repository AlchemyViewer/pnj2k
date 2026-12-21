use super::*;
use crate::{Codestream, DecodeRequest, Decoder, Mode, decode::PixelFormat};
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

/// The quality cap the tests set: a mean squared error of half a code
/// value squared, about 51 dB.
const CAP: f64 = 0.5;

/// A request for a decode in floating point: these tests measure the
/// encoder, through the decoder that adds the least of its own.
fn request() -> DecodeRequest<'static> {
    DecodeRequest::new().fixed_point(false)
}

fn decode_all(bytes: &[u8], reduce: u8) -> (Vec<u8>, u32, u32) {
    decode_in(bytes, reduce, Mode::Strict)
}

fn decode_in(bytes: &[u8], reduce: u8, mode: Mode) -> (Vec<u8>, u32, u32) {
    let cs = Codestream::parse(bytes, mode).expect("parses");
    let channels = cs.components().len().min(4) as u16;
    let format = PixelFormat::from_channels(usize::from(channels), 8).unwrap();
    let req = request()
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
        let mut enc = Encoder::new(
            EncodeParams::second_life()
                .into_builder()
                .reversible(true)
                .build()
                .unwrap(),
        );
        let bytes = enc.encode(&image).unwrap();
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        assert_eq!(cs.info().levels, 5);
        assert!(cs.info().reversible);
        let planes = Decoder::new()
            .decode_planes(&cs, &bytes, &request())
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
        .into_builder()
        .quality_cap(None)
        .weighting(Weighting::Off)
        .build()
        .unwrap();
    let mut enc = Encoder::new(params);
    let bytes = enc.encode(&image).unwrap();
    let report = enc.working.report.clone();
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
            .into_builder()
            .quality_cap(None)
            .weighting(Weighting::Off)
            .rate(rate)
            .build()
            .unwrap();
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
    // Small images, which skipping must not touch, with a quality cap to
    // end them and without, and one large enough for the last layer's
    // budget to bound what is skipped.
    for (w, h, n, seed, cap) in [
        (64u32, 64u32, 3u8, 1u32, Some(CAP)),
        (64, 64, 4, 2, Some(CAP)),
        (64, 64, 4, 2, None),
        (128, 128, 3, 3, Some(CAP)),
        (96, 48, 1, 4, None),
        (512, 512, 3, 5, Some(CAP)),
        (512, 512, 3, 5, None),
    ] {
        let mut px = texture(w, h, n, seed);
        if n == 4 {
            px[3] = 0;
        }
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let layers = |skip: bool| {
            let mut params = EncodeParams::second_life();
            params.quality_cap = cap;
            params.skip_passes = skip;
            let mut enc = Encoder::new(params);
            let bytes = enc.encode(&image).unwrap();
            enc.working
                .report
                .ends
                .iter()
                .map(|&e| {
                    let prefix = &bytes[..e as usize];
                    let cs = Codestream::parse(prefix, Mode::Lenient).unwrap();
                    let req = request()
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
                "{w}x{h}x{n}, cap {cap:?}, layer {l}: {a} dB skipping, {b} dB coding every pass"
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
        let params = EncodeParams::second_life()
            .into_builder()
            .weighting(weighting)
            .rate(2.0)
            .quality_cap(Some(CAP))
            .build()
            .unwrap();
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

/// No set of parameters has a quality cap unless a caller sets one: the
/// Second Life preset fills its layers as Part 1's defaults do, and a cap
/// set on it ends them sooner.
#[test]
fn no_preset_has_a_quality_cap() {
    assert_eq!(EncodeParams::new().quality_cap, None);
    assert_eq!(EncodeParams::second_life().quality_cap, None);
    // A last layer twice the raw image, which only a cap ends early.
    let (w, h, n) = (128u32, 128u32, 3u8);
    let px = texture(w, h, n, 9);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, n);
    let preset = || EncodeParams::second_life().into_builder().rate(2.0);
    let encode = |params: EncodeParamsBuilder| {
        let bytes = Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap();
        (psnr(&decode_all(&bytes, 0).0, &px), bytes)
    };
    let (plain, bytes) = encode(preset());
    assert!(
        bytes == encode(preset().quality_cap(None)).1,
        "no cap asked for"
    );
    let (capped, shorter) = encode(preset().quality_cap(Some(CAP)));
    assert!(shorter.len() < bytes.len() && capped < plain);
}

/// Each component of a codestream as it decodes, apart from the others
/// where no colour transform joins them.
fn components(bytes: &[u8]) -> Vec<crate::decode::Plane> {
    let cs = Codestream::parse(bytes, Mode::Strict).expect("parses");
    Decoder::new()
        .decode_planes(&cs, bytes, &request())
        .expect("decodes")
        .into_planes()
}

/// The quality cap is colour's. An image's alpha, the second component of
/// two or the fourth of four, has every pass a layer's size leaves it room
/// for, as with no cap; a last component that is no alpha is capped with
/// the rest.
#[test]
fn the_quality_cap_leaves_alpha_out() {
    // A last layer twice the raw image: the cap, not the size, ends the
    // colour, and nothing ends the alpha.
    let (w, h) = (128u32, 128u32);
    for n in 1..=5u8 {
        let px = texture(w, h, n, 11 + u32::from(n));
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let encode = |cap| {
            let params = EncodeParams::second_life()
                .into_builder()
                .rate(2.0)
                .quality_cap(cap)
                .build()
                .unwrap();
            Encoder::new(params).encode(&image).unwrap()
        };
        let (capped, free) = (encode(Some(CAP)), encode(None));
        assert!(capped.len() < free.len(), "{n} components");
        let (capped, free) = (components(&capped), components(&free));
        assert_eq!(capped.len(), usize::from(n));
        let alpha = match n {
            2 => Some(1),
            4 => Some(3),
            _ => None,
        };
        for (c, (capped, free)) in capped.iter().zip(&free).enumerate() {
            assert_eq!(
                capped == free,
                alpha == Some(c),
                "component {c} of {n}: as with no cap only where it is the alpha"
            );
        }
    }
}

/// Under a size that binds as well, for either kind of code-block: one
/// past where the cap would end the alpha's samples, and short of their
/// every pass. Where the colour codes to nothing the cap has nothing to
/// end, and the codestream is the one no cap gives, byte for byte.
#[test]
fn alpha_under_the_quality_cap_fills_each_layer_as_with_none() {
    let (w, h) = (128u32, 128u32);
    let cap = Some(CAP);
    for (n, style, size) in [
        (2u8, BlockStyle::NONE, 9216u32),
        (4, BlockStyle::NONE, 9216),
        (2, BlockStyle::HT, 11_264),
        (4, BlockStyle::HT, 11_264),
    ] {
        let at = format!("{n} components, {style:?}");
        let preset = |rate: f64| {
            EncodeParams::second_life()
                .into_builder()
                .block_style(style)
                .rate(rate)
        };
        // The alpha's samples as a grey image, which the cap does end.
        let grey: Vec<u8> = texture(w, h, 4, 23)
            .into_iter()
            .skip(3)
            .step_by(4)
            .collect();
        // Colour at the middle of its range is zero once level shifted.
        let mut px = vec![128; grey.len() * usize::from(n)];
        for (p, &a) in px.chunks_exact_mut(usize::from(n)).zip(&grey) {
            p[usize::from(n) - 1] = a;
        }
        let alone = |cap| {
            let image = ImageRef::new(&grey, w, h, w as usize, 1);
            let params = preset(2.0).quality_cap(cap).build().unwrap();
            Encoder::new(params).encode(&image).unwrap().len() as u32
        };
        let (ended, every) = (alone(cap), alone(None));
        assert!(ended * 21 < size * 20 && size * 21 < every * 20, "{at}");

        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let rate = f64::from(size) / f64::from(w * h * u32::from(n));
        let encode = |cap| {
            let params = preset(rate).quality_cap(cap).build().unwrap();
            let mut encoder = Encoder::new(params);
            let bytes = encoder.encode(&image).unwrap();
            let report = &encoder.working.report;
            assert_eq!(report.targets.last(), Some(&Some(u64::from(size))), "{at}");
            bytes
        };
        let (capped, free) = (encode(cap), encode(None));
        // The size is what ends the alpha, not the cap.
        let len = capped.len() as u32;
        assert!(len <= size && len * 100 >= size * 98, "{at}: {len}");
        assert!(capped == free, "{at}");
    }
}

/// The alpha is told by the components coded, whatever the image was handed
/// in as: planar components and 16-bit samples have theirs left out of the
/// cap too.
#[test]
fn the_quality_cap_leaves_the_alpha_of_planar_and_deep_images_out() {
    let (w, h) = (96u32, 64u32);
    let px = texture(w, h, 2, 31);
    let grey: Vec<u16> = px.iter().step_by(2).map(|&v| u16::from(v) << 4).collect();
    let alpha: Vec<u16> = px
        .iter()
        .skip(1)
        .step_by(2)
        .map(|&v| u16::from(v) << 4)
        .collect();
    let params = |cap| EncodeParams::builder().quality_cap(cap).build().unwrap();
    let cap = Some(CAP);
    // Two planes of 12 bits.
    let planar = |cap| {
        let comps = [
            PlaneRef::new(grey.as_slice(), w, h, w as usize).precision(12, false),
            PlaneRef::new(alpha.as_slice(), w, h, w as usize).precision(12, false),
        ];
        Encoder::new(params(cap))
            .encode(&PlanarImage::new(w, h, &comps))
            .unwrap()
    };
    // The same samples interleaved.
    let both: Vec<u16> = grey
        .iter()
        .zip(&alpha)
        .flat_map(|(&g, &a)| [g, a])
        .collect();
    let deep = |cap| {
        let image = ImageRef16::new(&both, w, h, (w * 2) as usize, 2).precision(12);
        Encoder::new(params(cap)).encode(&image).unwrap()
    };
    for (name, capped, free) in [
        ("planar", planar(cap), planar(None)),
        ("16-bit", deep(cap), deep(None)),
    ] {
        assert!(capped.len() < free.len(), "{name}");
        let (capped, free) = (components(&capped), components(&free));
        assert!(capped[0] != free[0], "{name}: the grey is capped");
        assert!(capped[1] == free[1], "{name}: the alpha is not");
    }
}

/// The hull of passes removing `gains` at cumulative lengths `lens`, with
/// unit weight and no floor, as (passes, bytes, slope).
fn hull(gains: &[f64], lens: &[u32], reversible: bool) -> Vec<(u8, u32, u16)> {
    let passes: Vec<PassOut> = gains
        .iter()
        .map(|&gain| PassOut {
            gain,
            ..PassOut::default()
        })
        .collect();
    let mut out = Vec::new();
    hull_points(&passes, lens, (1.0, 1.0), reversible, 0, &mut out);
    out.iter().map(|p| (p.passes, p.len, p.slope)).collect()
}

#[test]
fn a_lossless_tail_that_removes_nothing_and_costs_nothing_joins_the_last_point() {
    let points = [(1, 10, log_slope(0.4)), (4, 20, log_slope(0.1))];
    // Trailing passes that remove nothing, or add error, in no new bytes.
    for gains in [[4.0, 1.0, 0.0, 0.0], [4.0, 1.0, 0.0, -0.5]] {
        assert_eq!(hull(&gains, &[10, 20, 20, 20], true), points, "{gains:?}");
    }
    // A lossy block keeps only the points that remove error.
    assert_eq!(
        hull(&[4.0, 1.0, 0.0, 0.0], &[10, 20, 20, 20], false),
        [(1, 10, log_slope(0.4)), (2, 20, log_slope(0.1))]
    );
}

#[test]
fn a_lossless_tail_that_removes_nothing_at_a_cost_is_taken_last() {
    assert_eq!(
        hull(&[4.0, 1.0, 0.0, 0.0], &[10, 20, 25, 30], true),
        [(1, 10, log_slope(0.4)), (2, 20, log_slope(0.1)), (4, 30, 1),]
    );
}

#[test]
fn only_a_pass_that_removes_error_in_no_bytes_has_the_highest_slope() {
    // A first pass of no bytes is taken by any threshold; the rest of the
    // hull stays below it.
    assert_eq!(
        hull(&[1.0, 4.0], &[0, 10], true),
        [(1, 0, u16::MAX), (2, 10, log_slope(0.4))]
    );
    for (gains, lens) in [
        ([4.0, 1.0, 0.0], [10, 20, 20]),
        ([4.0, 0.0, 0.0], [10, 10, 10]),
        ([4.0, -1.0, 0.0], [10, 10, 12]),
    ] {
        let h = hull(&gains, &lens, true);
        assert!(
            h.iter().all(|p| p.2 < u16::MAX),
            "{gains:?} at {lens:?}: {h:?}"
        );
        assert_eq!(h.last().map(|p| p.0), Some(3), "{gains:?} at {lens:?}");
    }
}

/// The hull [`hull_points`] builds, as a plain model: its points kept in a
/// list that grows as it needs.
fn hull_model(
    passes: &[PassOut],
    lens: &[u32],
    (weight, plain): (f64, f64),
    reversible: bool,
    floor: u16,
) -> Vec<(u8, u32, u16, u32)> {
    // Each point with the error its segment, from the point before,
    // removes.
    let mut pts: Vec<(u8, u32, f64)> = vec![(0, 0, 0.0)];
    let slope = |a: (u8, u32, f64), b: (u8, u32, f64)| {
        let gain = b.2;
        if b.1 != a.1 {
            gain / f64::from(b.1 - a.1)
        } else if gain > 0.0 {
            f64::INFINITY
        } else {
            0.0
        }
    };
    let mut d = 0.0;
    for (k, (p, &len)) in passes.iter().zip(lens).enumerate() {
        d += p.gain * weight;
        if d <= 0.0 {
            continue;
        }
        let mut new = (k as u8 + 1, len, d);
        d = 0.0;
        while pts.len() >= 2
            && slope(pts[pts.len() - 1], new) >= slope(pts[pts.len() - 2], pts[pts.len() - 1])
        {
            new.2 += pts.pop().unwrap().2;
        }
        pts.push(new);
    }
    let total = passes.len() as u8;
    if reversible && total > 0 && pts.last().unwrap().0 != total {
        let len = lens.last().copied().unwrap_or(0);
        let kept = pts.len();
        let last = pts.last_mut().unwrap();
        if kept > 1 && last.1 == len {
            last.0 = total;
        } else {
            pts.push((total, len, d));
        }
    }
    let mut out: Vec<(u8, u32, u16, u32)> = Vec::new();
    let mut removed = 0.0;
    for i in 1..pts.len() {
        let s = log_slope(slope(pts[i - 1], pts[i]));
        if s <= floor {
            break;
        }
        while out.last().is_some_and(|q| q.2 <= s) {
            out.pop();
        }
        removed += pts[i].2;
        out.push((
            pts[i].0,
            pts[i].1,
            s,
            ((removed / weight * plain) as f32).to_bits(),
        ));
    }
    out
}

/// A block of many bit-planes keeps a point for each pass that removes
/// error, however far below the first pass's gain it lies: gains that fall
/// by four a pass over 40 passes span 2^80, and a running total of them in
/// an `f64` stops moving past 2^53 of the first. Each segment's slope is
/// its own gain over its bytes.
#[test]
fn a_low_planes_gain_is_not_lost_against_a_high_one() {
    let gains: Vec<f64> = (0..40).rev().map(|k| 4f64.powi(k)).collect();
    let lens: Vec<u32> = (1..=40).map(|k| 10 * k).collect();
    for reversible in [false, true] {
        let got = hull(&gains, &lens, reversible);
        let want: Vec<(u8, u32, u16)> = (0..40)
            .map(|k| (k as u8 + 1, lens[k], log_slope(gains[k] / 10.0)))
            .collect();
        assert_eq!(got, want, "reversible {reversible}");
    }
    // A pass that adds error, then two that remove it, far down.
    let mut gains: Vec<f64> = (0..30).rev().map(|k| 4f64.powi(k + 10)).collect();
    gains.extend([-3.0, 2.0, 2.0]);
    let lens: Vec<u32> = (1..=33).map(|k| 10 * k).collect();
    let got = hull(&gains, &lens, false);
    assert_eq!(got.len(), 31, "{got:?}");
    assert_eq!(got[30], (33, 330, log_slope(1.0 / 30.0)));
}

/// Blocks of every number of passes, either side of those whose points
/// lie on the stack, with gains and lengths of every kind (passes that
/// remove nothing, add error, or cost no bytes), make the hull the plain
/// model makes, bit for bit.
#[test]
fn hulls_of_any_length_are_the_plain_models() {
    let mut s = 0x2545_f491u32;
    let mut next = |m: u32| {
        s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (s >> 8) % m
    };
    for count in 0..=140usize {
        for trial in 0..12 {
            let passes: Vec<PassOut> = (0..count)
                .map(|_| PassOut {
                    gain: match next(8) {
                        0 => 0.0,
                        1 => -(f64::from(next(100)) / 7.0),
                        _ => f64::from(next(10_000)) / 3.0,
                    },
                    ..PassOut::default()
                })
                .collect();
            let mut len = 0u32;
            let lens: Vec<u32> = (0..count)
                .map(|_| {
                    len += if next(4) == 0 { 0 } else { next(300) };
                    len
                })
                .collect();
            let weight = (f64::from(next(1000)) + 1.0) / 250.0;
            let plain = (f64::from(next(1000)) + 1.0) / 900.0;
            let floor = if trial % 3 == 0 {
                0
            } else {
                log_slope(f64::from(next(64)) / 16.0)
            };
            for reversible in [false, true] {
                let mut out = vec![Point {
                    passes: 9,
                    len: 9,
                    slope: 9,
                    removed: 9.0,
                }];
                hull_points(&passes, &lens, (weight, plain), reversible, floor, &mut out);
                let got: Vec<(u8, u32, u16, u32)> = out[1..]
                    .iter()
                    .map(|p| (p.passes, p.len, p.slope, p.removed.to_bits()))
                    .collect();
                let want = hull_model(&passes, &lens, (weight, plain), reversible, floor);
                assert_eq!(got, want, "{count} passes, trial {trial}, {reversible}");
                assert_eq!(out[0].passes, 9, "the points before it are kept");
            }
        }
    }
}

/// The largest size of the layers' targets is had only where every
/// target is a size.
#[test]
fn the_largest_size_is_had_where_every_target_is_one() {
    use Target::{All, Bytes, Psnr, Slope};
    assert_eq!(largest_size(&[]), None);
    assert_eq!(largest_size(&[Bytes(600)]), Some(600));
    assert_eq!(
        largest_size(&[Bytes(600), Bytes(9000), Bytes(2000)]),
        Some(9000)
    );
    for last in [All, Slope(30_000), Psnr(40.0)] {
        assert_eq!(largest_size(&[Bytes(600), Bytes(2000), last]), None);
        assert_eq!(largest_size(&[last, Bytes(600)]), None);
    }
}

/// An encoder whose tiles were laid out for other images lays out each
/// image's in their storage, and codes it to the bytes, and counts its
/// layouts as, a new encoder does: more tiles and fewer, larger and
/// smaller, and after an encode refused part of the way through its tiles.
#[test]
fn tiles_laid_out_again_are_as_tiles_laid_out_anew() {
    let images: Vec<(u32, u32, u8)> = vec![
        (300, 200, 4),
        (40, 24, 3),
        (130, 70, 3),
        (300, 200, 4),
        (17, 9, 1),
        (64, 64, 3),
    ];
    for tiled in [false, true] {
        let mut builder = EncodeParams::second_life().into_builder();
        if tiled {
            builder = builder.tiles(Tiles::new(64, 64));
        }
        let params = builder.build().unwrap();
        let mut used = Encoder::new(params.clone());
        for (i, &(w, h, n)) in images.iter().enumerate() {
            let px = texture(w, h, n, i as u32);
            let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
            let mut fresh = Encoder::new(params.clone());
            let want = fresh.encode(&image).unwrap();
            let got = used.encode(&image).unwrap();
            let what = format!("{w}x{h}x{n}, tiled {tiled}");
            assert!(got == want, "{what}");
            assert_eq!(used.working.counted, fresh.working.counted, "{what}");
            let held = |e: &Encoder| -> Vec<u64> {
                e.working
                    .coded
                    .tiles
                    .iter()
                    .map(|t| t.layout.layout_bytes())
                    .collect()
            };
            assert_eq!(held(&used), held(&fresh), "{what}");
            // Refused with the layouts of half its tiles laid, which lent
            // their storage, the next image is coded as before.
            let (laid, _) = fresh.working.counted;
            used.working.most_laid = Some(laid / 2);
            assert!(used.encode(&image).is_err(), "{what}");
            used.working.most_laid = None;
        }
    }
}

/// A flat 100, raised by `d` at one sample per code-block of the finest HH
/// band, which the 5/3 leaves as that band's only coefficient.
fn dots(side: u32, d: u8) -> Vec<u8> {
    let mut px = vec![100u8; (side * side) as usize];
    let blocks = side / 2 / 64;
    for by in 0..blocks {
        for bx in 0..blocks {
            let (x, y) = (2 * (bx * 64 + 32) + 1, 2 * (by * 64 + 32) + 1);
            px[(y * side + x) as usize] = 100 + d;
        }
    }
    px
}

#[test]
fn a_lossless_first_layer_holds_the_image_however_many_blocks_end_in_nothing() {
    // Each HH1 block codes 6 or 7 (binary 110 or 111) as a pass whose
    // refinements remove nothing at the end of its codeword.
    for d in [6u8, 7] {
        let side = 1024;
        let px = dots(side, d);
        let image = ImageRef::new(&px, side, side, side as usize, 1);
        let params = EncodeParams::second_life()
            .into_builder()
            .reversible(true)
            .content(Content::Data)
            .build()
            .unwrap();
        let mut enc = Encoder::new(params);
        let bytes = enc.encode(&image).unwrap();
        let first = enc.working.report.ends[0] as usize;
        let (out, ..) = decode_in(&bytes[..first], 0, Mode::Lenient);
        let q = psnr(&out, &px);
        assert!(
            q > 40.0,
            "d = {d}: layer 1 of {first} bytes at {q} dB, threshold {}",
            enc.working.report.thresholds[0]
        );
    }
}

#[test]
fn the_bound_on_the_last_threshold_is_never_above_it() {
    // One segment of 100 bytes against a budget of 50: any threshold below
    // its slope takes it and overfills the layer, so the threshold is at
    // least its slope, and the bound must not be above it.
    for slope in [1u16, 1000, 1007, 1008, 1015, 32768, 65520, 65534, 65535] {
        let mut forecast = vec![0u64; FORECAST_BUCKETS];
        forecast[(usize::from(slope) * FORECAST_BUCKETS) >> 16] += 100;
        let bound = lower_bound(&forecast, 50);
        assert!(bound <= slope, "{slope}: bound {bound}");
        assert!(slope - bound < 16, "{slope}: bound {bound}");
        assert_eq!(lower_bound(&forecast, 100), 0, "{slope}");
    }
}

/// The registration and body of a codestream's first COM segment.
fn comment_of(bytes: &[u8]) -> (u16, &[u8]) {
    let at = bytes.windows(2).position(|w| w == [0xFF, 0x64]).unwrap();
    let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
    let rcom = u16::from_be_bytes([bytes[at + 4], bytes[at + 5]]);
    (rcom, &bytes[at + 6..at + 2 + len])
}

#[test]
fn a_comment_is_written_in_latin_9() {
    let px = texture(8, 8, 1, 1);
    let image = ImageRef::new(&px, 8, 8, 8, 1);
    let encode = |text: &str| {
        EncodeParams::second_life()
            .into_builder()
            .comment(text)
            .build()
            .and_then(|params| Encoder::new(params).encode(&image))
    };
    let bytes = encode("caf\u{e9} \u{20ac}5 \u{152}uvre \u{fe}").unwrap();
    assert_eq!(comment_of(&bytes), (1, &b"caf\xE9 \xA45 \xBCuvre \xFE"[..]));
    // Its length is counted in Latin-9.
    encode(&"\u{e9}".repeat(65_531)).unwrap();
    encode(&"\u{e9}".repeat(65_532)).unwrap_err();
}

#[test]
fn a_comment_latin_9_cannot_hold_is_refused() {
    let px = texture(8, 8, 1, 1);
    let image = ImageRef::new(&px, 8, 8, 8, 1);
    // Latin-9 put the euro sign, among others, where Latin-1 had the
    // currency sign.
    for text in ["\u{a4}", "price \u{bd}", "\u{65e5}\u{672c}", "\u{1f600}"] {
        assert!(
            refused(EncodeParams::second_life().into_builder().comment(text)),
            "{text}"
        );
    }
    // A COM marker segment holds 65,531 bytes of comment.
    let longest = "a".repeat(65_531);
    let params = EncodeParams::second_life()
        .into_builder()
        .comment(&longest)
        .build()
        .unwrap();
    Encoder::new(params).encode(&image).unwrap();
    let text = longest + "a";
    assert!(refused(
        EncodeParams::second_life().into_builder().comment(&text)
    ));
    let params = EncodeParams::second_life()
        .into_builder()
        .comment_bytes(text.as_bytes());
    assert!(refused(params));
    // Bytes are taken as they are.
    let params = EncodeParams::second_life()
        .into_builder()
        .comment_bytes(&[0xA4])
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    assert_eq!(comment_of(&bytes), (1, &[0xA4u8][..]));
}

/// Lcom is 5 to 65,535 (T.800 Table A.43): a COM marker segment holds
/// Rcom and at least a byte of comment, so an empty comment, however it
/// is given, has no segment to be written in and writes none. The
/// codestream is the one with no such comment, and parses strictly. A
/// byte is enough for a segment.
#[test]
fn an_empty_comment_writes_no_segment() {
    let px = texture(8, 8, 1, 1);
    let image = ImageRef::new(&px, 8, 8, 8, 1);
    let encode = |b: EncodeParamsBuilder| Encoder::new(b.build().unwrap()).encode(&image).unwrap();
    let b = || EncodeParams::second_life().into_builder();
    let strict = |bytes: &[u8]| {
        let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
        assert_eq!(cs.warnings(), &[] as &[crate::Warning]);
        cs.comments().len()
    };
    let none = encode(b());
    for empty in [
        b().comment(""),
        b().comment_bytes(&[]),
        b().binary_comment(&[]),
        b().comment("").binary_comment(&[]),
    ] {
        let bytes = encode(empty);
        assert!(bytes == none);
        assert_eq!(strict(&bytes), 0);
    }
    let one = encode(b().comment("a"));
    let bytes = encode(b().binary_comment(&[]).comment("a").comment(""));
    assert!(bytes == one);
    assert_eq!(strict(&bytes), 1);
    let bytes = encode(b().binary_comment(&[0]));
    assert_eq!(comment_of(&bytes), (0, &[0u8][..]));
    assert_eq!(strict(&bytes), 1);
}

#[test]
fn a_comment_reads_back_as_it_was_written() {
    let px = texture(8, 8, 1, 1);
    let image = ImageRef::new(&px, 8, 8, 8, 1);
    let text = "Caf\u{e9} \u{152}uvre, 5 \u{20ac}, \u{160}ibenik, \u{17d}ut, \u{178}";
    let params = EncodeParams::second_life()
        .into_builder()
        .comment(text)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.comments()[0].text().as_deref(), Some(text));
}

#[test]
fn encoding_into_a_buffer_reuses_it() {
    let (w, h) = (40u32, 30u32);
    let px = texture(w, h, 3, 9);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for params in [
        EncodeParams::second_life(),
        EncodeParams::second_life()
            .into_builder()
            .reversible(true)
            .content(Content::Normal)
            .build()
            .unwrap(),
    ] {
        let mut enc = Encoder::new(params);
        let want = enc.encode(&image).unwrap();
        let mut out = Vec::with_capacity(1 << 16);
        out.extend_from_slice(b"held before");
        let at = out.as_ptr();
        enc.encode_into(&image, &mut out).unwrap();
        assert_eq!(out, want);
        assert_eq!(out.as_ptr(), at);
        // An error leaves it empty.
        let bad = ImageRef::new(&px, w, h, 1, 3);
        assert!(enc.encode_into(&bad, &mut out).is_err());
        assert_eq!(out, [] as [u8; 0]);
        assert_eq!(out.as_ptr(), at);
    }
}

#[test]
fn encoding_errors_preserve_parameters_and_the_previous_report() {
    let pixels = texture(8, 8, 1, 9);
    let image = ImageRef::new(&pixels, 8, 8, 8, 1);
    let params = EncodeParams::builder()
        .reversible(true)
        .roi(Roi::new().mask(8, 8, vec![true; 64]))
        .build()
        .unwrap();
    let mut enc = Encoder::new(params);
    let expected = enc.encode(&image).unwrap();
    let report = enc.working.report.clone();
    let mask_address = enc
        .params()
        .roi
        .as_ref()
        .unwrap()
        .mask
        .as_ref()
        .unwrap()
        .2
        .as_ptr();
    let small = ImageRef::new(&pixels, 2, 2, 2, 1);
    let component = [PlaneRef::new(&*pixels, 2, 2, 2)];
    let small_planes = PlanarImage::new(2, 2, &component);
    for planar in [false, true] {
        let mut out = expected.clone();
        let result = if planar {
            enc.encode_into(&small_planes, &mut out)
        } else {
            enc.encode_into(&small, &mut out)
        };
        assert!(matches!(result, Err(Error::InvalidParameter(_))));
        assert_eq!(out, [] as [u8; 0]);
        assert_eq!(enc.working.report.ends, report.ends);
        assert_eq!(enc.working.report.targets, report.targets);
        assert_eq!(enc.working.report.thresholds, report.thresholds);
        assert_eq!(
            enc.params()
                .roi
                .as_ref()
                .unwrap()
                .mask
                .as_ref()
                .unwrap()
                .2
                .as_ptr(),
            mask_address
        );
        assert_eq!(enc.encode(&image).unwrap(), expected);
    }
    let component = [PlaneRef::new(&*pixels, 8, 8, 8)];
    assert_eq!(
        enc.encode(&PlanarImage::new(8, 8, &component)).unwrap(),
        expected
    );
}

#[test]
fn a_lossless_normal_map_keeps_the_smaller_transform() {
    let (w, h) = (96u32, 80u32);
    let grey: Vec<u8> = texture(w, h, 1, 3).iter().flat_map(|&v| [v; 3]).collect();
    // Unrelated channels, which the RCT's differences only widen.
    let apart: Vec<u8> = texture(w, h, 3, 4)
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .flat_map(|(i, p)| [p[0], p[1].wrapping_mul(7), (i as u8).wrapping_mul(29)])
        .collect();
    let mixed = texture(w, h, 3, 5);
    for (px, rct) in [(&grey, Some(true)), (&apart, Some(false)), (&mixed, None)] {
        let image = ImageRef::new(px, w, h, (w * 3) as usize, 3);
        let lossless = EncodeParams::second_life().into_builder().reversible(true);
        let len = |content| {
            let mut enc = Encoder::new(lossless.clone().content(content).build().unwrap());
            (
                enc.encode(&image).unwrap().len(),
                enc.working.report.colour_transform,
            )
        };
        let (on, _) = len(Content::Colour);
        let (off, _) = len(Content::Data);
        let (normal, used) = len(Content::Normal);
        assert!(
            normal * 100 <= on.min(off) * 101,
            "{normal} bytes against {on} with the RCT and {off} without"
        );
        if let Some(rct) = rct {
            assert_eq!(used, rct, "{on} with the RCT, {off} without");
        }
    }
}

/// Whether `params` are refused when built, as out of their ranges whatever
/// the image.
fn refused(params: EncodeParamsBuilder) -> bool {
    matches!(params.build(), Err(Error::InvalidParameter(_)))
}

#[test]
fn a_rate_that_is_not_finite_and_positive_is_refused() {
    for rate in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, 0.0, -0.0, -1.0] {
        assert!(
            refused(EncodeParams::second_life().into_builder().rate(rate)),
            "{rate}"
        );
    }
}

/// A layer's slope is a finite number of at least 0, and its PSNR a finite
/// number: a target otherwise is refused when built, its message saying
/// which, so that a negative slope is not called "not a finite number".
#[test]
fn a_layer_target_not_finite_or_a_negative_slope_is_refused_as_such() {
    let message = |layer: Layer| match EncodeParams::builder().layers(&[layer]).build() {
        Err(Error::InvalidParameter(m)) => m,
        other => panic!("{layer:?}: {other:?}"),
    };
    for layer in [
        Layer::Slope(f64::NAN),
        Layer::Slope(f64::INFINITY),
        Layer::Slope(f64::NEG_INFINITY),
        Layer::Psnr(f64::NAN),
        Layer::Psnr(f64::INFINITY),
    ] {
        let m = message(layer);
        assert!(
            m == format!("layer 0's target {layer:?}: not a finite number"),
            "{m}"
        );
    }
    for slope in [-1.0, -f64::MIN_POSITIVE, -f64::MAX] {
        let layer = Layer::Slope(slope);
        let m = message(layer);
        assert!(
            m == format!("layer 0's target {layer:?}: a negative slope, where one is at least 0"),
            "{m}"
        );
    }
    for slope in [0.0, -0.0, 12.0, f64::MAX] {
        EncodeParams::builder()
            .layers(&[Layer::Slope(slope)])
            .build()
            .unwrap();
    }
}

#[test]
fn a_huge_rate_ends_the_layers_at_the_largest_size_a_target_holds() {
    let px = texture(16, 16, 3, 1);
    let image = ImageRef::new(&px, 16, 16, 48, 3);
    for rate in [1e30, f64::MAX] {
        let mut enc = Encoder::new(
            EncodeParams::second_life()
                .into_builder()
                .rate(rate)
                .build()
                .unwrap(),
        );
        enc.encode(&image).unwrap();
        let targets = &enc.working.report.targets;
        assert_eq!(targets.len(), 13, "{rate}: {targets:?}");
        assert_eq!(targets[11], Some(2000 << 20), "{rate}");
        assert_eq!(targets[12], Some(u64::from(u32::MAX)), "{rate}");
    }
    // A share below the first layer still gives it.
    let mut enc = Encoder::new(
        EncodeParams::second_life()
            .into_builder()
            .rate(1e-9)
            .build()
            .unwrap(),
    );
    enc.encode(&image).unwrap();
    assert_eq!(enc.working.report.targets, [Some(600)]);
}

#[test]
fn a_quality_cap_that_is_negative_or_not_finite_is_refused() {
    let px = texture(16, 16, 3, 1);
    let image = ImageRef::new(&px, 16, 16, 48, 3);
    for cap in [f64::INFINITY, f64::NAN, -1.0, -f64::MIN_POSITIVE] {
        for reversible in [false, true] {
            let params = EncodeParams::second_life()
                .into_builder()
                .quality_cap(Some(cap))
                .reversible(reversible);
            assert!(refused(params), "{cap}");
        }
    }
    for cap in [0.0, 1e300] {
        let params = EncodeParams::second_life()
            .into_builder()
            .quality_cap(Some(cap))
            .build()
            .unwrap();
        assert!(Encoder::new(params).encode(&image).is_ok(), "{cap}");
    }
}

#[test]
fn a_stride_past_any_buffer_is_refused() {
    let px = [1u8, 2, 3];
    for stride in [usize::MAX / 2 + 1, usize::MAX] {
        let image = ImageRef::new(&px, 1, 3, stride, 1);
        assert!(
            matches!(
                Encoder::new(EncodeParams::second_life()).encode(&image),
                Err(Error::InvalidImage(_))
            ),
            "{stride}"
        );
        assert!(
            matches!(
                resize(&image, 1, 1, Content::Colour),
                Err(Error::InvalidImage(_))
            ),
            "{stride}"
        );
    }
}

/// A report counts the bytes before the first packet, those of the main
/// header and of the first tile-part's, once each, whether bytes are
/// allocated over every tile or to each in turn, and wherever packet
/// lengths and packet headers lie.
#[test]
fn a_report_counts_the_bytes_before_the_first_packet() {
    let px = texture(256, 256, 3, 1);
    let image = ImageRef::new(&px, 256, 256, 256 * 3, 3);
    for markers in [
        Markers::NONE,
        Markers::TLM | Markers::PLT | Markers::PPT,
        Markers::PLM | Markers::PPM,
    ] {
        for size in [256, 128, 64] {
            for allocation in [TileAllocation::Global, TileAllocation::PerTile] {
                let params = EncodeParams::builder()
                    .tiles(Tiles::new(size, size))
                    .tile_allocation(allocation)
                    .layers(&[Layer::Bytes(20_000)])
                    .markers(markers)
                    .build()
                    .unwrap();
                let mut enc = Encoder::new(params);
                let bytes = enc.encode(&image).unwrap();
                let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
                assert_eq!(
                    enc.working.report.header_bytes, cs.tile_parts[0].data_start as u64,
                    "{markers:?}, {size}, {allocation:?}"
                );
            }
        }
    }
}

/// Each layer ends within its size, or, where even its empty packets
/// overshoot it, takes nothing past them: one byte per packet (one
/// precinct per resolution), and the end of codestream marker after the
/// last.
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

/// Under selective arithmetic coding bypass, the codestream says so in its
/// coding style and decodes in strict mode, every layer lands on its size,
/// and every layer's prefix decodes through each pass's codeword segments
/// as the packets give their lengths; a lossless encode round trips, and a
/// lossy one comes within a decibel of the same encode without bypass.
#[test]
fn bypass_encodes_decode_at_every_layer() {
    for (w, h, n, reversible, seed) in [
        (64u32, 64u32, 3u8, false, 1u32),
        (96, 48, 1, false, 2),
        (512, 512, 3, false, 3),
        (128, 128, 4, true, 4),
        (100, 70, 3, true, 5),
    ] {
        let px = texture(w, h, n, seed);
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let encode = |bypass: bool| {
            let style = if bypass {
                BlockStyle::BYPASS
            } else {
                BlockStyle::NONE
            };
            let params = EncodeParams::second_life()
                .into_builder()
                .reversible(reversible)
                .block_style(style)
                .build()
                .unwrap();
            let mut enc = Encoder::new(params);
            let bytes = enc.encode(&image).unwrap();
            (bytes, enc.working.report.clone())
        };
        let ((bytes, report), (plain, plain_report)) = (encode(true), encode(false));
        let at = format!("{w}x{h}x{n} reversible {reversible}");
        let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
        let style = cs.tile_params(0).comps[0].style.block_style;
        assert_eq!(style, crate::codestream::block_style::BYPASS, "{at}");
        decode_all(&bytes, 0);
        check_layer_ends(&report).unwrap();
        for (l, (&e, &pe)) in report.ends.iter().zip(&plain_report.ends).enumerate() {
            let (got, _, _) = decode_in(&bytes[..e as usize], 0, Mode::Lenient);
            let (want, _, _) = decode_in(&plain[..pe as usize], 0, Mode::Lenient);
            let (a, b) = (psnr(&got, &px), psnr(&want, &px));
            if reversible && l + 1 == report.ends.len() {
                assert_eq!(got, px, "{at}: lossless");
            } else {
                assert!(
                    a > b - 1.0,
                    "{at} layer {l}: {a} dB with bypass, {b} without"
                );
            }
        }
    }
}

/// Under TERMALL each pass ends a codeword segment, cut after its flush to
/// the bytes it keeps, which can be fewer than the output held before the
/// flush. A plane's bytes are counted from what the segments keep, so the
/// count never falls below the plane before's: the encode neither
/// overflows nor stops a block's coding at a slope of nothing, and every
/// target decodes as it does without TERMALL.
#[test]
fn terminated_passes_count_a_planes_bytes_from_what_segments_keep() {
    // Cells of 0 and 255, three samples flipped: the least image found to
    // take a count backwards under the defaults.
    let (w, h) = (224usize, 64usize);
    let mut px: Vec<u8> = (0..w * h)
        .map(|i| {
            if (i % w / 3 + i / w / 5) % 2 == 1 {
                255
            } else {
                0
            }
        })
        .collect();
    for (x, y) in [(144, 11), (217, 14), (183, 56)] {
        px[y * w + x] ^= 255;
    }
    let image = ImageRef::new(&px, w as u32, h as u32, w, 1);
    let params = EncodeParams::builder()
        .levels(1)
        .code_blocks(512, 8)
        .block_style(BlockStyle::TERMINATE_ALL)
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&image).unwrap();
    decode_all(&bytes, 0);

    // Alternating extremes in colour, under each kind of target.
    let (w, h, n) = (18u32, 137u32, 3u8);
    let px: Vec<u8> = (0..w * h * u32::from(n))
        .map(|i| {
            let p = i / u32::from(n);
            if (p % w + p / w) % 2 == 0 { 0 } else { 255 }
        })
        .collect();
    let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
    let encode = |style: BlockStyle, reversible: bool, layers: &[Layer]| {
        let params = EncodeParams::builder()
            .reversible(reversible)
            .levels(4)
            .block_style(style)
            .layers(layers)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        decode_all(&bytes, 0).0
    };
    for style in [
        BlockStyle::TERMINATE_ALL,
        BlockStyle::TERMINATE_ALL | BlockStyle::BYPASS,
    ] {
        for (reversible, layers) in [
            (true, &[Layer::Slope(0.01)][..]),
            (true, &[Layer::Slope(0.0001)]),
            (true, &[Layer::Slope(1.0), Layer::All]),
            (true, &[Layer::All]),
            (false, &[Layer::Slope(0.01)]),
            (false, &[Layer::Bytes(2000)]),
        ] {
            let at = format!(
                "style {:#x} reversible {reversible} {layers:?}",
                style.bits()
            );
            let (got, want) = (
                encode(style, reversible, layers),
                encode(BlockStyle::NONE, reversible, layers),
            );
            let (a, b) = (psnr(&got, &px), psnr(&want, &px));
            assert!(a >= b - 1.0, "{at}: {a} dB, {b} without TERMALL");
            if reversible && b.is_infinite() {
                assert_eq!(got, px, "{at}: lossless as without TERMALL");
            }
        }
    }
}

/// For each code-block of tile 0 of `bytes` that a packet includes, the
/// passes its packets hold and the passes its bit-planes give it, as Mb,
/// the region of interest's shift and its zero bit-planes count them.
fn passes_held(bytes: &[u8]) -> Vec<(u32, u32)> {
    let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
    let (p, rect) = (cs.tile_params(0), cs.siz.tile_rect(0));
    let mut tile = crate::tile::Tile::default();
    tile.layout(&cs, rect, p).unwrap();
    let resolutions: Vec<_> = p.comps.iter().map(|c| Some(c.style.levels)).collect();
    let styles: Vec<_> = p.comps.iter().map(|c| c.style.block_style).collect();
    let keep = crate::tier2::Keep {
        resolutions: &resolutions,
        layers: u16::MAX,
        stop: None,
    };
    let mut warnings = crate::error::Warnings::new(Mode::Strict);
    let mut scratch = crate::tier2::Scratch::default();
    crate::tier2::read(
        &cs,
        bytes,
        0,
        rect,
        p,
        &mut tile,
        &keep,
        &styles,
        &mut warnings,
        &mut scratch,
        None,
    )
    .unwrap();
    let mut held = Vec::new();
    for (c, tc) in tile.comps.iter().enumerate() {
        let shift = i32::from(p.comps[c].roi_shift);
        for r in 0..=u32::from(tc.levels) {
            let res = tile.resolutions[(tc.res + r) as usize];
            for band in &tile.bands[res.bands as usize..][..usize::from(res.band_count)] {
                let blocks = &tile.blocks[band.blocks as usize..][..(band.bw * band.bh) as usize];
                for b in blocks.iter().filter(|b| b.included) {
                    let planes = band.mb + shift - i32::from(b.zero_planes);
                    held.push((b.passes, (3 * planes - 2) as u32));
                }
            }
        }
    }
    held
}

/// A layer of every pass sends a reversible code-block's every pass, the
/// count the allocation holds it to being that of the passes coded, not
/// its hull's: over one layer and after a size, with BYPASS, with HT
/// code-blocks, and with a region of interest, whose shifted coefficients'
/// gains lie far above the background's. A 9/7 encode with the region at
/// a fine step takes every background pass that removes error, and
/// decodes to the image.
#[test]
fn a_layer_of_every_pass_sends_every_pass_coded() {
    let (w, h) = (64u32, 64u32);
    let px = texture(w, h, 3, 4);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let grey = texture(w, h, 1, 4);
    let deep: Vec<u16> = grey
        .iter()
        .map(|&v| u16::from(v) << 8 | u16::from(v))
        .collect();
    let comps = [PlaneRef::new(deep.as_slice(), w, h, w as usize).precision(16, false)];
    let components = PlanarImage::new(w, h, &comps);
    let roi = || Roi::new().rect(10, 10, 20, 20);
    let rev = || EncodeParams::builder().reversible(true);
    let cases: Vec<(&str, EncodeParamsBuilder, bool)> = vec![
        ("5/3", rev(), false),
        ("5/3 bypass", rev().block_style(BlockStyle::BYPASS), false),
        (
            "5/3 after a size",
            rev().layers(&[Layer::Bytes(4000), Layer::All]),
            false,
        ),
        ("5/3 HT", rev().block_style(BlockStyle::HT), false),
        ("5/3 region", rev().levels(3).roi(roi()), false),
        ("5/3 region 16-bit", rev().levels(3).roi(roi()), true),
    ];
    for (at, params, wide) in cases {
        let mut enc = Encoder::new(params.build().unwrap());
        let bytes = if wide {
            enc.encode(&components).unwrap()
        } else {
            enc.encode(&image).unwrap()
        };
        let held = passes_held(&bytes);
        assert!(!held.is_empty(), "{at}");
        let short = held.iter().filter(|(h, all)| h != all).count();
        assert_eq!(short, 0, "{at}: {short} of {} blocks", held.len());
    }
    // The region at 2^-20, 16-bit: the background lost 72 of 65535 RMS
    // when its passes' gains were lost against the region's.
    let params = EncodeParams::builder()
        .reversible(false)
        .levels(3)
        .quantisation(Quantisation::new().step(2f64.powi(-20)).guard_bits(2))
        .roi(roi())
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode(&components).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &request())
        .unwrap();
    let plane = &planes.planes()[0];
    let mut se = 0.0;
    for y in 0..h {
        for x in 0..w {
            let d = plane.get(x, y) as f64 - f64::from(deep[(y * w + x) as usize]);
            se += d * d;
        }
    }
    let rmse = (se / f64::from(w * h)).sqrt();
    assert!(rmse < 0.5, "the region at 2^-20: RMSE {rmse}");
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
    let report = &enc.working.report;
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
        let mut enc = Encoder::new(EncodeParams::second_life().into_builder().reversible(reversible).comment("pnj2k test").build().unwrap());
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
        let checked = check_layer_ends(&enc.working.report);
        prop_assert!(checked.is_ok(), "{}", checked.unwrap_err());
    }
}

mod bounds;
mod geometry;
mod ht;
mod jp2;
mod precision;
mod profiles;
mod roi;
mod sizing;
mod styles;
mod targets;
mod threads;

// The cases the integration tests draw, which the threaded encodes and the
// layers' sizing are held to as well.
#[path = "../../tests/encode_cases/mod.rs"]
mod encode_cases;

/// Parameters that ask for work or memory out of proportion to the image
/// are refused before it is taken: packets past the image's samples, here
/// 16,000 layers of one-sample precincts over 64 x 64; tile layouts held
/// together, here a tile for each point of a grid a one-sample component
/// spans; and a resize to far more pixels than the image has. The same
/// parameters on a small scale encode.
#[test]
fn parameters_ask_no_more_than_the_image_allows() {
    let grey = texture(64, 64, 1, 7);
    let image = ImageRef::new(&grey, 64, 64, 64, 1);
    let packets = |layers: usize| {
        EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .precincts(&[(0, 0)])
            .layers(&vec![Layer::All; layers])
            .build()
            .unwrap()
    };
    let refused = Encoder::new(packets(16_000)).encode(&image);
    assert!(
        matches!(refused, Err(Error::LimitExceeded { .. })),
        "{refused:?}"
    );
    Encoder::new(packets(8)).encode(&image).unwrap();

    let one = [7u8];
    let comps: Vec<PlaneRef<'_>> = (0..64)
        .map(|_| PlaneRef::new(&one[..], 1, 1, 1).subsampling(255, 255))
        .collect();
    let tiled = EncodeParams::builder()
        .reversible(true)
        .tiles(Tiles::new(1, 1))
        .build()
        .unwrap();
    let refused = Encoder::new(tiled).encode(&PlanarImage::new(255, 255, &comps));
    assert!(
        matches!(refused, Err(Error::LimitExceeded { .. })),
        "{refused:?}"
    );

    let pixel = [1u8, 2, 3, 4];
    let tiny = ImageRef::new(&pixel, 1, 1, 4, 4);
    assert!(matches!(
        resize(&tiny, 8192, 8192, Content::Colour),
        Err(Error::InvalidParameter(_))
    ));
    assert_eq!(
        resize(&tiny, 2048, 2048, Content::Colour).unwrap().len(),
        2048 * 2048 * 4
    );
}

/// The encoder writes no marker segment whose fields cannot hold it:
/// CRG's length holds 16,383 components, TLM's one-byte index 256
/// segments, and a tile-part's PLT one-byte index 256 segments too.
#[test]
fn marker_segments_stay_within_their_fields() {
    let one = [7u8];
    let comps: Vec<PlaneRef<'_>> = (0..16_384)
        .map(|_| PlaneRef::new(&one[..], 1, 1, 1))
        .collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .registration(&vec![(1, 2); 16_384])
        .build()
        .unwrap();
    let refused = Encoder::new(params).encode(&PlanarImage::new(1, 1, &comps));
    assert!(
        matches!(refused, Err(Error::InvalidParameter(_))),
        "{refused:?}"
    );

    let most = 256 * ((65_535 - 4) / 6);
    write::tlm_fits(most, 300).unwrap();
    assert!(write::tlm_fits(most + 1, 300).is_err());

    // Lengths of a byte each, 65,000 to a segment.
    let fits = vec![1u32; 256 * 65_000];
    let mut out = Vec::new();
    write::tile_header(&mut out, (0, 0, 1), None, Some(&fits), 0).unwrap();
    let over = vec![1u32; 256 * 65_000 + 1];
    let mut out = Vec::new();
    assert!(write::tile_header(&mut out, (0, 0, 1), None, Some(&over), 0).is_err());
    assert_eq!(out, [] as [u8; 0]);
}

/// A layer never takes back what one before it took, so a later target
/// smaller than an earlier one, or a slope after a layer of every pass,
/// skips no pass an earlier layer takes: a lossless layer before them stays
/// lossless.
#[test]
fn a_later_smaller_target_skips_no_pass_an_earlier_layer_takes() {
    let (w, h) = (512u32, 512u32);
    let px: Vec<u8> = (0..w * h * 3)
        .map(|i| ((u64::from(i) * 7919) ^ (u64::from(i) >> 3)) as u8)
        .collect();
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    for layers in [
        vec![Layer::All, Layer::Bytes(70_000)],
        vec![Layer::Bytes(400_000), Layer::Bytes(70_000)],
        vec![Layer::All, Layer::Slope(1e4)],
    ] {
        let params = EncodeParams::builder()
            .reversible(true)
            .layers(&layers)
            .build()
            .unwrap();
        let bytes = Encoder::new(params).encode(&image).unwrap();
        let (decoded, _, _) = decode_all(&bytes, 0);
        assert!(decoded == px, "{layers:?}");
    }
}

/// An automatic normal-map encode codes with the colour transform off
/// where the transform cannot represent the image's coefficients: here a
/// signed 38-bit image whose transformed components would need more bits
/// than a codestream holds, which codes exactly without it.
#[test]
fn a_normal_map_the_transform_cannot_represent_codes_without_it() {
    let values: [[i64; 1]; 3] = [[1 << 36], [-(1 << 36)], [1 << 36]];
    let comps: Vec<_> = values
        .iter()
        .map(|v| PlaneRef::new(&v[..], 1, 1, 1).precision(38, true))
        .collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .content(Content::Normal)
        .build()
        .unwrap();
    let bytes = Encoder::new(params)
        .encode(&PlanarImage::new(1, 1, &comps))
        .unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &request())
        .unwrap();
    for (plane, v) in planes.planes().iter().zip(&values) {
        assert_eq!(plane.get(0, 0), v[0]);
    }
}

/// Alpha follows three colours or grey by the image's components, whether
/// or not the colour transform joins the colours: three it does not join
/// are weighted alike, none taken for grey with the others its alpha.
#[test]
fn untransformed_colours_are_weighted_alike() {
    let params = EncodeParams::builder()
        .weighting(Weighting::NEAR)
        .build()
        .unwrap();
    let weight = |mct, n, c| visual_weight(&params, mct, n, false, c, 1, Orient::Hh);
    let one = 1f64.to_bits();
    for c in 0..3 {
        assert_eq!(weight(false, 3, c).to_bits(), one, "component {c}");
        assert_eq!(weight(false, 4, c).to_bits(), one, "component {c}");
        assert!(weight(true, 4, c) < 1.0, "component {c}");
    }
    assert_eq!(weight(false, 4, 3).to_bits(), one);
    assert_eq!(weight(true, 4, 3).to_bits(), one);
    // Grey is weighted, and its alpha is not.
    assert!(weight(false, 2, 0) < 1.0);
    assert_eq!(weight(false, 2, 1).to_bits(), one);
}

/// A weighting is applied at the parameters' strength, each weight to that
/// power: the contrast sensitivity weight itself at a half, where full
/// strength has its square, and exactly so; nothing at none. Alpha has
/// the parameters' weight in every band, where it is the image's alpha
/// and the content is colour coded lossily.
#[test]
fn weights_follow_the_strength_and_alpha_has_its_own() {
    let params = |weighting, strength: f64, alpha: f64| {
        EncodeParams::builder()
            .weighting(weighting)
            .weighting_strength(strength)
            .alpha_weight(alpha)
            .build()
            .unwrap()
    };
    let near = |strength| params(Weighting::NEAR, strength, 1.0);
    let (full, half, quarter, none) = (near(1.0), near(0.5), near(0.25), near(0.0));
    let Weighting::Distance(ppd) = Weighting::NEAR else {
        unreachable!("NEAR is a distance");
    };
    for (level, orient) in [
        (1u8, Orient::Hh),
        (1, Orient::Hl),
        (3, Orient::Lh),
        (5, Orient::Hh),
    ] {
        for c in 0..3 {
            let at = |p: &EncodeParams| visual_weight(p, true, 4, false, c, level, orient);
            let w = weights::COLOUR[c].weight(level, orient, f64::from(ppd));
            assert_eq!(at(&full).to_bits(), (w * w).to_bits());
            assert_eq!(at(&half).to_bits(), w.to_bits());
            assert_eq!(at(&none).to_bits(), 1f64.to_bits());
            assert!(at(&half) <= at(&quarter) && at(&quarter) <= 1.0);
            assert_eq!(at(&quarter) < 1.0, w < 1.0, "level {level} {orient:?}");
        }
        // Chroma's own weights likewise, and luminance none.
        let chroma = params(Weighting::Chroma, 0.5, 1.0);
        let w = CHROMA_WEIGHTS[usize::from(level) - 1];
        let at = |c| visual_weight(&chroma, true, 3, false, c, level, orient);
        assert_eq!(at(1).to_bits(), w.sqrt().to_bits());
        assert_eq!(at(0).to_bits(), 1f64.to_bits());
    }
    // Alpha: the second component of two and the fourth of four, in every
    // band, whatever the weighting and its strength.
    let weighted = params(Weighting::NEAR, 0.5, 1.5);
    let lossy = |p: &EncodeParams, n, c, orient| visual_weight(p, n >= 3, n, false, c, 2, orient);
    for orient in [Orient::Ll, Orient::Hl, Orient::Hh] {
        assert_eq!(lossy(&weighted, 2, 1, orient), 1.5);
        assert_eq!(lossy(&weighted, 4, 3, orient), 1.5);
        assert_eq!(lossy(&params(Weighting::Off, 1.0, 3.0), 4, 3, orient), 3.0);
        // Five components have no alpha, and a lossless one no weights.
        assert_eq!(lossy(&weighted, 5, 3, orient), 1.0);
        assert_eq!(lossy(&weighted, 5, 4, orient), 1.0);
        assert_eq!(visual_weight(&weighted, true, 4, true, 3, 2, orient), 1.0);
        for content in [Content::Data, Content::Normal] {
            let mut other = weighted.clone();
            other.content = content;
            assert_eq!(lossy(&other, 4, 3, orient), 1.0, "{content:?}");
        }
    }
    // The presets: Part 1's weighs nothing, and applies what is set whole.
    let (part1, preset) = (EncodeParams::new(), EncodeParams::second_life());
    assert_eq!((part1.weighting_strength, part1.alpha_weight), (1.0, 1.0));
    assert_eq!((preset.weighting_strength, preset.alpha_weight), (0.5, 1.5));
}

/// Each component's mean squared error against `px` in the decode of
/// `bytes` cut at `end`.
fn prefix_errors(bytes: &[u8], end: u64, px: &[u8], n: usize) -> Vec<f64> {
    let prefix = &bytes[..end as usize];
    let cs = Codestream::parse(prefix, Mode::Lenient).expect("parses");
    let planes = Decoder::new()
        .decode_planes(&cs, prefix, &request())
        .expect("decodes")
        .into_planes();
    planes
        .iter()
        .enumerate()
        .map(|(c, plane)| {
            let (w, h) = (plane.width(), plane.height());
            let mut sum = 0.0;
            for y in 0..h {
                for x in 0..w {
                    let want = f64::from(px[((y * w + x) as usize) * n + c]);
                    sum += (plane.get(x, y) as f64 - want).powi(2);
                }
            }
            sum / f64::from(w * h)
        })
        .collect()
}

/// At no strength a weighting is no weighting, byte for byte, and the
/// preset's half is neither that nor the weighting whole.
#[test]
fn a_weighting_at_no_strength_is_none() {
    let (w, h, n) = (128u32, 128u32, 3u8);
    let px = texture(w, h, n, 17);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, n);
    let preset = || EncodeParams::second_life().into_builder();
    let encode = |params: EncodeParamsBuilder| {
        Encoder::new(params.build().unwrap())
            .encode(&image)
            .unwrap()
    };
    let (half, whole) = (encode(preset()), encode(preset().weighting_strength(1.0)));
    let off = encode(preset().weighting(Weighting::Off));
    assert!(
        encode(preset().weighting_strength(0.0)) == off,
        "at no strength"
    );
    assert!(half != off && half != whole && whole != off);
    // Part 1's parameters apply a weighting whole unless told otherwise.
    let part1 = |strength: Option<f64>| {
        let params = EncodeParams::builder()
            .layers(&[Layer::Bytes(4000)])
            .weighting(Weighting::NEAR);
        encode(match strength {
            Some(s) => params.weighting_strength(s),
            None => params,
        })
    };
    assert!(part1(None) == part1(Some(1.0)) && part1(None) != part1(Some(0.5)));
}

/// Alpha's weight moves a layer's bytes between alpha and colour: with
/// the preset's 1.5 a prefix holds alpha closer to its source, and colour
/// further from it, than with alpha counted as colour is, in layers of
/// the same sizes.
#[test]
fn alphas_weight_takes_a_prefix_from_colour_for_alpha() {
    let (w, h) = (128u32, 128u32);
    for n in [2u8, 4] {
        let px = texture(w, h, n, 29 + u32::from(n));
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let encode = |weight: Option<f64>| {
            let params = EncodeParams::second_life().into_builder();
            let params = match weight {
                Some(weight) => params.alpha_weight(weight),
                None => params,
            };
            let mut encoder = Encoder::new(params.build().unwrap());
            let bytes = encoder.encode(&image).unwrap();
            (bytes, encoder.working.report.clone())
        };
        let ((preset, report), (level, level_report)) = (encode(None), encode(Some(1.0)));
        assert!(encode(Some(1.5)).0 == preset, "{n}: the preset's is 1.5");
        assert_eq!(report.targets, level_report.targets);
        let alpha = usize::from(n) - 1;
        // The 2,000-byte layer and the one after it.
        for l in [1, 2] {
            let with = prefix_errors(&preset, report.ends[l], &px, usize::from(n));
            let without = prefix_errors(&level, level_report.ends[l], &px, usize::from(n));
            assert!(with[alpha] < without[alpha], "{n}, layer {l}: alpha");
            let colour = |e: &[f64]| e[..alpha].iter().sum::<f64>();
            assert!(colour(&with) > colour(&without), "{n}, layer {l}: colour");
        }
    }
}

#[test]
fn a_strength_or_an_alpha_weight_out_of_range_is_refused() {
    let preset = || EncodeParams::second_life().into_builder();
    for strength in [-0.25, 1.25, f64::NAN, f64::INFINITY] {
        assert!(refused(preset().weighting_strength(strength)), "{strength}");
    }
    for weight in [0.0, 0.01, 65.0, -1.5, f64::NAN, f64::INFINITY] {
        assert!(refused(preset().alpha_weight(weight)), "{weight}");
    }
    for (strength, weight) in [(0.0, 1.0 / 64.0), (1.0, 64.0), (0.5, 1.5)] {
        let params = preset().weighting_strength(strength).alpha_weight(weight);
        assert!(params.build().is_ok(), "{strength} and {weight}");
    }
}

/// An image of any kind encodes to the same bytes into a buffer that held
/// something else and over threads; and 16-bit pixels to those of the
/// planar image of their channels.
#[test]
fn every_kind_of_image_goes_through_one_encode() {
    fn all<'a>(what: &str, image: impl Into<ImageSource<'a>> + Copy) -> Vec<u8> {
        let mut encoder = Encoder::new(EncodeParams::new());
        let bytes = encoder.encode(image).unwrap();
        let mut out = vec![1, 2, 3];
        encoder.encode_into(image, &mut out).unwrap();
        assert!(out == bytes, "{what}, into a buffer");
        let threads = crate::encode::ScopedThreads::new(3);
        assert!(
            encoder.parallel_in(&threads).encode(image).unwrap() == bytes,
            "{what}, on threads"
        );
        encoder
            .parallel_in(&threads)
            .encode_into(image, &mut out)
            .unwrap();
        assert!(out == bytes, "{what}, on threads into a buffer");
        bytes
    }
    let (w, h) = (96u32, 80u32);
    let shallow: Vec<u8> = (0..w * h * 2).map(|i| (i * 7 % 251) as u8).collect();
    let deep: Vec<u16> = (0..w * h * 2).map(|i| (i * 31 % 4096) as u16).collect();
    let stride = w as usize * 2;

    let image = ImageRef::new(&shallow, w, h, stride, 2);
    all("8-bit", &image);

    let image = ImageRef16::new(&deep, w, h, stride, 2).precision(12);
    let sixteen = all("16-bit", &image);

    let channel = |c: usize| {
        deep.iter()
            .skip(c)
            .step_by(2)
            .copied()
            .collect::<Vec<u16>>()
    };
    let channels = [channel(0), channel(1)];
    let planes = channels
        .each_ref()
        .map(|p| PlaneRef::new(&**p, w, h, w as usize).precision(12, false));
    let image = PlanarImage::new(w, h, &planes);
    assert!(all("planar", &image) == sixteen);
}
