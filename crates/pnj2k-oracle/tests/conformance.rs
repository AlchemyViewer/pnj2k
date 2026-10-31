//! OpenJPEG on the ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams, at
//! full resolution and with every level it allows discarded: it decodes all
//! but those it is known to refuse.
#![cfg(feature = "openjpeg")]

use std::fs;
use std::path::PathBuf;

use pnj2k_oracle::{facts, openjpeg};

/// OpenJPEG does not skip the marker 0xFF30, which has no length and which
/// Part 1 says a decoder skips, in p0_02's main header.
const REFUSED: [&str; 1] = ["p0_02.j2k"];

fn codestreams() -> Vec<(String, Vec<u8>)> {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into");
    let dir = dir.join("input").join("conformance");
    let names = (1..=16)
        .map(|n| format!("p0_{n:02}.j2k"))
        .chain((1..=7).map(|n| format!("p1_{n:02}.j2k")));
    names
        .map(|name| {
            let data = fs::read(dir.join(&name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, data)
        })
        .collect()
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn openjpeg_decodes_profile_0_and_1_but_the_known_refusals() {
    let mut refused = Vec::new();
    for (name, data) in codestreams() {
        let levels = facts::read(&data).map_or(0, |f| f.min_levels);
        let fails = (0..=u32::from(levels))
            .filter(|&reduce| openjpeg::decode_planes(&data, reduce, 0).is_err())
            .count();
        match fails {
            0 => {}
            n if n == usize::from(levels) + 1 => refused.push(name),
            n => panic!(
                "{name}: OpenJPEG refuses {n} of {} reduce levels",
                levels + 1
            ),
        }
    }
    assert_eq!(refused, REFUSED);
}

/// OpenJPEG's heap calls reach the counters: a decode asks for at least the
/// image's samples, as 32-bit integers, and zeroes some of what it asks for.
#[test]
#[cfg(target_env = "msvc")]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn openjpeg_heap_calls_are_counted() {
    let (name, data) = codestreams().swap_remove(0);
    let f = facts::read(&data).unwrap();
    let before = openjpeg::heap_use().unwrap();
    openjpeg::decode_planes(&data, 0, 0).unwrap_or_else(|e| panic!("{name}: {e}"));
    let used = openjpeg::heap_use().unwrap() - before;
    let samples = u64::from(f.width) * u64::from(f.height) * u64::from(f.components);
    assert!(used.calls > 0, "{name}: no heap calls counted");
    assert!(
        used.bytes >= samples * 4,
        "{name}: {used:?} for {samples} samples"
    );
    assert!(used.zeroed > 0, "{name}: {used:?}");
}
