//! A region of any bytes, cut at any length and at any discard, decodes to
//! the pixels and samples a decode of the whole image has there, spread
//! over threads or not.
//!
//! The input's first two bytes choose the decode as `decode`'s do, the
//! next four the region: its left edge, top edge, width and height, each in
//! 255ths of the image's as decoded, and the seventh the threads the
//! region's decode spreads over. The rest is the codestream.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{
    Codestream, DecodeRequest, Decoder, Limits, Mode, Pixels, Plane, Samples, ScopedThreads,
};

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, b, rx, ry, rw, rh, t, data @ ..] = input else {
        return;
    };
    let threads = ScopedThreads::new(usize::from(t & 3) + 1);
    let reduce = a & 7;
    let mode = if a & 8 == 0 {
        Mode::Lenient
    } else {
        Mode::Strict
    };
    let planes = a & 16 != 0;
    let layers = (a >> 5).checked_sub(1).map(u16::from);
    let len = if *b == 255 {
        data.len()
    } else {
        data.len() * usize::from(*b) / 255
    };
    let data = &data[..len];
    let limits = Limits::default()
        .max_area(1 << 20)
        .max_components(8)
        .max_tiles(1024)
        .max_code_blocks(1 << 14)
        .max_decoded_bytes(64 << 20);
    let Ok(cs) = Codestream::parse_with_limits(data, mode, limits) else {
        return;
    };
    let mut req = DecodeRequest::new().reduce(reduce);
    if let Some(l) = layers {
        req = req.layers(l);
    }
    // The region in 255ths of the image as the whole decode has it, or as
    // the image's size suggests where that fails.
    let rough = (
        (cs.info().width >> reduce).max(1),
        (cs.info().height >> reduce).max(1),
    );
    let region = |(w, h): (u32, u32)| {
        let part = |n: u32, f: u8| (u64::from(n) * u64::from(f) / 255) as u32;
        (part(w, *rx), part(h, *ry), part(w, *rw), part(h, *rh))
    };
    let mut decoder = Decoder::new();
    if planes {
        let req = req.float_planes(b & 1 == 1);
        let whole = decoder.decode_planes(&cs, data, &req);
        let first = whole.as_ref().ok().and_then(|w| w.planes().first());
        let frame = first.map_or(rough, |p| (p.width(), p.height()));
        let (x, y, w, h) = region(frame);
        let req = req.executor(&threads).region(x, y, w, h);
        let part = decoder.decode_planes(&cs, data, &req);
        let (Ok(whole), Ok(part)) = (whole, part) else {
            return;
        };
        assert_eq!(whole.planes().len(), part.planes().len());
        for (f, p) in whole.planes().iter().zip(part.planes()) {
            assert!(same_samples(f, p), "a region's samples differ");
        }
    } else {
        let n = cs.info().components.min(4);
        let req = req.components(0..n).fixed_point(b & 1 == 1);
        let whole = decoder.decode(&cs, data, &req);
        let frame = whole.as_ref().map_or(rough, |w| (w.width(), w.height()));
        let (x, y, w, h) = region(frame);
        let req = req.executor(&threads).region(x, y, w, h);
        let part = decoder.decode(&cs, data, &req);
        let (Ok(whole), Ok(part)) = (whole, part) else {
            return;
        };
        let (pw, ph) = (w.min(frame.0 - x), h.min(frame.1 - y));
        assert_eq!((part.width(), part.height()), (pw, ph));
        let at = (x, y, pw, ph);
        let channels = whole.format().channels();
        let same = match (whole.pixels(), part.pixels()) {
            (Pixels::U8(f), Pixels::U8(p)) => crop(f, frame.0, channels, at) == *p,
            (Pixels::U16(f), Pixels::U16(p)) => crop(f, frame.0, channels, at) == *p,
            _ => false,
        };
        assert!(same, "a region's pixels differ");
    }
});

/// Whether a region's plane holds the samples the whole image's plane of
/// the component has where the region's lies.
fn same_samples(whole: &Plane, part: &Plane) -> bool {
    let (Some(x), Some(y)) = (
        part.origin().0.checked_sub(whole.origin().0),
        part.origin().1.checked_sub(whole.origin().1),
    ) else {
        return false;
    };
    if x + part.width() > whole.width() || y + part.height() > whole.height() {
        return false;
    }
    let at = (x, y, part.width(), part.height());
    let w = whole.width();
    match (whole.samples(), part.samples()) {
        (Samples::I32(f), Samples::I32(p)) => crop(f, w, 1, at) == *p,
        (Samples::I64(f), Samples::I64(p)) => crop(f, w, 1, at) == *p,
        (Samples::F32(f), Samples::F32(p)) => crop(f, w, 1, at)
            .iter()
            .zip(p)
            .all(|(a, b)| a == b || (a.is_nan() && b.is_nan())),
        (Samples::F64(f), Samples::F64(p)) => crop(f, w, 1, at)
            .iter()
            .zip(p)
            .all(|(a, b)| a == b || (a.is_nan() && b.is_nan())),
        _ => false,
    }
}

/// The `w` by `h` samples at `x`, `y` of rows `width` pixels of `n`
/// samples long.
fn crop<T: Copy>(v: &[T], width: u32, n: usize, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<T> {
    let mut out = Vec::with_capacity(w as usize * h as usize * n);
    for row in y..y + h {
        let start = (row as usize * width as usize + x as usize) * n;
        out.extend_from_slice(&v[start..start + w as usize * n]);
    }
    out
}
