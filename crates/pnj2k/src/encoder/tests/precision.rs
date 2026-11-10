//! Components of any precision Part 1 has, and the quantisation styles.

use super::*;

/// One component of `w` by `h` `bits`-bit samples, signed where `signed`:
/// a gradient with ripples over the whole range.
fn samples(w: u32, h: u32, bits: u8, signed: bool) -> Vec<i64> {
    let lo = if signed { -(1i64 << (bits - 1)) } else { 0 };
    let span = (1i64 << bits) - 1;
    (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| {
            let f = (f64::from(x) / f64::from(w) * 0.7
                + f64::from(y) / f64::from(h) * 0.2
                + 0.1 * (f64::from(x * 7 + y * 3) * 0.3).sin().abs())
            .min(1.0);
            lo + (f * span as f64) as i64
        })
        .collect()
}

/// Encodes `data`, one component, and decodes it back.
fn round_trip(
    params: EncodeParams,
    w: u32,
    h: u32,
    bits: u8,
    signed: bool,
    data: &[i64],
) -> Result<(Vec<u8>, Vec<i64>), Error> {
    let comps = [ComponentRef::new(data, w, h, w as usize).precision(bits, signed)];
    let bytes = Encoder::new(params).encode_components(&Components::new(w, h, &comps))?;
    let cs = Codestream::parse(&bytes, Mode::Strict).unwrap();
    assert_eq!(cs.components()[0].precision, bits);
    assert_eq!(cs.components()[0].signed, signed);
    let planes = Decoder::new()
        .decode_planes(&cs, &bytes, &DecodeRequest::new())
        .unwrap();
    let p = &planes.planes()[0];
    let got = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| p.get(x, y))
        .collect();
    Ok((bytes, got))
}

#[test]
fn every_precision_round_trips_losslessly_where_part_1_describes_it() {
    for bits in [1u8, 2, 7, 9, 12, 16, 17, 20, 24, 27, 31] {
        for signed in [false, true] {
            let (w, h) = (23, 17);
            let data = samples(w, h, bits, signed);
            let (_, got) = round_trip(
                EncodeParams::builder().reversible(true).build().unwrap(),
                w,
                h,
                bits,
                signed,
                &data,
            )
            .unwrap_or_else(|e| panic!("{bits} bits: {e}"));
            assert_eq!(got, data, "{bits} bits, signed {signed}");
        }
    }
}

#[test]
fn deep_components_round_trip_where_their_coefficients_fit() {
    // 38 bits, but samples in a narrow band of the range: few bit-planes.
    let (w, h) = (19u32, 13u32);
    let data: Vec<i64> = samples(w, h, 20, true)
        .iter()
        .map(|&v| v + (1 << 36))
        .collect();
    let (_, got) = round_trip(
        EncodeParams::builder().reversible(true).build().unwrap(),
        w,
        h,
        38,
        true,
        &data,
    )
    .unwrap();
    assert_eq!(got, data);
    // Over its whole range, a 38-bit component needs more magnitude
    // bit-planes than QCD's guard bits and exponent describe.
    let full = samples(w, h, 38, true);
    let err = round_trip(
        EncodeParams::builder().reversible(true).build().unwrap(),
        w,
        h,
        38,
        true,
        &full,
    )
    .unwrap_err();
    assert!(
        matches!(err, Error::InvalidParameter(ref m) if m.contains("guard bits")),
        "{err}"
    );
}

#[test]
fn deep_irreversible_components_keep_their_relative_quality() {
    // Whatever the precision, the default step is a fixed fraction of the
    // range, so the error relative to the range is alike.
    let (w, h) = (48u32, 40u32);
    let mut relative = Vec::new();
    for bits in [8u8, 16, 24, 38] {
        let data = samples(w, h, bits, false);
        let (_, got) = round_trip(EncodeParams::new(), w, h, bits, false, &data).unwrap();
        let range = (1i64 << bits) as f64;
        let mse = data
            .iter()
            .zip(&got)
            .map(|(&a, &b)| ((a - b) as f64 / range).powi(2))
            .sum::<f64>()
            / data.len() as f64;
        relative.push(-10.0 * mse.log10());
    }
    for (bits, q) in [8, 16, 24, 38].iter().zip(&relative) {
        assert!(*q > 55.0, "{bits} bits: {q} dB against the range");
    }
    // 8 bits rounds to whole samples; past it the decodes agree within a dB.
    for q in &relative[1..] {
        assert!((q - relative[1]).abs() < 1.0, "{relative:?}");
    }
}

#[test]
fn a_step_too_fine_for_32_bits_codes_in_64() {
    // 2^-26 of the range: magnitudes past 31 bits with their fraction bits.
    let (w, h) = (16u32, 16u32);
    let data = samples(w, h, 8, false);
    let fine = EncodeParams::builder()
        .quantisation(Quantisation::new().step(1.0 / f64::from(1u32 << 26)))
        .build()
        .unwrap();
    let (_, got) = round_trip(fine, w, h, 8, false, &data).unwrap();
    // So fine a step leaves only the transform's rounding.
    for (a, b) in data.iter().zip(&got) {
        assert!((a - b).abs() <= 1, "{a} against {b}");
    }
}

#[test]
fn a_step_past_what_qcd_carries_takes_the_nearest_it_does() {
    // 0 (a step so fine its band's share underflows), infinity (a band of
    // no gain) and NaN have no exponent; past 31 bits finer or 2^rb
    // coarser, QCD has none.
    let finest = step_size(31, 0, Orient::Ll, 8);
    let coarsest = step_size(0, 2047, Orient::Ll, 8);
    for (delta, want) in [
        (0.0, (31, 0, finest)),
        (finest / 1024.0, (31, 0, finest)),
        (f64::NAN, (31, 0, finest)),
        (f64::INFINITY, (0, 2047, coarsest)),
        (coarsest * 1024.0, (0, 2047, coarsest)),
    ] {
        assert_eq!(step(delta, Orient::Ll, 8), want, "{delta}");
    }
    // Inside the range, the nearest step, as before.
    assert_eq!(step(1.0, Orient::Ll, 8), (8, 0, 1.0));
}

#[test]
fn the_smallest_step_encodes() {
    // Over 32 levels the LL band's gain grows past what the smallest step
    // divided by its square root keeps above 0.
    let (w, h) = (16u32, 16u32);
    let data = samples(w, h, 8, false);
    let params = EncodeParams::builder()
        .levels(32)
        .quantisation(Quantisation::new().step(f64::from_bits(1)))
        .build()
        .unwrap();
    let (_, got) = round_trip(params, w, h, 8, false, &data).unwrap();
    for (a, b) in data.iter().zip(&got) {
        assert!((a - b).abs() <= 1, "{a} against {b}");
    }
}

/// The main header's QCD body.
fn qcd(bytes: &[u8]) -> &[u8] {
    let mut at = 2;
    loop {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if bytes[at..at + 2] == [0xFF, 0x5C] {
            return &bytes[at + 4..at + 2 + len];
        }
        at += 2 + len;
    }
}

#[test]
fn derived_quantisation_signals_one_step_and_decodes() {
    let (w, h) = (64u32, 48u32);
    let px = texture(w, h, 3, 6);
    let image = ImageRef::new(&px, w, h, (w * 3) as usize, 3);
    let derived = EncodeParams::builder()
        .quantisation(Quantisation::new().style(QuantisationStyle::Derived))
        .build()
        .unwrap();
    let bytes = Encoder::new(derived).encode(&image).unwrap();
    let q = qcd(&bytes);
    assert_eq!(q[0] & 0x1F, 1, "scalar derived");
    assert_eq!(q.len(), 3, "one exponent and mantissa");
    let (out, ..) = decode_all(&bytes, 0);
    let expounded = Encoder::new(EncodeParams::new()).encode(&image).unwrap();
    let (base, ..) = decode_all(&expounded, 0);
    let (a, b) = (psnr(&out, &px), psnr(&base, &px));
    assert!(
        a > 40.0 && (a - b).abs() < 3.0,
        "derived {a} dB, expounded {b} dB"
    );
    // Its reversible components need no steps.
    let lossless = EncodeParams::builder()
        .reversible(true)
        .quantisation(Quantisation::new().style(QuantisationStyle::Derived))
        .build()
        .unwrap();
    let bytes = Encoder::new(lossless).encode(&image).unwrap();
    assert_eq!(qcd(&bytes)[0] & 0x1F, 0);
    let (out, ..) = decode_all(&bytes, 0);
    assert_eq!(out, px);
}
