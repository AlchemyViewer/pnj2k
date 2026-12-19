//! Decoding any bytes, cut at any length and at any discard, never panics
//! and never allocates past the limits.
//!
//! The input's first two bytes choose the decode: the discard, the mode,
//! the output and its wavelet arithmetic, and where the data is cut. The
//! rest is the codestream.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{Codestream, DecodeRequest, Decoder, Limits, Mode};

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, b, data @ ..] = input else {
        return;
    };
    let reduce = a & 7;
    let mode = if a & 8 == 0 {
        Mode::Lenient
    } else {
        Mode::Strict
    };
    let planes = a & 16 != 0;
    let layers = (a >> 5).checked_sub(1).map(u16::from);
    // Cut the data at a fraction of its length, or not at all.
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
    let Ok(cs) = Codestream::parse(data, pnj2k::ParseOptions::new().mode(mode).limits(limits))
    else {
        return;
    };
    let mut req = DecodeRequest::new().reduce(reduce);
    if let Some(l) = layers {
        req = req.layers(l);
    }
    let mut decoder = Decoder::new();
    if planes {
        let _ = decoder.decode_planes(&cs, data, &req.float_planes(b & 1 == 1));
    } else {
        // The irreversible wavelet in 16-bit fixed point, or in floating
        // point.
        let n = cs.info().components.min(4);
        let req = req.components(0..n).fixed_point(b & 1 == 1);
        let _ = decoder.decode(&cs, data, &req);
    }
});
