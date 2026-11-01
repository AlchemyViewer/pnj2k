//! Parsing and probing any bytes, in both modes, never panics.

#![no_main]

mod held;

use libfuzzer_sys::fuzz_target;
use pnj2k::{Codestream, Mode};

fuzz_target!(|data: &[u8]| {
    held::hold(data);
    let probed = pnj2k::probe(data);
    for mode in [Mode::Lenient, Mode::Strict] {
        if let Ok(cs) = Codestream::parse(data, mode) {
            let info = cs.info();
            // A parse that succeeds agrees with the probe on the basics.
            if let Ok(p) = probed {
                assert_eq!(
                    (p.width, p.height, p.components),
                    (info.width, info.height, info.components)
                );
            }
            let _ = cs.min_levels();
            for w in cs.warnings() {
                let _ = w.to_string();
            }
        }
    }
});
