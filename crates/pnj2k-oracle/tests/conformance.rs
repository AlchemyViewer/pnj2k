//! OpenJPEG on the ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams, at
//! full resolution and with every level it allows discarded: it decodes all
//! but those it is known to refuse. And pnj2k against OpenJPEG on every
//! codestream and JP2 file the conformance directory holds.
#![cfg(feature = "openjpeg")]

use std::fs;
use std::path::{Path, PathBuf};

use pnj2k_oracle::{facts, openjpeg};

/// Some viewer builds refuse the lengthless 0xFF30 in p0_02's main header.
/// Stock 2.5.4's unknown-marker reader skips it and decodes the file.
/// Either outcome is allowed; a build that decodes it is compared below.
const MAY_REFUSE: [&str; 1] = ["p0_02.j2k"];

/// Stock OpenJPEG 2.5.4's 9/7 inverse calls `opj_aligned_malloc(0)` for
/// these empty reduced tiles, and its allocator returns NULL. In p1_05,
/// tile 225 spans (526, 520)..(529, 524), empty at reduce 5; tile 1 spans
/// (17, 12)..(45, 39), empty at reduce 6. Reduce 7 takes the inverse's
/// one-resolution early return and succeeds. Among p1_06's 3-by-3 tiles,
/// tile 16 spans (9, 9)..(12, 12), empty at reduce 2, and tile 6 spans
/// (3, 3)..(6, 6), empty at reduce 3. A build that fixes this may decode
/// these requests too; every other reduction must still decode.
/// See OpenJPEG v2.5.4's `opj_dwt_decode_tile_97` and `opj_aligned_alloc_n`.
const REDUCED_REFUSALS: [(&str, u32, &str); 4] = [
    ("p1_05.j2k", 5, "Failed to decode tile 225/225"),
    ("p1_05.j2k", 6, "Failed to decode tile 1/225"),
    ("p1_06.j2k", 2, "Failed to decode tile 16/16"),
    ("p1_06.j2k", 3, "Failed to decode tile 6/16"),
];

/// Irreversible channels with a region of interest, and their class 1
/// reference images (T.803). OpenJPEG 2.5.4 brings a region's doubled
/// magnitudes down by the shift and so reconstructs its coefficients at
/// the bottom of their interval (r = 0), where pnj2k takes the middle, as
/// for every other coefficient (T.800 E.1.1.2 leaves r to the decoder).
/// p0_06's steps are coarse, and the two decodes lie hundreds apart. Such a
/// channel is held to its reference instead: pnj2k's mean squared error
/// against it is no more than OpenJPEG's.
const REGIONS: [(&str, usize, &str); 1] = [("p0_06.j2k", 0, "c1p0_06_0.pgx")];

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
    let mut unexpected = Vec::new();
    for (name, data) in codestreams() {
        let levels = facts::read(&data)
            .unwrap_or_else(|| panic!("{name}: cannot read the conformance headers"))
            .min_levels;
        let fails = (0..=u32::from(levels))
            .filter_map(|reduce| {
                openjpeg::decode_planes(&data, reduce, 0)
                    .err()
                    .map(|error| (reduce, error.to_string()))
            })
            .collect::<Vec<_>>();
        if fails.len() == usize::from(levels) + 1 && MAY_REFUSE.contains(&name.as_str()) {
            continue;
        }
        if !fails.iter().all(|(reduce, error)| {
            REDUCED_REFUSALS.iter().any(|&(file, level, diagnostic)| {
                name == file && *reduce == level && error.contains(diagnostic)
            })
        }) {
            unexpected.push(format!("{name}: unexpected OpenJPEG refusals: {fails:?}"));
        }
    }
    assert!(unexpected.is_empty(), "{}", unexpected.join("\n"));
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
/// ones bit for bit, irreversible ones within 2, and a region's channels
/// ([`REGIONS`]) against their reference, pnj2k decoding in floating point
/// and as a decode does by default. JP2 files are compared as their
/// channels, palettes and channel definitions applied, where those are all
/// 8-bit and one size.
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
        .collect();
    names.sort();
    assert!(names.len() > 50, "{} files", names.len());
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        let theirs = match openjpeg::decode_planes(&data, 0, 0) {
            Ok(planes) => planes,
            Err(_) if MAY_REFUSE.contains(&name.as_str()) => continue,
            Err(error) => panic!("{name}: OpenJPEG: {error}"),
        };
        let allowed = if pnj2k::probe(&data).unwrap().reversible {
            0
        } else {
            2
        };
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap_or_else(|e| panic!("{name}: {e}"));
        // Floating point, the arithmetic of the compliance claims, and the
        // default, fixed point where the data is not fine.
        let requests = [
            ("floating point", DecodeRequest::new().fixed_point(false)),
            ("the default", DecodeRequest::new()),
        ];
        for (arithmetic, req) in requests {
            let eight_bit = theirs.iter().all(|p| p.precision == 8 && !p.signed);
            let one_size = theirs
                .iter()
                .all(|p| (p.width, p.height) == (theirs[0].width, theirs[0].height));
            // Each channel of each decode, as rows of samples.
            let ours: Vec<(u32, u32, Vec<i64>)> =
                // The conformance files' names are lower case.
                if Path::new(name).extension() == Some("jp2".as_ref())
                    && one_size
                    && eight_bit
                    && theirs.len() <= 4
                {
                    let image = decoder
                        .decode(&cs, &data, &req)
                        .unwrap_or_else(|e| panic!("{name}: {e}"));
                    let (w, h, n) = (image.width(), image.height(), image.format().channels());
                    let samples: Vec<i64> = match image.pixels() {
                        pnj2k::decode::Pixels::U8(v) => v.iter().map(|&s| i64::from(s)).collect(),
                        pnj2k::decode::Pixels::U16(v) => v.iter().map(|&s| i64::from(s)).collect(),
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
                    "{name}, {arithmetic}: {} channels, OpenJPEG {}",
                    ours.len(),
                    theirs.len()
                ));
                continue;
            }
            for (c, ((w, h, a), b)) in ours.iter().zip(&theirs).enumerate() {
                if (*w, *h) != (b.width, b.height) {
                    failures.push(format!("{name} channel {c}, {arithmetic}: size differs"));
                    continue;
                }
                if let Some(&(.., file)) = REGIONS.iter().find(|r| (r.0, r.1) == (name.as_str(), c))
                {
                    let reference = read_pgx(&dir.join("../../baseline/conformance").join(file));
                    assert_eq!(reference.len(), a.len(), "{file}");
                    let mse = |s: &mut dyn Iterator<Item = i64>| {
                        s.zip(&reference)
                            .map(|(x, &y)| ((x - y) as f64).powi(2))
                            .sum::<f64>()
                            / reference.len() as f64
                    };
                    let (ours, openjpeg) = (
                        mse(&mut a.iter().copied()),
                        mse(&mut b.samples.iter().map(|&s| i64::from(s))),
                    );
                    if ours > openjpeg {
                        failures.push(format!(
                            "{name} channel {c}, {arithmetic}: MSE {ours:.1} against {file}, OpenJPEG's {openjpeg:.1}"
                        ));
                    }
                    continue;
                }
                let max = a
                    .iter()
                    .zip(&b.samples)
                    .map(|(&x, &y)| (x - i64::from(y)).abs())
                    .max()
                    .unwrap_or(0);
                if max > allowed {
                    failures.push(format!(
                        "{name} channel {c}, {arithmetic}: differs by {max}"
                    ));
                }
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

/// The samples of a PGX image (T.803's reference format), row after row:
/// a header `PG ML|LM [+|-]depth width height`, then each sample in 1, 2
/// or 4 bytes as the depth needs.
fn read_pgx(path: &Path) -> Vec<i64> {
    let file = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let end = file.iter().position(|&b| b == b'\n').expect("a PGX header");
    let header = std::str::from_utf8(&file[..end]).expect("a PGX header");
    let fields: Vec<&str> = header.split_whitespace().collect();
    assert_eq!(fields.first(), Some(&"PG"), "{}", path.display());
    let big_endian = fields[1] == "ML";
    // The sign may stand alone or be joined to the depth.
    let rest = fields[2..].join(" ");
    let signed = rest.starts_with('-');
    let numbers: Vec<u32> = rest
        .trim_start_matches(['+', '-'])
        .split_whitespace()
        .map(|f| f.parse().expect("a PGX number"))
        .collect();
    let (depth, width, height) = (numbers[0], numbers[1], numbers[2]);
    let bytes = match depth {
        0..=8 => 1,
        9..=16 => 2,
        _ => 4,
    };
    file[end + 1..]
        .chunks_exact(bytes)
        .take(width as usize * height as usize)
        .map(|c| {
            let v = if big_endian {
                c.iter().fold(0u64, |v, &b| v << 8 | u64::from(b))
            } else {
                c.iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
            };
            let bits = 8 * bytes as u32;
            if signed && v >> (bits - 1) & 1 == 1 {
                v as i64 - (1i64 << bits)
            } else {
                v as i64
            }
        })
        .collect()
}
