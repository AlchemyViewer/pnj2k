//! A codestream extended over growing prefixes of any bytes decodes each
//! prefix as a codestream parsed from it afresh does, and its reach
//! without a decode is the decode's.
//!
//! The input's first two bytes are where the data is cut, as fractions of
//! its length, and the third the decode's discard, output and threads. The
//! rest is the codestream.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{Codestream, DecodeRequest, Decoder, Limits, Mode, ScopedThreads};

fuzz_target!(|input: &[u8]| {
    held::hold(input);
    let [a, b, c, data @ ..] = input else {
        return;
    };
    let limits = Limits::default()
        .max_area(1 << 18)
        .max_components(8)
        .max_tiles(256)
        .max_code_blocks(1 << 12)
        .max_decoded_bytes(16 << 20);
    let mut cuts = [
        data.len() * usize::from(*a) / 255,
        data.len() * usize::from(*b) / 255,
        data.len(),
    ];
    cuts.sort_unstable();
    let threads = ScopedThreads::new(usize::from((c >> 4) & 3) + 1);
    let req = DecodeRequest::new()
        .reduce(c & 3)
        .fixed_point(c & 4 != 0)
        .executor(&threads);
    let planes = c & 8 != 0;
    let Ok(mut extended) = Codestream::parse_with_limits(&data[..cuts[0]], Mode::Lenient, limits)
    else {
        return;
    };
    let mut decoder = Decoder::new();
    for &cut in &cuts {
        let prefix = &data[..cut];
        if extended.extend(prefix).is_err() {
            return;
        }
        let Ok(fresh) = Codestream::parse_with_limits(prefix, Mode::Lenient, limits) else {
            return;
        };
        if planes {
            let a = decoder.decode_planes(&extended, prefix, &req);
            let b = decoder.decode_planes(&fresh, prefix, &req);
            match (a, b) {
                (Ok(a), Ok(b)) => assert_eq!(a, b),
                (a, b) => assert_eq!(a.is_ok(), b.is_ok()),
            }
        } else {
            let n = fresh.info().components.min(4);
            let req = req.clone().components(0..n);
            let a = decoder.decode(&extended, prefix, &req);
            let b = decoder.decode(&fresh, prefix, &req);
            match (a, b) {
                (Ok(a), Ok(b)) => assert_eq!(a, b),
                (a, b) => assert_eq!(a.is_ok(), b.is_ok()),
            }
        }
        if let (Ok(with), Ok(without)) = (fresh.reach(prefix), extended.reach(prefix)) {
            assert_eq!(with, without);
        }
    }
});
