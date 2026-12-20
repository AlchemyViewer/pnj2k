//! RGBA pixels of grey, grey and alpha, and RGB images: a request for
//! `PixelFormat::Rgba8` of one to three channels gives the pixels a request
//! for their own format gives, grey put into red, green and blue and alpha
//! 255 where there is none, on every path a decode takes into pixels.

use pnj2k::decode::{ImageMut, PixelFormat, ScopedThreads};
use pnj2k::encode::{BlockStyle, ComponentRef, Components, ImageRef16, Tiles};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode};

/// An image of `channels` channels with edges, gradients and noise.
fn pixels(width: u32, height: u32, channels: u8) -> Vec<u8> {
    let mut v = Vec::new();
    let mut seed = 0x2545_f491u32;
    for y in 0..height {
        for x in 0..width {
            for c in 0..u32::from(channels) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let edge = if (x / 5 + y / 7 + c) % 3 == 0 { 100 } else { 0 };
                let ramp = (x * 3 + y + c * 60) % 140;
                v.push((edge + ramp + (seed >> 28)) as u8);
            }
        }
    }
    v
}

fn encode(width: u32, height: u32, channels: u8, params: EncodeParams) -> Vec<u8> {
    let px = pixels(width, height, channels);
    let stride = width as usize * usize::from(channels);
    let image = ImageRef::new(&px, width, height, stride, channels);
    Encoder::new(params).encode(&image).unwrap()
}

/// `px`, pixels of `n` channels, as RGBA.
fn widened(px: &[u8], n: usize) -> Vec<u8> {
    px.chunks_exact(n)
        .flat_map(|p| match p {
            [g] => [*g, *g, *g, 255],
            [g, a] => [*g, *g, *g, *a],
            [r, g, b] => [*r, *g, *b, 255],
            _ => unreachable!("one to three channels"),
        })
        .collect()
}

/// Decodes `data` as `req` asks, into its own format and into RGBA, by
/// `decode` and by `decode_into` with a stride of a few bytes more than a
/// row, and holds each RGBA decode to the other widened, the padding
/// between rows untouched; gives the RGBA pixels.
fn check(name: &str, data: &[u8], req: &DecodeRequest<'_>) -> Vec<u8> {
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();
    let own = cs.decoded_shape(req).unwrap();
    let n = own.format.channels();
    assert!(n < 4, "{name}: {n} channels");
    let rgba_req = req.clone().format(PixelFormat::Rgba8);
    let shape = cs.decoded_shape(&rgba_req).unwrap();
    assert_eq!(shape.format, PixelFormat::Rgba8, "{name}");
    assert_eq!(
        (shape.width, shape.height),
        (own.width, own.height),
        "{name}"
    );

    let mut decoder = Decoder::new();
    let image = decoder.decode(&cs, data, req).unwrap();
    let want = widened(image.as_u8().unwrap(), n);
    let rgba = decoder.decode(&cs, data, &rgba_req).unwrap();
    assert_eq!(rgba.format(), PixelFormat::Rgba8, "{name}");
    assert!(rgba.as_u8().unwrap() == want, "{name}: decode");
    assert_eq!(rgba.reach(), image.reach(), "{name}");
    assert_eq!(rgba.warnings(), image.warnings(), "{name}");

    let (w, h) = (shape.width, shape.height);
    let row = w as usize * 4;
    let stride = row + 12;
    let mut buf = vec![0xA5u8; stride * h as usize];
    let out = ImageMut::new(&mut buf, w, h, stride);
    let decoded = Decoder::new()
        .decode_into(&cs, data, &rgba_req, out)
        .unwrap();
    assert_eq!(decoded.format(), PixelFormat::Rgba8, "{name}");
    for y in 0..h as usize {
        let line = &buf[y * stride..y * stride + row];
        assert!(line == &want[y * row..(y + 1) * row], "{name}: row {y}");
        if y + 1 < h as usize {
            let pad = &buf[y * stride + row..(y + 1) * stride];
            assert!(pad.iter().all(|&b| b == 0xA5), "{name}: padding of row {y}");
        }
    }
    want
}

/// The lines that go straight into pixels: the 9/7 in fixed point and in
/// floating point, the 5/3, with and without the colour transform, of
/// widths with and without a tail past whole vectors, at every discard.
#[test]
fn second_life_textures_widen_on_every_line_path() {
    let lossless = || {
        EncodeParams::second_life()
            .into_builder()
            .reversible(true)
            .build()
            .unwrap()
    };
    for (w, h) in [(256, 256), (200, 120), (37, 23), (16, 16), (100, 1)] {
        for n in [1, 2, 3] {
            for (kind, params) in [
                ("lossy", EncodeParams::second_life()),
                ("lossless", lossless()),
            ] {
                let data = encode(w, h, n, params);
                for reduce in 0..=3 {
                    for fixed in [true, false] {
                        let req = DecodeRequest::new().reduce(reduce).fixed_point(fixed);
                        let name = format!("{w}x{h}x{n} {kind} reduce {reduce} fixed {fixed}");
                        check(&name, &data, &req);
                    }
                }
                let name = format!("{w}x{h}x{n} {kind} flipped");
                check(&name, &data, &DecodeRequest::new().flip_rows(true));
                if w >= 8 && h >= 8 {
                    let name = format!("{w}x{h}x{n} {kind} region");
                    check(
                        &name,
                        &data,
                        &DecodeRequest::new().region(3, 2, w / 2, h / 2),
                    );
                }
            }
        }
    }
}

/// HT code-blocks, tiles side by side, decoded at once over threads, and
/// a decode of the first component alone of an RGB image.
#[test]
fn tiles_threads_and_components_widen() {
    let threads = ScopedThreads::new(4);
    let ht = EncodeParams::builder()
        .block_style(BlockStyle::HT)
        .build()
        .unwrap();
    let tiled = EncodeParams::builder()
        .tiles(Tiles::new(64, 48))
        .build()
        .unwrap();
    for n in [1, 2, 3] {
        for (kind, params) in [("ht", ht.clone()), ("tiled", tiled.clone())] {
            let data = encode(200, 150, n, params);
            check(&format!("{kind} {n}"), &data, &DecodeRequest::new());
            let req = DecodeRequest::new().executor(&threads);
            check(&format!("{kind} {n} threads"), &data, &req);
        }
    }
    let data = encode(96, 64, 3, EncodeParams::second_life());
    for c in 0..3u16 {
        check(
            &format!("component {c}"),
            &data,
            &DecodeRequest::new().components(c..=c),
        );
    }
    check(
        "components 1 and 2",
        &data,
        &DecodeRequest::new().components(1..3),
    );
}

/// Prefixes, where tiles and components decode to their mid-level, and
/// the first lines of a texture come a row of code-blocks at a time.
#[test]
fn prefixes_widen() {
    for n in [1, 2, 3] {
        let data = encode(256, 192, n, EncodeParams::second_life());
        let sot = data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
        for len in [sot + 2, sot + 40, 600, 2000, data.len() / 3, data.len() - 7] {
            let prefix = &data[..len];
            check(&format!("{n} at {len}"), prefix, &DecodeRequest::new());
        }
        let cs = Codestream::parse_main_header(&data[..sot], Mode::Lenient).unwrap();
        let req = DecodeRequest::new().format(PixelFormat::Rgba8);
        let image = Decoder::new().decode(&cs, &data[..sot], &req).unwrap();
        let want = widened(&vec![128; 256 * 192 * usize::from(n)], usize::from(n));
        assert!(image.as_u8().unwrap() == want, "{n}: the main header alone");
    }
}

/// Decodes that make planes first: components deeper than 8 bits,
/// subsampled components brought to the image's size, and a conversion to
/// sRGB.
#[test]
fn planes_widen_as_they_are_interleaved() {
    for n in [1u8, 2, 3] {
        let samples: Vec<u16> = pixels(80, 60, n * 2)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&p| u16::from_le_bytes(p) & 0x0FFF)
            .collect();
        let image = ImageRef16::new(&samples, 80, 60, 80 * usize::from(n), n).precision(12);
        for reversible in [false, true] {
            let params = EncodeParams::builder()
                .reversible(reversible)
                .build()
                .unwrap();
            let data = Encoder::new(params).encode16(&image).unwrap();
            let name = format!("12 bits, {n} channels, reversible {reversible}");
            check(
                &name,
                &data,
                &DecodeRequest::new()
                    .format(PixelFormat::from_channels(usize::from(n), 8).unwrap()),
            );
        }
    }
    let luma = pixels(64, 64, 1);
    let chroma = pixels(32, 32, 2);
    let (cb, cr): (Vec<u8>, Vec<u8>) = chroma
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[b, r]| (b, r))
        .unzip();
    let comps = [
        ComponentRef::new(&*luma, 64, 64, 64),
        ComponentRef::new(&*cb, 32, 32, 32).subsampling(2, 2),
        ComponentRef::new(&*cr, 32, 32, 32).subsampling(2, 2),
    ];
    let data = Encoder::new(EncodeParams::new())
        .encode_components(&Components::new(64, 64, &comps))
        .unwrap();
    for interpolate in [false, true] {
        let req = DecodeRequest::new().upsample(true).interpolate(interpolate);
        check(
            &format!("subsampled, interpolated {interpolate}"),
            &data,
            &req,
        );
    }
    let grey = encode(48, 40, 1, EncodeParams::second_life());
    check("grey to sRGB", &grey, &DecodeRequest::new().srgb(true));
    let rgb = encode(48, 40, 3, EncodeParams::second_life());
    check("RGB to sRGB", &rgb, &DecodeRequest::new().srgb(true));
}

/// Formats that are not one to three channels widened stay refused, and
/// so do rows handed out as they are made, which give the channels as the
/// components do.
#[test]
fn other_widenings_are_refused() {
    let rgba = encode(32, 32, 4, EncodeParams::second_life());
    let cs = Codestream::parse(&rgba, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().format(PixelFormat::Rgba8);
    let image = Decoder::new().decode(&cs, &rgba, &req).unwrap();
    assert_eq!(image.as_u8().unwrap().len(), 32 * 32 * 4);
    let grey = encode(32, 32, 1, EncodeParams::second_life());
    let cs = Codestream::parse(&grey, Mode::Lenient).unwrap();
    for format in [
        PixelFormat::Rgba16,
        PixelFormat::Rgb8,
        PixelFormat::GrayAlpha8,
    ] {
        let req = DecodeRequest::new().format(format);
        assert!(
            matches!(cs.decoded_shape(&req), Err(Error::InvalidRequest(_))),
            "{format:?}"
        );
        assert!(matches!(
            Decoder::new().decode(&cs, &grey, &req),
            Err(Error::InvalidRequest(_))
        ));
    }
}

/// Rows handed out as a decode makes them come in the channels the
/// components give.
#[cfg(feature = "rows")]
#[test]
fn rows_are_not_widened() {
    use pnj2k::decode::{Mips, RowSink, Rows};
    struct Nothing;
    impl RowSink for Nothing {
        fn rows(&mut self, _: Rows<'_>) -> Result<(), Error> {
            Ok(())
        }
    }
    let grey = encode(32, 32, 1, EncodeParams::second_life());
    let cs = Codestream::parse(&grey, Mode::Lenient).unwrap();
    let req = DecodeRequest::new().format(PixelFormat::Rgba8);
    assert!(matches!(
        Decoder::new().decode_rows(&cs, &grey, &req, 1, &Mips::new(), &mut Nothing),
        Err(Error::InvalidRequest(_))
    ));
}

/// A tile-component too deep for line-based decoding, decoded whole and
/// written into the pixels beside the others' lines: a region of interest
/// of 30 bit-planes on the first component, put into the main header after
/// encoding, so that every coefficient of it lies above the shift.
#[test]
fn deep_components_widen_beside_the_others() {
    for n in [1u8, 2, 3] {
        for reversible in [false, true] {
            let params = EncodeParams::builder()
                .reversible(reversible)
                .levels(3)
                .build()
                .unwrap();
            let mut data = encode(64, 48, n, params);
            // RGN for component 0: maxshift, 30 bit-planes.
            let sot = data.windows(2).position(|w| w == [0xFF, 0x90]).unwrap();
            data.splice(sot..sot, [0xFF, 0x5E, 0, 5, 0, 0, 30]);
            let name = format!("deep first of {n}, reversible {reversible}");
            check(&name, &data, &DecodeRequest::new());
            let half = &data[..data.len() / 2];
            check(&format!("{name}, cut short"), half, &DecodeRequest::new());
        }
    }
}
