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
mod region_check;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    region_check::check(input);
});
