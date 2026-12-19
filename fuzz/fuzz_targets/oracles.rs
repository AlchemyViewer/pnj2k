//! A decoder that decoded before decodes as a new one does, a decode into
//! a caller's buffer writes what a decode gives, and each layer's end cuts
//! a prefix that holds the layer.
//!
//! The input's first byte chooses the check and the decode: bits 0-1 the
//! check, bits 2-4 the levels discarded, bit 5 fixed point (or
//! floating-point planes where it is clear), bit 6 16-bit pixels, bit 7
//! strict mode. Its second byte is where the data is cut, in 255ths of its
//! length (255 keeps it whole), and its third the check's own. The rest is
//! the codestream.
//!
//! - 0: a decode into a caller's buffer of the least length it may have,
//!   its rows flipped where the third byte's bit 0 says and up to seven
//!   pixels apart past their length (bits 1-3), made twice by one decoder,
//!   writes the pixels, reach and warnings a decode gives, or fails as it
//!   does.
//! - 1: a decoder that decoded another codestream, the data before the
//!   third byte's 255ths of it, decodes the rest, cut, into pixels and
//!   into planes, as a new decoder does. Where the third byte is 0, the
//!   decoder first decodes the same codestream with the other arithmetic,
//!   the other sample width and one level more or fewer discarded.
//! - 2: a viewer's stream: a codestream parsed from a prefix, the third
//!   byte's 255ths of the data, and decoded, then parsed again over the
//!   data cut (`parse_again`), or extended over it, and decoded by the
//!   same decoder, decodes as a fresh parse on a new decoder does.
//! - 3: of a codestream that parses strictly, whole and with no warning,
//!   each layer's end (`layer_ends`) cuts the shortest prefix that holds
//!   the layer at full resolution, but under packed packet headers, where
//!   it may be longer.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::decode::{ImageMut, PixelFormat, Pixels, Planes, Samples};
use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Limits, Mode};

/// The limits of the `decode` target.
fn limits() -> Limits {
    Limits::default()
        .max_area(1 << 20)
        .max_components(8)
        .max_tiles(1024)
        .max_code_blocks(1 << 14)
        .max_decoded_bytes(64 << 20)
}

/// The decode the first byte asks for.
#[derive(Clone, Copy)]
struct Ask {
    reduce: u8,
    fixed: bool,
    bits: u32,
    mode: Mode,
}

impl Ask {
    /// The decode a check asks for the first time: the other arithmetic and
    /// sample width, one level more or fewer discarded.
    fn other(self) -> Self {
        Self {
            reduce: self.reduce ^ 1,
            fixed: !self.fixed,
            bits: 24 - self.bits,
            mode: self.mode,
        }
    }

    /// Pixels of the first four components, or fewer, in the sample width
    /// asked.
    fn pixels(self, cs: &Codestream) -> Option<DecodeRequest<'static>> {
        let n = cs.info().components.min(4);
        let format = PixelFormat::from_channels(usize::from(n), self.bits)?;
        Some(
            DecodeRequest::new()
                .reduce(self.reduce)
                .fixed_point(self.fixed)
                .components(0..n)
                .format(format),
        )
    }

    /// Planes of every component, unrounded or in fixed point.
    fn planes(self) -> DecodeRequest<'static> {
        DecodeRequest::new()
            .reduce(self.reduce)
            .float_planes(!self.fixed)
    }
}

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, b, c, rest @ ..] = input else {
        return;
    };
    let ask = Ask {
        reduce: (a >> 2) & 7,
        fixed: a & 32 != 0,
        bits: if a & 64 != 0 { 16 } else { 8 },
        mode: if a & 128 != 0 {
            Mode::Strict
        } else {
            Mode::Lenient
        },
    };
    let cut = |data: &[u8]| {
        if *b == 255 {
            data.len()
        } else {
            data.len() * usize::from(*b) / 255
        }
    };
    let at = rest.len() * usize::from(*c) / 255;
    match a & 3 {
        0 => into(&rest[..cut(rest)], ask, *c),
        1 => {
            let (first, second) = rest.split_at(at);
            reuse(first, &second[..cut(second)], ask);
        }
        2 => stream(&rest[..at], &rest[..cut(rest)], ask),
        _ => layer_ends(rest),
    }
});

/// Check 0: `decode_into` against `decode`.
fn into(data: &[u8], ask: Ask, layout: u8) {
    let Ok(cs) = Codestream::parse(
        data,
        pnj2k::ParseOptions::new().mode(ask.mode).limits(limits()),
    ) else {
        return;
    };
    let Some(req) = ask.pixels(&cs) else {
        return;
    };
    let req = req.flip_rows(layout & 1 != 0);
    let Ok(shape) = cs.decoded_shape(&req) else {
        return;
    };
    let want = Decoder::new().decode(&cs, data, &req);
    let channels = shape.format.channels();
    let row = shape.width as usize * channels;
    let stride = row + usize::from(layout >> 1 & 7) * channels;
    // Every row but the last at its stride, the last only as long as its
    // pixels: an image of no rows takes an empty buffer.
    let height = shape.height as usize;
    let len = height.checked_sub(1).map_or(0, |rows| rows * stride + row);
    if len > 16 << 20 {
        return;
    }
    let mut decoder = Decoder::new();
    for pass in ["first", "second"] {
        let (got, written) = if shape.format.bits() == 8 {
            let mut buf = vec![0xA5u8; len];
            let image = ImageMut::new(&mut buf, shape.width, shape.height, stride);
            let got = decoder.decode_into(&cs, data, &req, image);
            (got, Pixels::U8(rows(&buf, row, stride, height)))
        } else {
            let mut buf = vec![0xA5A5u16; len];
            let image = ImageMut::new_u16(&mut buf, shape.width, shape.height, stride);
            let got = decoder.decode_into(&cs, data, &req, image);
            (got, Pixels::U16(rows(&buf, row, stride, height)))
        };
        match (&want, &got) {
            (Ok(w), Ok(g)) => {
                assert!(
                    *w.pixels() == written,
                    "the {pass} decode_into wrote other pixels than decode gives"
                );
                assert_eq!(w.format(), g.format(), "{pass} decode_into");
                assert_eq!(w.reach(), g.reach(), "{pass} decode_into");
                assert_eq!(w.warnings(), g.warnings(), "{pass} decode_into");
            }
            (Err(e), Err(f)) => assert_eq!(e, f, "{pass} decode_into"),
            (w, g) => panic!(
                "decode gives {:?}, the {pass} decode_into {:?}",
                w.as_ref().err(),
                g.as_ref().err()
            ),
        }
    }
}

/// The `row` samples of each of `height` rows `stride` samples apart.
fn rows<T: Copy>(buf: &[T], row: usize, stride: usize, height: usize) -> Vec<T> {
    (0..height)
        .flat_map(|y| &buf[y * stride..y * stride + row])
        .copied()
        .collect()
}

/// Check 1: a decoder that decoded `first` decodes `second` as a new one
/// does.
fn reuse(first: &[u8], second: &[u8], ask: Ask) {
    let Ok(cs) = Codestream::parse(
        second,
        pnj2k::ParseOptions::new().mode(ask.mode).limits(limits()),
    ) else {
        return;
    };
    let mut decoder = Decoder::new();
    if first.is_empty() {
        let other = ask.other();
        if let Some(req) = other.pixels(&cs) {
            let _ = decoder.decode(&cs, second, &req);
        }
        let _ = decoder.decode_planes(&cs, second, &other.planes());
    } else if let Ok(before) = Codestream::parse(
        first,
        pnj2k::ParseOptions::new().mode(ask.mode).limits(limits()),
    ) {
        let _ = decoder.decode_planes(&before, first, &ask.planes());
        if let Some(req) = ask.pixels(&before) {
            let _ = decoder.decode(&before, first, &req);
        }
    }
    if let Some(req) = ask.pixels(&cs) {
        let a = decoder.decode(&cs, second, &req);
        let b = Decoder::new().decode(&cs, second, &req);
        assert_eq!(a, b, "a decoder that decoded before gives other pixels");
    }
    let a = decoder.decode_planes(&cs, second, &ask.planes());
    let b = Decoder::new().decode_planes(&cs, second, &ask.planes());
    same_planes(&a, &b, "a decoder that decoded before");
}

/// Check 2: a codestream kept from a prefix and parsed again or extended,
/// decoded by the decoder that decoded the prefix, against a fresh parse
/// on a new decoder.
fn stream(first: &[u8], data: &[u8], ask: Ask) {
    let Ok(kept) = Codestream::parse(
        first,
        pnj2k::ParseOptions::new().mode(ask.mode).limits(limits()),
    ) else {
        return;
    };
    let mut decoder = Decoder::new();
    if let Some(req) = ask.pixels(&kept) {
        let _ = decoder.decode(&kept, first, &req);
    }
    let _ = decoder.decode_planes(&kept, first, &ask.planes());
    let Ok(fresh) = Codestream::parse(
        data,
        pnj2k::ParseOptions::new().mode(ask.mode).limits(limits()),
    ) else {
        return;
    };
    let mut again = kept.clone();
    let again = again.parse_again(data).map(|()| again);
    let mut extended = kept;
    let extended = extended.extend(data).map(|()| extended);
    for (what, cs) in [("parse_again", again), ("extend", extended)] {
        let Ok(cs) = cs else {
            continue;
        };
        let a = decoder.decode_planes(&cs, data, &ask.planes());
        let b = Decoder::new().decode_planes(&fresh, data, &ask.planes());
        same_planes(&a, &b, what);
        if let Some(req) = ask.pixels(&fresh) {
            let a = decoder.decode(&cs, data, &req);
            let b = Decoder::new().decode(&fresh, data, &req);
            assert_eq!(a, b, "{what}: a kept decoder gives other pixels");
        }
    }
}

/// Check 3: each layer's end against the reach of the prefix it cuts.
fn layer_ends(data: &[u8]) {
    let Ok(cs) = Codestream::parse(
        data,
        pnj2k::ParseOptions::new()
            .mode(Mode::Strict)
            .limits(limits()),
    ) else {
        return;
    };
    let Ok(whole) = cs.reach(data) else {
        return;
    };
    if !whole.is_complete() || !cs.warnings().is_empty() {
        return;
    }
    let ends = match cs.layer_ends(data) {
        Ok(ends) => ends,
        Err(error) => panic!("layer_ends fails where reach succeeds: {error}"),
    };
    // PPM and PPT: a prefix that ends before an SOP marker segment can
    // keep a packet whose packed header a longer prefix cuts.
    let packed = cs
        .markers(data)
        .expect("a codestream lists the markers of the data it was parsed from")
        .iter()
        .any(|m| matches!(m.code, 0xFF60 | 0xFF61));
    let held = |len: usize| {
        let prefix = &data[..len];
        Codestream::parse(prefix, limits())
            .and_then(|cut| cut.reach(prefix))
            .map(|reach| reach.layers(0))
    };
    let mut last = 0;
    for (layer, &end) in ends.iter().enumerate() {
        let end = usize::try_from(end).expect("an end within the data");
        assert!(
            end <= data.len(),
            "layer {layer} ends at {end}, past the data"
        );
        assert!(end >= last, "layer {layer} ends at {end}, before {last}");
        last = end;
        let layers = u16::try_from(layer + 1).expect("a layer count");
        if let Ok(reach) = held(end) {
            assert!(
                reach >= Some(layers),
                "layer {layer}'s end {end} cuts a prefix of {reach:?} layers"
            );
        }
        if !packed
            && end > 0
            && let Ok(reach) = held(end - 1)
        {
            assert!(
                reach < Some(layers),
                "a byte short of layer {layer}'s end {end}, a prefix holds {reach:?} layers"
            );
        }
    }
}

/// Fails unless two decodes into planes gave the same, planes to the bit,
/// reach and warnings, or the same error.
fn same_planes(a: &Result<Planes, Error>, b: &Result<Planes, Error>, what: &str) {
    match (a, b) {
        (Ok(a), Ok(b)) => {
            assert_eq!(a.reach(), b.reach(), "{what}: reach");
            assert_eq!(a.warnings(), b.warnings(), "{what}: warnings");
            assert_eq!(a.planes().len(), b.planes().len(), "{what}: planes");
            for (x, y) in a.planes().iter().zip(b.planes()) {
                assert_eq!(
                    (x.origin(), x.width(), x.height(), x.precision(), x.signed()),
                    (y.origin(), y.width(), y.height(), y.precision(), y.signed()),
                    "{what}: a plane's shape"
                );
                assert!(same(x.samples(), y.samples()), "{what}: a plane's samples");
            }
        }
        (Err(e), Err(f)) => assert_eq!(e, f, "{what}"),
        _ => panic!(
            "{what}: {:?} where a new decoder gives {:?}",
            a.as_ref().err(),
            b.as_ref().err()
        ),
    }
}

/// Whether two planes hold the same samples, bit for bit.
fn same(a: &Samples, b: &Samples) -> bool {
    match (a, b) {
        (Samples::F32(a), Samples::F32(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (Samples::F64(a), Samples::F64(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        (Samples::I32(a), Samples::I32(b)) => a == b,
        (Samples::I64(a), Samples::I64(b)) => a == b,
        _ => false,
    }
}
