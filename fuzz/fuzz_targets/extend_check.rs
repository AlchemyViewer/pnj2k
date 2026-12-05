//! A codestream extended over growing prefixes of any bytes decodes each
//! prefix as a codestream parsed from it afresh does, and its reach
//! without a decode is the decode's.
//!
//! The input's first two bytes are where the data is cut, as fractions of
//! its length, and the third the decode's discard, output and threads. The
//! rest is the codestream.

use pnj2k::{Codestream, DecodeRequest, Decoder, Limits, Mode, decode::ScopedThreads};

pub(crate) fn check(input: &[u8]) {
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
        let extension = extended.extend(prefix);
        let fresh = match Codestream::parse_with_limits(prefix, Mode::Lenient, limits) {
            Ok(fresh) => fresh,
            Err(error) => {
                assert_eq!(extension, Err(error));
                return;
            }
        };
        // Both paths must read packets and retain every tile's layout:
        // parsing alone does neither and may legitimately use less memory.
        let from_scratch = fresh.clone().extend(prefix);
        assert_eq!(extension, from_scratch);
        if extension.is_err() {
            return;
        }
        // The extended codestream decodes on the decoder that decoded the
        // shorter prefixes, as a viewer's does, and the fresh one on a new
        // decoder: what a decoder keeps from one decode for the next cannot
        // then make both sides alike where a new decoder decodes otherwise.
        if planes {
            let a = decoder.decode_planes(&extended, prefix, &req);
            let b = Decoder::new().decode_planes(&fresh, prefix, &req);
            assert_eq!(a, b);
        } else {
            let n = fresh.info().components.min(4);
            let req = req.clone().components(0..n);
            let a = decoder.decode(&extended, prefix, &req);
            let b = Decoder::new().decode(&fresh, prefix, &req);
            assert_eq!(a, b);
        }
        assert_eq!(fresh.reach(prefix), extended.reach(prefix));
    }
}
