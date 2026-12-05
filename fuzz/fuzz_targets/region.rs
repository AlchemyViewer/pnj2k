//! A region of any bytes, cut at any length and at any discard, decodes to
//! the pixels and samples a decode of the whole image has there, spread
//! over threads or not, and over threads of several groups, which split a
//! tile's rows into two bands, or not.
//!
//! The input's first two bytes choose the decode as `decode`'s do, the
//! next four the region: its left edge, top edge, width and height, each in
//! 255ths of the image's as decoded, and the seventh the threads the
//! region's decode spreads over: bits 0-1 one less than their number, bit
//! 2 threads of two groups, or of three where bit 3 says, bit 4 those
//! groups' jobs run in turn on the caller's thread. The rest is the
//! codestream.

#![no_main]

mod held;
mod region_check;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    region_check::check(input);
});
