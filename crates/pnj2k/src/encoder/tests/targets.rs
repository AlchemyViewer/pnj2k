//! Layers by slope and by peak signal to noise ratio.

use super::*;

/// The PSNR of a decode of interleaved 8-bit pixels, every channel
/// against a peak of 255.
fn decoded_psnr(bytes: &[u8], px: &[u8], layers: u16) -> f64 {
    let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
    let n = cs.components().len();
    let req = DecodeRequest::new()
        .layers(layers)
        .format(PixelFormat::from_channels(n, 8).unwrap());
    let img = Decoder::new().decode(&cs, bytes, &req).unwrap();
    psnr(img.as_u8().unwrap(), px)
}

#[test]
fn psnr_targets_land_near_their_decibels() {
    for (n, seed) in [(1u8, 11u32), (3, 12)] {
        let (w, h) = (192u32, 160u32);
        let px = texture(w, h, n, seed);
        let image = ImageRef::new(&px, w, h, (w * u32::from(n)) as usize, n);
        let goals = [32.0, 38.0, 44.0];
        let layers: Vec<Layer> = goals.iter().map(|&db| Layer::Psnr(db)).collect();
        let bytes = Encoder::new(EncodeParams::builder().layers(&layers).build().unwrap())
            .encode(&image)
            .unwrap();
        let mut last = 0.0;
        for (l, &goal) in goals.iter().enumerate() {
            let q = decoded_psnr(&bytes, &px, l as u16 + 1);
            // The estimate takes the wavelet as orthogonal and each
            // coefficient at the middle of its interval.
            assert!(
                (q - goal).abs() < 1.5,
                "{n} components, layer {l}: {q} dB for {goal}"
            );
            assert!(q > last);
            last = q;
        }
    }
}

#[test]
fn psnr_targets_weigh_every_precision_against_its_peak() {
    // An 8-bit and a 12-bit component of the same picture: a PSNR target
    // brings both to about the same error against their peaks.
    let (w, h) = (128u32, 96u32);
    let base = texture(w, h, 1, 13);
    let a: Vec<u8> = base.clone();
    let b: Vec<u16> = base.iter().map(|&v| u16::from(v) * 16 + 7).collect();
    let comps = [
        ComponentRef::new(&*a, w, h, w as usize),
        ComponentRef::new(&*b, w, h, w as usize).precision(12, false),
    ];
    let image = Components::new(w, h, &comps);
    let params = EncodeParams::builder()
        .colour_transform(Some(false))
        .layers(&[Layer::Psnr(40.0)])
        .build()
        .unwrap();
    let bytes = Encoder::new(params).encode_components(&image).unwrap();
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &DecodeRequest::new())
        .unwrap();
    let db = |k: usize, want: &dyn Fn(usize) -> f64, peak: f64| {
        let p = &planes.planes()[k];
        let mse = (0..(w * h) as usize)
            .map(|i| {
                let d = p.get(i as u32 % w, i as u32 / w) as f64 - want(i);
                d * d
            })
            .sum::<f64>()
            / f64::from(w * h);
        10.0 * (peak * peak / mse).log10()
    };
    let qa = db(0, &|i| f64::from(a[i]), 255.0);
    let qb = db(1, &|i| f64::from(b[i]), 4095.0);
    assert!((qa - qb).abs() < 3.0, "8-bit {qa} dB, 12-bit {qb} dB");
    assert!(f64::midpoint(qa, qb) > 38.5, "{qa} and {qb} dB for 40");
}

#[test]
fn slope_targets_take_more_passes_as_they_fall() {
    let (w, h) = (160u32, 128u32);
    let px = texture(w, h, 3, 14);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    // The quality cap's slope for each mean squared error.
    let slope = |mse: f64| 16.0 * std::f64::consts::LN_2 * mse;
    let layers = [
        Layer::Slope(slope(20.0)),
        Layer::Slope(slope(4.0)),
        Layer::Slope(slope(1.0)),
    ];
    let mut enc = Encoder::new(EncodeParams::builder().layers(&layers).build().unwrap());
    let bytes = enc.encode(&image).unwrap();
    let ends = enc.working.report.ends.clone();
    assert!(ends.windows(2).all(|e| e[0] < e[1]), "{ends:?}");
    for (l, mse) in [20.0, 4.0, 1.0].into_iter().enumerate() {
        let q = decoded_psnr(&bytes, &px, l as u16 + 1);
        let measured = 255.0 * 255.0 / 10f64.powf(q / 10.0);
        // Within about a factor of two of the error the slope stands for.
        assert!(
            measured > mse / 2.5 && measured < mse * 2.5,
            "layer {l}: MSE {measured} for a slope at {mse}"
        );
    }
}

#[test]
fn targets_of_every_kind_mix_and_never_rise() {
    let (w, h) = (128u32, 128u32);
    let px = texture(w, h, 3, 15);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    // A PSNR the byte target before it already met gives an empty layer.
    let layers = [
        Layer::Bytes(4_000),
        Layer::Psnr(20.0),
        Layer::Slope(2.0),
        Layer::Psnr(45.0),
        Layer::All,
    ];
    let mut enc = Encoder::new(
        EncodeParams::builder()
            .reversible(true)
            .layers(&layers)
            .build()
            .unwrap(),
    );
    let bytes = enc.encode(&image).unwrap();
    let report = enc.working.report.clone();
    assert!(
        report.thresholds.windows(2).all(|t| t[0] >= t[1]),
        "{:?}",
        report.thresholds
    );
    assert_eq!(
        report.thresholds[1], report.thresholds[0],
        "the second layer takes nothing"
    );
    assert_eq!(*report.thresholds.last().unwrap(), 0);
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);
}
