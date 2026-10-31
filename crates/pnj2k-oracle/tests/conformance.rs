//! OpenJPEG on the ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams, at
//! full resolution and with every level it allows discarded: it decodes all
//! but those it is known to refuse. And pnj2k against OpenJPEG on every
//! codestream and JP2 file the conformance directory holds.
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

/// pnj2k and OpenJPEG on every codestream and JP2 file in the conformance
/// directory, the Profile 0 and 1 streams OpenJPEG refuses aside: reversible
/// ones bit for bit, irreversible ones within 2. JP2 files are compared as
/// their channels, palettes and channel definitions applied, where those
/// are all 8-bit and one size.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn pnj2k_matches_openjpeg_on_every_file() {
    use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into")
        .join("input")
        .join("conformance");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c", ".jp2"].iter().any(|ext| n.ends_with(ext)))
        .filter(|n| !REFUSED.contains(&n.as_str()))
        .collect();
    names.sort();
    assert!(names.len() > 50, "{} files", names.len());
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        let theirs = openjpeg::decode_planes(&data, 0, 0)
            .unwrap_or_else(|e| panic!("{name}: OpenJPEG: {e}"));
        let allowed = if pnj2k::probe(&data).unwrap().reversible {
            0
        } else {
            2
        };
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap_or_else(|e| panic!("{name}: {e}"));
        let req = DecodeRequest::new();
        let eight_bit = theirs.iter().all(|p| p.precision == 8 && !p.signed);
        let one_size = theirs
            .iter()
            .all(|p| (p.width, p.height) == (theirs[0].width, theirs[0].height));
        // Each channel of each decode, as rows of samples.
        let ours: Vec<(u32, u32, Vec<i64>)> =
            if name.ends_with(".jp2") && one_size && eight_bit && theirs.len() <= 4 {
                let image = decoder
                    .decode(&cs, &data, &req)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                let (w, h, n) = (image.width(), image.height(), image.format().channels());
                let samples: Vec<i64> = match image.pixels() {
                    pnj2k::Pixels::U8(v) => v.iter().map(|&s| i64::from(s)).collect(),
                    pnj2k::Pixels::U16(v) => v.iter().map(|&s| i64::from(s)).collect(),
                    _ => unreachable!(),
                };
                (0..n)
                    .map(|c| (w, h, samples.iter().skip(c).step_by(n).copied().collect()))
                    .collect()
            } else {
                let planes = decoder
                    .decode_planes(&cs, &data, &req)
                    .unwrap_or_else(|e| panic!("{name}: {e}"));
                planes
                    .planes()
                    .iter()
                    .map(|p| {
                        let v = (0..p.height())
                            .flat_map(|y| (0..p.width()).map(move |x| (x, y)))
                            .map(|(x, y)| p.get(x, y))
                            .collect();
                        (p.width(), p.height(), v)
                    })
                    .collect()
            };
        if ours.len() != theirs.len() {
            failures.push(format!(
                "{name}: {} channels, OpenJPEG {}",
                ours.len(),
                theirs.len()
            ));
            continue;
        }
        for (c, ((w, h, a), b)) in ours.iter().zip(&theirs).enumerate() {
            if (*w, *h) != (b.width, b.height) {
                failures.push(format!("{name} channel {c}: size differs"));
                continue;
            }
            let max = a
                .iter()
                .zip(&b.samples)
                .map(|(&x, &y)| (x - i64::from(y)).abs())
                .max()
                .unwrap_or(0);
            if max > allowed {
                failures.push(format!("{name} channel {c}: differs by {max}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{}",
        failures.join(
            "
"
        )
    );
}
