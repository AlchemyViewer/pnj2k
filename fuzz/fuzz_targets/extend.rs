//! A codestream extended over growing prefixes of any bytes decodes each
//! prefix, on the decoder that decoded the shorter ones, as a codestream
//! parsed from it afresh does on a new decoder; and its reach, found
//! without a decode, is the fresh codestream's and, where the decode is
//! of planes at full resolution, the decode's.
//!
//! The input's first two bytes are where the data is cut, as fractions of
//! its length, and the third the decode's discard, output and threads. The
//! rest is the codestream.

#![no_main]

mod extend_check;
mod held;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    extend_check::check(input);
});
