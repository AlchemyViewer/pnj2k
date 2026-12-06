//! Transcoding any bytes to HTJ2K never panics, and a lenient transcode
//! never fails where a lenient decode succeeds: [`transcode_check::check`]
//! holds each input to that and to the rest of what a transcode owes a
//! decode. Parsed leniently, the input transcodes wherever a lenient decode
//! of it succeeds, stopped by a limit alone, or by what the transcoder
//! refuses by design (a prefix that holds no layer whole, a code-block
//! deeper than the decoder holds); an HTJ2K codestream or a JPH file passes
//! through as it is. The output decodes at every discard and every layer it
//! keeps to the samples a lenient decode of the input gives there, bit for
//! bit in floating point, unless passes were dropped to a magnitude bound;
//! it conforms, parsing and decoding strictly with no warning, but where it
//! carries a colour transform over components of other bit depths, or a
//! region shift past 37 no lower shift can take, which a strict decode
//! refuses with that flaw's warning alone; and on threads it writes the
//! bytes it writes on one. Parsed strictly, it transcodes where a strict
//! decode succeeds, to the bytes it transcodes to parsed leniently, and is
//! refused where one fails.
//!
//! Decodes into pixels are not compared here: they go through the
//! decoder's choice of fixed point, judged from the data a decode holds,
//! which a damaged input and its whole output may make otherwise.
//!
//! The input's first byte chooses the forms written (bits 0-1: one layer,
//! the input's layers kept, its layers exact, or all three), a magnitude
//! bound (bit 2, from 8 to 36 in fours by bits 3-5) and the threads (bits
//! 6-7, one less than their number), and its second where the data is cut:
//! 254 keeps it whole, as 255 does. The rest is the codestream or JP2 file.

#![no_main]

mod held;
#[expect(
    dead_code,
    reason = "what the check found where it held, which a test reads and the target does not"
)]
mod transcode_check;

use libfuzzer_sys::fuzz_target;
use pnj2k::Limits;
use pnj2k::transcode::Layers;
use transcode_check::{FORMS, How, check};

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, b, data @ ..] = input else {
        return;
    };
    let forms = match a & 3 {
        0 => vec![Layers::One],
        1 => vec![Layers::Kept],
        2 => vec![Layers::Exact],
        _ => FORMS.to_vec(),
    };
    // A bound from 8 to 36 in fours, or none.
    let bound = (a & 4 != 0).then_some(8 + ((a >> 3) & 7) * 4);
    let threads = usize::from(a >> 6) + 1;
    // Cut the data at a fraction of its length, or not at all.
    let len = if *b >= 254 {
        data.len()
    } else {
        data.len() * usize::from(*b) / 255
    };
    let how = How {
        forms,
        threads,
        bound,
        limits: Limits::default()
            .max_area(1 << 18)
            .max_components(4)
            .max_tiles(256)
            .max_code_blocks(1 << 12)
            .max_decoded_bytes(16 << 20),
        most_layers: 4,
        pixels: false,
    };
    if let Err(failure) = check(&data[..len], &how) {
        panic!("{failure}");
    }
});
