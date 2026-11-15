//! Images of interleaved 16-bit samples.

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, Mode,
    encode::{ComponentRef, Components, ImageRef16},
};

/// Rows of `width * channels` samples `stride` apart, the gaps between
/// them holding a value no sample of the image's precision has.
fn rows(width: usize, height: usize, channels: usize, stride: usize) -> Vec<u16> {
    let mut samples = vec![u16::MAX; stride * height];
    for y in 0..height {
        for i in 0..width * channels {
            samples[y * stride + i] = ((y * 131 + i * 37) % 4096) as u16;
        }
    }
    samples
}

/// Each channel is coded as the component a planar image of the same
/// samples has, whatever lies between the rows.
#[test]
fn interleaved_rows_encode_as_their_channels_apart_do() {
    let (w, h, n) = (13usize, 9usize, 3usize);
    let lossless = EncodeParams::builder().reversible(true).build().unwrap();
    let mut encoder = Encoder::new(lossless);
    let packed = rows(w, h, n, w * n);
    let planes: Vec<Vec<u16>> = (0..n)
        .map(|c| packed.iter().skip(c).step_by(n).copied().collect())
        .collect();
    let refs: Vec<ComponentRef<'_>> = planes
        .iter()
        .map(|p| ComponentRef::new(p.as_slice(), w as u32, h as u32, w).precision(12, false))
        .collect();
    let planar = encoder
        .encode_components(&Components::new(w as u32, h as u32, &refs).offset(5, 2))
        .unwrap();
    for stride in [w * n, w * n + 1, w * n + 7] {
        let samples = rows(w, h, n, stride);
        let image = ImageRef16::new(&samples, w as u32, h as u32, stride, n as u8)
            .precision(12)
            .offset(5, 2);
        assert_eq!(encoder.encode16(&image).unwrap(), planar, "stride {stride}");
    }
    // And the samples come back.
    let cs = Codestream::parse(&planar, Mode::Strict).unwrap();
    let decoded = Decoder::new()
        .decode_planes(&cs, &planar, &DecodeRequest::new())
        .unwrap();
    for (i, &v) in packed.iter().enumerate() {
        let (c, at) = (i % n, i / n);
        let got = decoded.planes()[c].get((at % w) as u32, (at / w) as u32);
        assert_eq!(got, i64::from(v), "sample {i}");
    }
}

/// An image whose rows its buffer cannot hold, or of channels or a
/// precision it cannot have, is refused, and nothing is left in the
/// caller's bytes.
#[test]
fn rows_that_do_not_fit_are_refused() {
    let samples = rows(4, 4, 2, 8);
    let mut encoder = Encoder::new(EncodeParams::new());
    let mut refused = |image: ImageRef16<'_>| {
        let mut out = vec![1, 2, 3];
        let error = encoder.encode16_into(&image, &mut out).unwrap_err();
        assert!(out.is_empty(), "{error}");
        error
    };
    let fine = ImageRef16::new(&samples, 4, 4, 8, 2).precision(12);
    for (what, image) in [
        ("no channels", ImageRef16::new(&samples, 4, 4, 8, 0)),
        ("17 channels", ImageRef16::new(&samples, 1, 1, 17, 17)),
        ("a short stride", ImageRef16::new(&samples, 4, 4, 7, 2)),
        (
            "a short buffer",
            ImageRef16::new(&samples[..31], 4, 4, 8, 2),
        ),
        ("no buffer", ImageRef16::new(&[], 4, 4, 8, 2)),
        ("no rows", ImageRef16::new(&samples, 4, 0, 8, 2)),
        (
            "a stride past memory",
            ImageRef16::new(&samples, 4, 4, usize::MAX, 2),
        ),
        // The rows hold samples up to 652, which 9 bits do not.
        ("a sample past its precision", fine.precision(9)),
    ] {
        assert!(matches!(refused(image), Error::InvalidRequest(_)), "{what}");
    }
    for bits in [0, 17] {
        assert!(
            matches!(refused(fine.precision(bits)), Error::InvalidParameter(_)),
            "{bits} bits"
        );
    }
}

/// What an encode does to 8-bit pixels alone is refused of deeper rows, as
/// it is of planar components.
#[test]
fn a_resize_of_16_bit_rows_is_refused() {
    let samples = rows(4, 4, 1, 4);
    let image = ImageRef16::new(&samples, 4, 4, 4, 1).precision(12);
    for params in [
        EncodeParams::builder().resize(2, 2),
        EncodeParams::builder().fill_transparent(true),
    ] {
        let error = Encoder::new(params.build().unwrap())
            .encode16(&image)
            .unwrap_err();
        assert!(matches!(error, Error::InvalidParameter(_)), "{error}");
    }
}
