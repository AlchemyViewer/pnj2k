//! Parsing and probing any bytes, in both modes, never panics. A parse
//! that succeeds agrees with the probe on the basics, and so does a main
//! header read alone; it lists its markers, which parses the bytes again;
//! and a codestream kept from it and parsed again over a prefix of the
//! bytes, then over the bytes once more, is each time the codestream a
//! fresh parse of them gives, with the same error where that fails.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{Codestream, Mode};

/// What can be seen of a codestream parsed from `data`, for comparing two.
fn seen(cs: &Codestream, data: &[u8]) -> impl PartialEq + std::fmt::Debug {
    (
        cs.info(),
        cs.components().to_vec(),
        cs.warnings().to_vec(),
        cs.comments().to_vec(),
        cs.min_levels(),
        cs.registration().to_vec(),
        cs.jp2_header().cloned(),
        cs.reach(data),
    )
}

fuzz_target!(|data: &[u8]| {
    held::hold(data);
    let probed = pnj2k::probe(data);
    let basics = |cs: &Codestream| {
        let info = cs.info();
        (info.width, info.height, info.components)
    };
    for mode in [Mode::Lenient, Mode::Strict] {
        if let Ok(header) = Codestream::parse_main_header(data, mode) {
            if let Ok(p) = probed {
                assert_eq!((p.width, p.height, p.components), basics(&header));
            }
            let _ = header.min_levels();
        }
        let Ok(cs) = Codestream::parse(data, mode) else {
            continue;
        };
        // A parse that succeeds agrees with the probe on the basics.
        if let Ok(p) = probed {
            assert_eq!((p.width, p.height, p.components), basics(&cs));
        }
        let _ = cs.min_levels();
        for w in cs.warnings() {
            let _ = w.to_string();
        }
        // The markers come of a second parse of the bytes parsed, with the
        // same mode and limits, which succeeds as the first did.
        let markers = cs.markers(data);
        assert!(markers.is_ok(), "{markers:?}");
        // A codestream parsed again is a fresh parse of what it is given:
        // a prefix, whose main header it may take again, then the whole.
        let mut kept = cs.clone();
        for part in [&data[..data.len() / 2], data] {
            let again = kept.parse_again(part);
            match Codestream::parse(part, mode) {
                Ok(fresh) => {
                    assert_eq!(again, Ok(()));
                    assert_eq!(seen(&kept, part), seen(&fresh, part));
                }
                Err(error) => assert_eq!(again, Err(error)),
            }
        }
    }
});
