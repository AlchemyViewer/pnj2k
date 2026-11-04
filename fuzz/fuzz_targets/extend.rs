//! A codestream extended over growing prefixes of any bytes decodes each
//! prefix as a codestream parsed from it afresh does, and its reach
//! without a decode is the decode's.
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
