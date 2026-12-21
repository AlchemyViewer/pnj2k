//! The ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams, decoded and
//! compared with their reference images within ITU-T T.803's per-file
//! peak error and mean squared error limits.
//!
//! The streams and references are fetched by `cargo xtask conformance`;
//! `PNJ2K_CONFORMANCE` names the directory. Clause and table numbers, and
//! the limits, are those of T.803 (02/2024), but for `p0_05` and `p1_03`
//! at class 1, held to the smaller mean squared error of T.803 (06/2021),
//! under which the tests were first written: 02/2024 allows those two
//! more, so that a 16-bit fixed-point inverse transform should pass.
//! Class 1 (Tables C.6 and C.7) compares every listed component at full
//! resolution, or nearly; class 0 (Tables C.1 and C.4) compares component
//! 0 at reduced resolution, converted as its Annex B.2.3 has a decoder's
//! output converted.
//!
//! T.803 (02/2024) adds classes 1HF and 1HFh (C.2.5): a Part 1 and an
//! HTJ2K codestream of 12 bits, held to Table C.8's limits. They are in
//! the HTJ2K repository below, which `PNJ2K_HTJ2K_CONFORMANCE` names.
//!
//! Class 1 is held in floating point and in the 16-bit fixed point a
//! decode runs the 9/7 of components of up to 8 bits in by default.
//!
//! The HTJ2K codestreams T.803 derives from them (its BSETs, C.2.1.1 and
//! C.2.2.1) are held to the same references and limits, each with what
//! Tables C.1bis and C.4bis add for the passes its transcoding dropped.
//! They are the JPEG committee's, at <https://gitlab.com/wg1/htj2k-codestreams>;
//! `PNJ2K_HTJ2K_CONFORMANCE` names a clone of it.

use std::fs;
use std::path::{Path, PathBuf};

use pnj2k::{
    Codestream, DecodeRequest, Decoder, Error, Mode,
    decode::{Plane, Samples},
};

/// A stream, the levels its class 1 reference discards, and each compared
/// component's peak and mean squared error limits.
struct Case {
    name: &'static str,
    reduce: u8,
    limits: &'static [(i64, f64)],
}

const CASES: [Case; 23] = [
    Case {
        name: "p0_01",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_02",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_03",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_04",
        reduce: 0,
        limits: &[(5, 0.776), (4, 0.626), (6, 1.070)],
    },
    Case {
        name: "p0_05",
        reduce: 0,
        limits: &[(2, 0.302), (2, 0.307), (2, 0.269), (0, 0.0)],
    },
    Case {
        name: "p0_06",
        reduce: 0,
        limits: &[(635, 11287.0), (403, 6124.0), (378, 3968.0), (0, 0.0)],
    },
    Case {
        name: "p0_07",
        reduce: 0,
        limits: &[(0, 0.0), (0, 0.0), (0, 0.0)],
    },
    Case {
        name: "p0_08",
        reduce: 1,
        limits: &[(0, 0.0), (0, 0.0), (0, 0.0)],
    },
    Case {
        name: "p0_09",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_10",
        reduce: 0,
        limits: &[(0, 0.0), (0, 0.0), (0, 0.0)],
    },
    Case {
        name: "p0_11",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_12",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_13",
        reduce: 0,
        limits: &[(0, 0.0), (0, 0.0), (0, 0.0), (0, 0.0)],
    },
    Case {
        name: "p0_14",
        reduce: 0,
        limits: &[(0, 0.0), (0, 0.0), (0, 0.0)],
    },
    Case {
        name: "p0_15",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p0_16",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p1_01",
        reduce: 0,
        limits: &[(0, 0.0)],
    },
    Case {
        name: "p1_02",
        reduce: 0,
        limits: &[(5, 0.765), (4, 0.616), (6, 1.051)],
    },
    Case {
        name: "p1_03",
        reduce: 0,
        limits: &[(2, 0.3), (2, 0.210), (1, 0.200), (0, 0.0)],
    },
    Case {
        name: "p1_04",
        reduce: 0,
        limits: &[(624, 3080.0)],
    },
    Case {
        name: "p1_05",
        reduce: 0,
        limits: &[(40, 8.458), (40, 9.716), (40, 10.154)],
    },
    Case {
        name: "p1_06",
        reduce: 0,
        limits: &[(2, 0.6), (2, 0.6), (2, 0.6)],
    },
    Case {
        name: "p1_07",
        reduce: 0,
        limits: &[(0, 0.0), (0, 0.0)],
    },
];

/// A stream, the levels its class 0 reference discards, the reference,
/// and its peak and mean squared error limits. A stream with two
/// references is listed once for each.
struct Class0Case {
    name: &'static str,
    reduce: u8,
    reference: &'static str,
    limit: (i64, f64),
}

const CLASS_0_CASES: [Class0Case; 26] = [
    Class0Case {
        name: "p0_01",
        reduce: 0,
        reference: "c0p0_01",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_02",
        reduce: 0,
        reference: "c0p0_02",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_03",
        reduce: 0,
        reference: "c0p0_03r0",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_03",
        reduce: 1,
        reference: "c0p0_03r1",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_04",
        reduce: 3,
        reference: "c0p0_04",
        limit: (33, 55.8),
    },
    Class0Case {
        name: "p0_05",
        reduce: 3,
        reference: "c0p0_05",
        limit: (54, 68.0),
    },
    Class0Case {
        name: "p0_06",
        reduce: 3,
        reference: "c0p0_06",
        limit: (109, 743.0),
    },
    Class0Case {
        name: "p0_07",
        reduce: 0,
        reference: "c0p0_07",
        limit: (10, 0.34),
    },
    Class0Case {
        name: "p0_08",
        reduce: 5,
        reference: "c0p0_08",
        limit: (7, 6.72),
    },
    Class0Case {
        name: "p0_09",
        reduce: 2,
        reference: "c0p0_09",
        limit: (4, 1.47),
    },
    Class0Case {
        name: "p0_10",
        reduce: 0,
        reference: "c0p0_10",
        limit: (10, 2.84),
    },
    Class0Case {
        name: "p0_11",
        reduce: 0,
        reference: "c0p0_11",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_12",
        reduce: 0,
        reference: "c0p0_12",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_13",
        reduce: 0,
        reference: "c0p0_13",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_14",
        reduce: 2,
        reference: "c0p0_14",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_15",
        reduce: 0,
        reference: "c0p0_15r0",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_15",
        reduce: 1,
        reference: "c0p0_15r1",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p0_16",
        reduce: 0,
        reference: "c0p0_16",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p1_01",
        reduce: 0,
        reference: "c0p1_01",
        limit: (0, 0.0),
    },
    Class0Case {
        name: "p1_02",
        reduce: 3,
        reference: "c0p1_02",
        limit: (35, 74.0),
    },
    Class0Case {
        name: "p1_03",
        reduce: 3,
        reference: "c0p1_03",
        limit: (28, 18.8),
    },
    Class0Case {
        name: "p1_04",
        reduce: 0,
        reference: "c0p1_04r0",
        limit: (2, 0.550),
    },
    Class0Case {
        name: "p1_04",
        reduce: 3,
        reference: "c0p1_04r3",
        limit: (128, 2042.0),
    },
    Class0Case {
        name: "p1_05",
        reduce: 4,
        reference: "c0p1_05",
        limit: (128, 16384.0),
    },
    Class0Case {
        name: "p1_06",
        reduce: 1,
        reference: "c0p1_06",
        limit: (128, 16384.0),
    },
    Class0Case {
        name: "p1_07",
        reduce: 0,
        reference: "c0p1_07",
        limit: (0, 0.0),
    },
];

fn data_dir() -> PathBuf {
    std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into")
}

/// A PGX image: a header line `PG ML|LM +|- depth width height`, then the
/// samples, one to four bytes each.
struct Pgx {
    width: u32,
    height: u32,
    depth: u32,
    samples: Vec<i64>,
}

fn read_pgx(path: &Path) -> Pgx {
    let file = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let end = file
        .iter()
        .position(|&b| b == b'\n')
        .expect("a PGX header line");
    let header = std::str::from_utf8(&file[..end]).expect("an ASCII PGX header");
    let mut fields = header.split_ascii_whitespace();
    assert_eq!(fields.next(), Some("PG"), "{}", path.display());
    let big_endian = match fields.next() {
        Some("ML") => true,
        Some("LM") => false,
        other => panic!("{}: byte order {other:?}", path.display()),
    };
    // The sign may stand alone or be joined to the depth.
    let mut rest: Vec<String> = fields.map(str::to_owned).collect();
    let signed = match rest[0].as_str() {
        "+" => {
            rest.remove(0);
            false
        }
        "-" => {
            rest.remove(0);
            true
        }
        s if s.starts_with('-') => {
            rest[0].remove(0);
            true
        }
        s if s.starts_with('+') => {
            rest[0].remove(0);
            false
        }
        _ => false,
    };
    let depth: u32 = rest[0].parse().expect("a PGX depth");
    let width: u32 = rest[1].parse().expect("a PGX width");
    let height: u32 = rest[2].parse().expect("a PGX height");
    let bytes = match depth {
        0..=8 => 1,
        9..=16 => 2,
        _ => 4,
    };
    let body = &file[end + 1..];
    let count = width as usize * height as usize;
    assert!(body.len() >= count * bytes, "{}: short", path.display());
    let samples = body
        .chunks_exact(bytes)
        .take(count)
        .map(|c| {
            let mut v: u64 = 0;
            if big_endian {
                for &b in c {
                    v = v << 8 | u64::from(b);
                }
            } else {
                for &b in c.iter().rev() {
                    v = v << 8 | u64::from(b);
                }
            }
            let bits = 8 * bytes as u32;
            if signed && v >> (bits - 1) & 1 == 1 {
                v as i64 - (1i64 << bits)
            } else {
                v as i64
            }
        })
        .collect();
    Pgx {
        width,
        height,
        depth,
        samples,
    }
}

/// The largest difference and the mean squared error between a plane and
/// a reference image of the same size.
fn compare(plane: &Plane, reference: &Pgx) -> Result<(i64, f64), String> {
    if (plane.width(), plane.height()) != (reference.width, reference.height) {
        return Err(format!(
            "size {}x{}, reference {}x{}",
            plane.width(),
            plane.height(),
            reference.width,
            reference.height
        ));
    }
    let mut peak = 0;
    let mut sum = 0.0;
    for y in 0..plane.height() {
        for x in 0..plane.width() {
            let a = plane.get(x, y);
            let b = reference.samples[(y * plane.width() + x) as usize];
            let d = (a - b).abs();
            peak = peak.max(d);
            sum += (d as f64) * (d as f64);
        }
    }
    Ok((peak, sum / f64::from(plane.width() * plane.height())))
}

fn run(mode: Mode, fixed: bool) -> Vec<String> {
    let dir = data_dir();
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    for case in &CASES {
        let path = dir
            .join("input/conformance")
            .join(format!("{}.j2k", case.name));
        let data = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let planes = Codestream::parse(&data, mode).and_then(|cs| {
            let req = DecodeRequest::new()
                .fixed_point(fixed)
                .reduce(case.reduce)
                .components(0..case.limits.len() as u16);
            decoder.decode_planes(&cs, &data, &req)
        });
        let planes = match planes {
            Ok(p) => p,
            Err(e) => {
                failures.push(format!("{}: {e}", case.name));
                continue;
            }
        };
        for (c, &(peak_limit, mse_limit)) in case.limits.iter().enumerate() {
            let reference = read_pgx(
                &dir.join("baseline/conformance")
                    .join(format!("c1{}_{c}.pgx", case.name)),
            );
            match compare(&planes.planes()[c], &reference) {
                Ok((peak, mse)) if peak <= peak_limit && mse <= mse_limit => {}
                Ok((peak, mse)) => failures.push(format!(
                    "{} component {c}: peak {peak} (limit {peak_limit}), MSE {mse:.4} (limit {mse_limit})",
                    case.name
                )),
                Err(e) => failures.push(format!("{} component {c}: {e}", case.name)),
            }
        }
    }
    failures
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn profile_0_and_1_streams_decode_within_t803_limits() {
    let failures = run(Mode::Lenient, false);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn profile_0_and_1_streams_decode_in_strict_mode() {
    let failures = run(Mode::Strict, false);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A decode left to its default, the 9/7 of components of up to 8 bits in
/// 16-bit fixed point, meets the class 1 limits too, with `p0_05` and
/// `p1_03` held to T.803 (06/2021)'s as above: those of the Part 1 streams
/// and of the HTJ2K streams transcoded from them.
///
/// `p0_05` and `p1_03` are quantised finely enough that their limits are
/// near what any decoder's rounding costs. Floating point is at a mean
/// squared error of 0.229 in `p0_05`'s component 2 and of 0.194 and 0.180
/// in `p1_03`'s components 1 and 2, against limits of 0.269, 0.210 and
/// 0.200; fixed point is at 0.229, 0.199 and 0.187, and at a peak of 1
/// where the last allows no more.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE and PNJ2K_HTJ2K_CONFORMANCE"]
fn the_default_fixed_point_decodes_within_t803_limits() {
    for mode in [Mode::Lenient, Mode::Strict] {
        let failures = run(mode, true);
        assert!(failures.is_empty(), "{mode:?}:\n{}", failures.join("\n"));
        let failures = run_ht(mode, true);
        assert!(failures.is_empty(), "{mode:?}:\n{}", failures.join("\n"));
    }
}

/// Converts component 0 at `reduce` to T.803 B.2.3 class 0 output.
/// Undoes the inverse colour transform on the first three components
/// with forward RCT or ICT, as B.2.3.1.2 specifies. Then rounds, clips to
/// the component's depth and shifts to at most 8 bits, following
/// B.2.3.1.3 to B.2.3.1.5. Returns width, height and samples.
fn class_0_component(
    decoder: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    reduce: u8,
) -> Result<(u32, u32, Vec<i64>), pnj2k::Error> {
    let info = cs.info();
    let comps = cs.components();
    let first = comps[0];
    let joined = info.colour_transform
        && comps.len() >= 3
        && comps[1..3]
            .iter()
            .all(|c| (c.dx, c.dy, c.precision) == (first.dx, first.dy, first.precision));
    let req = DecodeRequest::new()
        .fixed_point(false)
        .reduce(reduce)
        .components(if joined { 0..3 } else { 0..1 })
        .float_planes(true);
    let planes = decoder.decode_planes(cs, data, &req)?;
    let planes = planes.planes();
    let sample = |c: usize, i: usize| match planes[c].samples() {
        Samples::F32(v) => f64::from(v[i]),
        Samples::F64(v) => v[i],
        Samples::I32(v) => f64::from(v[i]),
        Samples::I64(v) => v[i] as f64,
        _ => unreachable!("a sample type this test does not know"),
    };
    let depth = u32::from(first.precision);
    let (low, high) = if first.signed {
        (-(1i64 << (depth - 1)), (1i64 << (depth - 1)) - 1)
    } else {
        (0, (1i64 << depth) - 1)
    };
    let shift = depth.saturating_sub(8);
    let (width, height) = (planes[0].width(), planes[0].height());
    let samples = (0..width as usize * height as usize)
        .map(|i| {
            let v = if !joined {
                sample(0, i)
            } else if info.reversible {
                // G-3: Y = floor((R + 2G + B) / 4), on integers.
                let (r, g, b) = (sample(0, i), sample(1, i), sample(2, i));
                ((r.round() + 2.0 * g.round() + b.round()) / 4.0).floor()
            } else {
                // G-9.
                0.299 * sample(0, i) + 0.587 * sample(1, i) + 0.114 * sample(2, i)
            };
            (v.round() as i64).clamp(low, high) >> shift
        })
        .collect();
    Ok((width, height, samples))
}

/// The largest difference and the mean squared error between a reference
/// image and the same area at the top left of a decoded component, which
/// class 0 crops to its reference (B.2.3.1.7).
fn compare_cropped(
    width: u32,
    height: u32,
    samples: &[i64],
    reference: &Pgx,
) -> Result<(i64, f64), String> {
    if width < reference.width || height < reference.height {
        return Err(format!(
            "size {width}x{height}, reference {}x{}",
            reference.width, reference.height
        ));
    }
    let mut peak = 0;
    let mut sum = 0.0;
    for y in 0..reference.height {
        for x in 0..reference.width {
            let a = samples[(y * width + x) as usize];
            let b = reference.samples[(y * reference.width + x) as usize];
            let d = (a - b).abs();
            peak = peak.max(d);
            sum += (d as f64) * (d as f64);
        }
    }
    Ok((peak, sum / f64::from(reference.width * reference.height)))
}

fn run_class_0(mode: Mode) -> Vec<String> {
    let dir = data_dir();
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    for case in &CLASS_0_CASES {
        let path = dir
            .join("input/conformance")
            .join(format!("{}.j2k", case.name));
        let data = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let component = Codestream::parse(&data, mode)
            .and_then(|cs| class_0_component(&mut decoder, &cs, &data, case.reduce));
        let (width, height, samples) = match component {
            Ok(c) => c,
            Err(e) => {
                failures.push(format!("{}: {e}", case.reference));
                continue;
            }
        };
        let reference = read_pgx(
            &dir.join("baseline/conformance")
                .join(format!("{}.pgx", case.reference)),
        );
        let (peak_limit, mse_limit) = case.limit;
        match compare_cropped(width, height, &samples, &reference) {
            Ok((peak, mse)) if peak <= peak_limit && mse <= mse_limit => {}
            Ok((peak, mse)) => failures.push(format!(
                "{}: peak {peak} (limit {peak_limit}), MSE {mse:.4} (limit {mse_limit})",
                case.reference
            )),
            Err(e) => failures.push(format!("{}: {e}", case.reference)),
        }
    }
    failures
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn class_0_references_match_at_reduced_resolution() {
    let failures = run_class_0(Mode::Lenient);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn class_0_references_match_in_strict_mode() {
    let failures = run_class_0(Mode::Strict);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every codestream and JP2 file in the conformance directory, at every
/// discard and for several component ranges and formats: where a decode
/// gives pixels, `decoded_shape` gives their format and size, and where
/// `decoded_shape` refuses the request, so does the decode.
/// An HTJ2K test codestream of T.803's BSETs: the Part 1 stream it was
/// transcoded from, the MAGB value its name ends in, the depth Table
/// C.1bis or C.4bis gives its errors at, and the peak and mean squared
/// error the table allows each component beyond the Part 1 stream's own;
/// none for a component it does not list. One of `mixed` code-blocks holds
/// Part 1's among its HT ones in a tile-component (derived sets DS0-HM and
/// DS1-HM), where the others are of HT code-blocks alone (DS0-HT, DS1-HT).
struct HtCase {
    base: &'static str,
    magb: u8,
    depth: u32,
    extra: &'static [(i64, f64)],
    mixed: bool,
}

const HT_CASES: [HtCase; 40] = [
    ht("p0_01", 11, 8, &[]),
    ht("p0_02", 11, 8, &[(1, 0.001)]),
    ht("p0_02", 12, 8, &[]),
    ht("p0_03", 11, 4, &[(17, 0.15)]),
    ht("p0_03", 14, 4, &[]),
    ht("p0_04", 11, 8, &[(2, 0.1), (2, 0.1), (2, 0.1)]),
    ht("p0_04", 12, 8, &[]),
    ht(
        "p0_05",
        11,
        8,
        &[(0, 0.0), (1, 0.001), (1, 0.001), (2, 0.001)],
    ),
    ht("p0_05", 12, 8, &[]),
    ht(
        "p0_06",
        11,
        12,
        &[(2500, 75000.0), (0, 0.0), (0, 0.0), (200, 2000.0)],
    ),
    ht("p0_06", 15, 12, &[(0, 0.0), (0, 0.0), (0, 0.0), (12, 10.0)]),
    ht("p0_06", 18, 12, &[]),
    hm(
        "p0_06",
        11,
        12,
        &[(0, 0.0), (0, 0.0), (0, 0.0), (200, 2000.0)],
    ),
    hm("p0_06", 18, 12, &[]),
    ht("p0_07", 11, 12, &[(40, 25.0), (40, 25.0), (50, 25.0)]),
    ht("p0_07", 15, 12, &[(2, 0.075), (2, 0.05), (2, 0.075)]),
    ht("p0_07", 16, 12, &[]),
    ht("p0_08", 11, 12, &[(40, 45.0), (40, 30.0), (40, 45.0)]),
    ht("p0_08", 15, 12, &[(0, 0.0), (1, 0.001), (0, 0.0)]),
    ht("p0_08", 16, 12, &[]),
    ht("p0_09", 11, 8, &[]),
    ht("p0_10", 11, 8, &[]),
    ht("p0_11", 10, 8, &[]),
    ht("p0_12", 11, 8, &[]),
    ht("p0_13", 11, 8, &[]),
    ht("p0_14", 11, 8, &[]),
    ht("p0_15", 11, 4, &[(17, 0.15)]),
    ht("p0_15", 14, 4, &[]),
    hm("p0_15", 8, 4, &[]),
    ht("p0_16", 11, 8, &[]),
    ht("p1_01", 11, 8, &[(1, 0.001)]),
    ht("p1_01", 12, 8, &[]),
    ht("p1_02", 11, 8, &[(2, 0.1), (2, 0.1), (2, 0.1)]),
    ht("p1_02", 12, 8, &[]),
    ht(
        "p1_03",
        11,
        8,
        &[(0, 0.0), (1, 0.03), (2, 0.05), (2, 0.001)],
    ),
    ht("p1_03", 12, 8, &[]),
    ht("p1_04", 9, 8, &[]),
    ht("p1_05", 11, 8, &[]),
    ht("p1_06", 11, 8, &[]),
    ht("p1_07", 11, 8, &[]),
];

const fn ht(base: &'static str, magb: u8, depth: u32, extra: &'static [(i64, f64)]) -> HtCase {
    HtCase {
        base,
        magb,
        depth,
        extra,
        mixed: false,
    }
}

const fn hm(base: &'static str, magb: u8, depth: u32, extra: &'static [(i64, f64)]) -> HtCase {
    HtCase {
        base,
        magb,
        depth,
        extra,
        mixed: true,
    }
}

fn htj2k_dir() -> PathBuf {
    std::env::var_os("PNJ2K_HTJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect(
            "set PNJ2K_HTJ2K_CONFORMANCE to a clone of https://gitlab.com/wg1/htj2k-codestreams",
        )
}

impl HtCase {
    /// The profile whose streams the case's was transcoded from: 0 or 1.
    fn profile(&self) -> &'static str {
        &self.base[1..2]
    }

    fn name(&self) -> String {
        let (profile, number) = (self.profile(), &self.base[3..]);
        let kind = if self.mixed { "hm" } else { "ht" };
        format!("ds{profile}_{kind}_{number}_b{}", self.magb)
    }

    fn read(&self) -> Vec<u8> {
        let path = htj2k_dir()
            .join(format!("htj2k_bsets_profile{}", self.profile()))
            .join(format!("{}_bset", self.base))
            .join(format!("{}.j2k", self.name()));
        fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// Component `c`'s limits: `limit`, a Part 1 limit on errors against a
    /// reference of `depth` bits, with what the case's table adds, its
    /// peak error scaled by two to the difference in depth and rounded up
    /// and its mean squared error by four to it (the NOTEs of Tables
    /// C.1bis and C.4bis).
    fn limit(&self, c: usize, limit: (i64, f64), depth: u32) -> (i64, f64) {
        let (peak, mse) = self.extra.get(c).copied().unwrap_or((0, 0.0));
        let scale = 2f64.powi(depth as i32 - self.depth as i32);
        (
            limit.0 + (peak as f64 * scale).ceil() as i64,
            limit.1 + mse * scale * scale,
        )
    }
}

/// Every HT test codestream at class 1h: each component the Part 1 stream
/// it derives from is compared in, against that stream's reference.
fn run_ht(mode: Mode, fixed: bool) -> Vec<String> {
    let dir = htj2k_dir();
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    for ht in &HT_CASES {
        let case = CASES
            .iter()
            .find(|c| c.name == ht.base)
            .expect("a Part 1 case");
        let name = ht.name();
        let data = ht.read();
        let planes = Codestream::parse(&data, mode).and_then(|cs| {
            let req = DecodeRequest::new()
                .fixed_point(fixed)
                .reduce(case.reduce)
                .components(0..case.limits.len() as u16);
            decoder.decode_planes(&cs, &data, &req)
        });
        let planes = match planes {
            Ok(p) => p,
            Err(e) => {
                failures.push(format!("{name}: {e}"));
                continue;
            }
        };
        for (c, &limit) in case.limits.iter().enumerate() {
            let reference = read_pgx(
                &dir.join(format!("reference_class1_profile{}", ht.profile()))
                    .join(format!("c1{}-{c}.pgx", ht.base)),
            );
            let (peak_limit, mse_limit) = ht.limit(c, limit, reference.depth);
            match compare(&planes.planes()[c], &reference) {
                Ok((peak, mse)) if peak <= peak_limit && mse <= mse_limit => {}
                Ok((peak, mse)) => failures.push(format!(
                    "{name} component {c}: peak {peak} (limit {peak_limit}), MSE {mse:.4} (limit {mse_limit})"
                )),
                Err(e) => failures.push(format!("{name} component {c}: {e}")),
            }
        }
    }
    failures
}

/// The HT test codestreams at class 0h: component 0 at the reductions the
/// Part 1 stream each derives from is compared at.
///
/// A decoder is tested on the stream of each BSET with the largest MAGB
/// within what it takes (T.803 B.2), and pnj2k's 62 bit-planes take
/// every one, so these are the last of each BSET, of HT code-blocks alone
/// and of both kinds. A stream of a smaller
/// MAGB has dropped passes, and its table's allowance for them is the
/// error over the whole image: `ds0_ht_03_b11` and `ds0_ht_15_b11` drop
/// theirs from a region of interest that the class 0 reference is cropped
/// to, where the same error is four times the mean. [`run_ht`] holds
/// every stream to its allowance over whole components.
fn run_ht_class_0(mode: Mode) -> Vec<String> {
    let dir = htj2k_dir();
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    for ht in &HT_CASES {
        if HT_CASES
            .iter()
            .any(|other| other.base == ht.base && other.mixed == ht.mixed && other.magb > ht.magb)
        {
            continue;
        }
        let data = ht.read();
        for case in CLASS_0_CASES.iter().filter(|c| c.name == ht.base) {
            let name = format!("{} against {}", ht.name(), case.reference);
            let component = Codestream::parse(&data, mode)
                .and_then(|cs| class_0_component(&mut decoder, &cs, &data, case.reduce));
            let (width, height, samples) = match component {
                Ok(c) => c,
                Err(e) => {
                    failures.push(format!("{name}: {e}"));
                    continue;
                }
            };
            let reference = read_pgx(
                &dir.join(format!("reference_class0_profile{}", ht.profile()))
                    .join(format!("{}.pgx", case.reference)),
            );
            let (peak_limit, mse_limit) = ht.limit(0, case.limit, reference.depth);
            match compare_cropped(width, height, &samples, &reference) {
                Ok((peak, mse)) if peak <= peak_limit && mse <= mse_limit => {}
                Ok((peak, mse)) => failures.push(format!(
                    "{name}: peak {peak} (limit {peak_limit}), MSE {mse:.4} (limit {mse_limit})"
                )),
                Err(e) => failures.push(format!("{name}: {e}")),
            }
        }
    }
    failures
}

#[test]
#[ignore = "needs the HTJ2K conformance data: set PNJ2K_HTJ2K_CONFORMANCE"]
fn htj2k_streams_decode_within_t803_limits() {
    for mode in [Mode::Lenient, Mode::Strict] {
        let failures = run_ht(mode, false);
        assert!(failures.is_empty(), "{mode:?}:\n{}", failures.join("\n"));
    }
}

#[test]
#[ignore = "needs the HTJ2K conformance data: set PNJ2K_HTJ2K_CONFORMANCE"]
fn htj2k_class_0_references_match_at_reduced_resolution() {
    for mode in [Mode::Lenient, Mode::Strict] {
        let failures = run_ht_class_0(mode);
        assert!(failures.is_empty(), "{mode:?}:\n{}", failures.join("\n"));
    }
}

/// The HT test codestreams whose transcoding dropped no pass, those
/// Tables C.1bis and C.4bis allow no error beyond the Part 1 stream's,
/// decode to the very samples the Part 1 stream decodes to in floating
/// point: every component, the mixed ones among them. By default the two
/// lie within a code value of each other: the decoder judges from each
/// stream's code-blocks whether its data is fine enough for floating
/// point, and an HT code-block's bytes are not a Part 1 one's, so that a
/// tile whose data lies near the line may take floating point in one and
/// fixed point in the other (`p1_05`'s and `ds1_ht_05_b11`'s do).
///
/// The limits of [`run_ht`] would let such a stream differ from its Part 1
/// stream by as much as that stream may differ from its reference. The
/// coefficients are the same, so nothing past the code-blocks' decoding
/// differs, and neither do the samples.
fn run_ht_identity(mode: Mode) -> (usize, Vec<String>) {
    let dir = data_dir();
    let mut failures = Vec::new();
    let mut decoder = Decoder::new();
    let mut compared = 0;
    for ht in HT_CASES.iter().filter(|ht| ht.extra.is_empty()) {
        let case = CASES
            .iter()
            .find(|c| c.name == ht.base)
            .expect("a Part 1 case");
        let name = ht.name();
        let path = dir
            .join("input/conformance")
            .join(format!("{}.j2k", ht.base));
        let part1 = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let transcoded = ht.read();
        for fixed in [true, false] {
            let req = DecodeRequest::new().fixed_point(fixed).reduce(case.reduce);
            let mut decode = |data: &[u8]| {
                Codestream::parse(data, mode).and_then(|cs| decoder.decode_planes(&cs, data, &req))
            };
            match (decode(&part1), decode(&transcoded)) {
                (Ok(a), Ok(b)) => {
                    let apart = a
                        .planes()
                        .iter()
                        .zip(b.planes())
                        .filter_map(|(a, b)| Some((a.as_i32()?, b.as_i32()?)))
                        .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)))
                        .max();
                    let shapes = |p: &pnj2k::decode::Planes| {
                        p.planes()
                            .iter()
                            .map(|p| (p.width(), p.height()))
                            .collect::<Vec<_>>()
                    };
                    let close = fixed && shapes(&a) == shapes(&b) && apart <= Some(1);
                    if a.planes() != b.planes() && !close {
                        failures.push(format!("{name}, fixed point {fixed}: {apart:?} apart"));
                    }
                }
                (a, b) => failures.push(format!(
                    "{name}, fixed point {fixed}: {:?}, {:?}",
                    a.err(),
                    b.err()
                )),
            }
        }
        compared += 1;
    }
    (compared, failures)
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE and PNJ2K_HTJ2K_CONFORMANCE"]
fn htj2k_streams_that_dropped_nothing_decode_as_their_part_1_streams() {
    for mode in [Mode::Lenient, Mode::Strict] {
        let (compared, failures) = run_ht_identity(mode);
        assert_eq!(compared, 25, "{mode:?}");
        assert!(failures.is_empty(), "{mode:?}:\n{}", failures.join("\n"));
    }
}

/// What a codestream's CAP marker segment declares of Part 15 (T.814 A.3):
/// Ccap15, where Pcap flags the part.
fn ccap15(data: &[u8]) -> Option<u16> {
    let mut pos = 2;
    while pos + 4 <= data.len() {
        let marker = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let len = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        let body = &data[pos + 4..pos + 2 + len];
        match marker {
            0xFF50 => {
                let pcap = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                // A Ccap for each part Pcap flags, from its most
                // significant bit, Part 1's: Part 15's is the fifteenth.
                let flag = 1u32 << (32 - 15);
                let before = (pcap & !(2 * flag - 1)).count_ones() as usize;
                let at = 4 + 2 * before;
                return (pcap & flag != 0).then(|| u16::from_be_bytes([body[at], body[at + 1]]));
            }
            0xFF90 => break,
            _ => {}
        }
        pos += 2 + len;
    }
    None
}

/// The magnitude bound B that Ccap15's bits 0 to 4, p, give (T.814 A.3.7).
fn magnitude_bound(ccap: u16) -> u32 {
    match u32::from(ccap & 0x1F) {
        0 => 8,
        p @ 1..20 => p + 8,
        p @ 20..31 => 4 * (p - 19) + 27,
        _ => 74,
    }
}

/// How far the HT test codestreams reach, by what their CAP marker
/// segments declare (T.814 A.3, clause 8): the suite is T.803's evidence
/// for no more than this.
///
/// - None may hold more than one HT set in a code-block (MULTIHT, bit 13).
///   A decoder takes one set of a code-block and reads past the others;
///   that reading is tested on what this crate's encoder writes
///   (`HtSets::Multiple`, `src/encoder/tests/ht.rs`) and nowhere else.
/// - None is of the HTDECLARED set alone (bits 14 and 15): 37 hold HT
///   code-blocks only and 3 may hold both kinds in a tile-component. A
///   codestream whose tile-components are each of one kind, some of HT
///   code-blocks and some of T.800's, is in none of them.
/// - The magnitude bound B they declare (bits 0 to 4), the MAGB each is
///   named for, is at most 18 bits, of the 74 the field can say and the 62
///   a code-block decodes here.
///
/// Region-of-interest marker segments, tile-components that differ in
/// their coding and irreversible transforms are all among them.
#[test]
#[ignore = "needs the HTJ2K conformance data: set PNJ2K_HTJ2K_CONFORMANCE"]
fn htj2k_streams_declare_how_far_they_reach() {
    let (mut only, mut declared, mut mixed) = (0, 0, 0);
    let (mut multi, mut rgn, mut heterogeneous, mut irreversible) = (0, 0, 0, 0);
    let mut bound = 0;
    for ht in &HT_CASES {
        let data = ht.read();
        let ccap = ccap15(&data).unwrap_or_else(|| panic!("{}: no Ccap15", ht.name()));
        match ccap >> 14 {
            0 => only += 1,
            2 => declared += 1,
            3 => mixed += 1,
            _ => panic!("{}: Ccap15 {ccap:#06x}", ht.name()),
        }
        assert_eq!(ccap >> 14 == 3, ht.mixed, "{}", ht.name());
        multi += usize::from(ccap >> 13 & 1);
        rgn += usize::from(ccap >> 12 & 1);
        heterogeneous += usize::from(ccap >> 11 & 1);
        irreversible += usize::from(ccap >> 5 & 1);
        let b = magnitude_bound(ccap);
        assert_eq!(b, u32::from(ht.magb), "{}", ht.name());
        bound = bound.max(b);
    }
    assert_eq!((only, declared, mixed), (37, 0, 3));
    assert_eq!(multi, 0);
    assert_eq!(bound, 18);
    println!(
        "RGN {rgn}, HETEROGENEOUS {heterogeneous}, HTIRV {irreversible} of {}",
        HT_CASES.len()
    );
    assert!(rgn > 0 && heterogeneous > 0 && irreversible > 0);
}

/// The BSETs hold no stream but those of [`HT_CASES`], and those of mixed
/// code-blocks do hold both kinds: a tile-component whose code-block
/// style sets bits 6 and 7 (T.814 Table A.4).
#[test]
#[ignore = "needs the HTJ2K conformance data: set PNJ2K_HTJ2K_CONFORMANCE"]
fn htj2k_streams_are_all_listed() {
    let dir = htj2k_dir();
    let mut found = 0;
    for profile in ["0", "1"] {
        let sets = dir.join(format!("htj2k_bsets_profile{profile}"));
        for set in fs::read_dir(&sets).unwrap_or_else(|e| panic!("{}: {e}", sets.display())) {
            let set = set.unwrap().path();
            if !set.is_dir() {
                continue;
            }
            for file in fs::read_dir(&set).unwrap() {
                let name = file.unwrap().file_name();
                found += usize::from(name.to_string_lossy().ends_with(".j2k"));
            }
        }
    }
    assert_eq!(found, HT_CASES.len());
    for ht in &HT_CASES {
        let data = ht.read();
        let styles = main_header_block_styles(&data);
        assert!(styles.iter().all(|s| s & 0x40 != 0), "{}", ht.name());
        let mixed = styles.iter().any(|s| s & 0x80 != 0);
        assert_eq!(mixed, ht.mixed, "{}", ht.name());
    }
}

/// The code-block styles of a codestream's main header: its COD marker
/// segment's and those of its COC marker segments (T.800 A.6.1, A.6.2).
fn main_header_block_styles(data: &[u8]) -> Vec<u8> {
    let mut styles = Vec::new();
    let mut components = 0;
    let mut pos = 2;
    while pos + 4 <= data.len() {
        let marker = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let len = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        let body = &data[pos + 4..pos + 2 + len];
        match marker {
            0xFF51 => components = u16::from_be_bytes([body[34], body[35]]),
            0xFF52 => styles.push(body[8]),
            0xFF53 => styles.push(body[if components < 257 { 5 } else { 6 }]),
            0xFF90 => break,
            _ => {}
        }
        pos += 2 + len;
    }
    styles
}

/// A codestream of T.803 (02/2024)'s HiFi class (C.2.5), whether it is
/// the HTJ2K one, and the peak and mean squared error limits Table C.8
/// gives each of its components.
struct HiFiCase {
    name: &'static str,
    ht: bool,
    limits: [(i64, f64); 3],
}

/// Class 1HF's Part 1 codestream and class 1HFh's HTJ2K one, held to the
/// same three reference images. Each is of three 12-bit components, 128
/// by 128, through the 9/7 and the irreversible colour transform, and is
/// quantised so finely that its sub-bands reach 20 bit-planes, so that a
/// decoder whose inverse transforms run in 16-bit fixed point would owe
/// much of its error to them (A.2).
const HIFI_CASES: [HiFiCase; 2] = [
    HiFiCase {
        name: "hifi_p1_02",
        ht: false,
        limits: [(43, 80.0), (33, 62.0), (38, 72.0)],
    },
    HiFiCase {
        name: "hifi_ht1_02",
        ht: true,
        limits: [(47, 82.0), (36, 65.0), (42, 86.0)],
    },
];

/// Where the HiFi class is: the HTJ2K repository holds it, at the commit
/// `cargo xtask testdata` fetches, as does the `files` directory of
/// T.803's 2024 electronic attachment, which can be named in its place.
/// C.2.5.1 puts the codestreams in `codestreams_profile1`; both hold them
/// in `codestreams_hifi`.
fn hifi_dir() -> PathBuf {
    let dir = htj2k_dir();
    assert!(
        dir.join("codestreams_hifi").is_dir(),
        "{}: no codestreams_hifi; `cargo xtask testdata` fetches T.803's HiFi class there",
        dir.display()
    );
    dir
}

impl HiFiCase {
    fn read(&self, dir: &Path) -> Vec<u8> {
        let path = dir
            .join("codestreams_hifi")
            .join(format!("{}.j2k", self.name));
        fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The reference image of component `c`, `hifi_##-c.pgx` for a
    /// codestream numbered `##`.
    fn reference(&self, dir: &Path, c: usize) -> Pgx {
        let number = &self.name[self.name.len() - 2..];
        read_pgx(
            &dir.join("reference_class1HF_profile1")
                .join(format!("hifi_{number}-{c}.pgx")),
        )
    }
}

/// Each HiFi codestream decoded as a request leaves it, and in floating
/// point, every component against its reference: the errors, a line for
/// each decode, and the failures.
///
/// A request's default runs the 9/7 in 16-bit fixed point only for
/// components of up to 8 bits; these, of 12, take 32-bit floating point
/// either way, so the two decodes are the same samples, and are held to
/// being so.
fn run_hifi(mode: Mode) -> (Vec<String>, Vec<String>) {
    let dir = hifi_dir();
    let (mut measured, mut failures) = (Vec::new(), Vec::new());
    let mut decoder = Decoder::new();
    for case in &HIFI_CASES {
        let data = case.read(&dir);
        let by_default = DecodeRequest::new().components(0..3);
        let floating = by_default.clone().fixed_point(false);
        let mut decode = |req: &DecodeRequest<'_>| {
            Codestream::parse(&data, mode).and_then(|cs| decoder.decode_planes(&cs, &data, req))
        };
        let (by_default, floating) = match (decode(&by_default), decode(&floating)) {
            (Ok(a), Ok(b)) => (a, b),
            (a, b) => {
                failures.push(format!("{}: {:?}, {:?}", case.name, a.err(), b.err()));
                continue;
            }
        };
        if by_default.planes() != floating.planes() {
            failures.push(format!(
                "{}: the default decode is not floating point's",
                case.name
            ));
        }
        for (how, planes) in [
            ("by default", &by_default),
            ("in floating point", &floating),
        ] {
            let mut errors = Vec::new();
            for (c, &(peak_limit, mse_limit)) in case.limits.iter().enumerate() {
                let reference = case.reference(&dir, c);
                assert_eq!(reference.depth, 12, "{} component {c}", case.name);
                match compare(&planes.planes()[c], &reference) {
                    Ok((peak, mse)) => {
                        errors.push(format!(
                            "{c}: peak {peak} of {peak_limit}, MSE {mse:.3} of {mse_limit}"
                        ));
                        if peak > peak_limit || mse > mse_limit {
                            failures.push(format!(
                                "{} {how} component {c}: peak {peak} (limit {peak_limit}), MSE {mse:.4} (limit {mse_limit})",
                                case.name
                            ));
                        }
                    }
                    Err(e) => failures.push(format!("{} {how} component {c}: {e}", case.name)),
                }
            }
            measured.push(format!("{} {how}: {}", case.name, errors.join("; ")));
        }
    }
    (measured, failures)
}

/// Classes 1HF and 1HFh at Table C.8's limits, in lenient and in strict
/// mode, decoded as a request leaves it and in floating point.
#[test]
#[ignore = "needs the HTJ2K conformance data: set PNJ2K_HTJ2K_CONFORMANCE"]
fn hifi_streams_decode_within_t803_limits() {
    for mode in [Mode::Lenient, Mode::Strict] {
        let (measured, failures) = run_hifi(mode);
        eprintln!("{mode:?}:\n{}", measured.join("\n"));
        assert!(failures.is_empty(), "{mode:?}:\n{}", failures.join("\n"));
    }
}

/// The most bit-planes, G + ε - 1 (T.800 E.1), that a codestream's main
/// header quantises a sub-band of any component to: its QCD and QCC
/// marker segments' (A.6.4, A.6.5).
fn most_bit_planes(data: &[u8]) -> u32 {
    let mut most = 0;
    let mut components = 0;
    let mut pos = 2;
    while pos + 4 <= data.len() {
        let marker = u16::from_be_bytes([data[pos], data[pos + 1]]);
        let len = usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        let body = &data[pos + 4..pos + 2 + len];
        let quantisation = match marker {
            0xFF51 => {
                components = u16::from_be_bytes([body[34], body[35]]);
                None
            }
            0xFF5C => Some(body),
            0xFF5D => Some(&body[if components < 257 { 1 } else { 2 }..]),
            0xFF90 => break,
            _ => None,
        };
        if let Some(q) = quantisation {
            let (guard, style) = (u32::from(q[0] >> 5), q[0] & 0x1F);
            // An exponent in a byte's top five bits without quantisation,
            // and in a 16-bit field's with it.
            let exponents: Vec<u32> = if style == 0 {
                q[1..].iter().map(|&b| u32::from(b >> 3)).collect()
            } else {
                let (fields, _) = q[1..].as_chunks::<2>();
                fields
                    .iter()
                    .map(|&[high, _]| u32::from(high >> 3))
                    .collect()
            };
            for e in exponents {
                most = most.max((guard + e).saturating_sub(1));
            }
        }
        pos += 2 + len;
    }
    most
}

/// What the HiFi codestreams hold that classes 1HF and 1HFh are for: both
/// quantise sub-bands to 20 bit-planes, past the 15 Cclass 1 guarantees to
/// decode (A.1.6), where Table A.3 raises M to 20. The Part 1 one declares
/// nothing of Part 15, and the HTJ2K one HT code-blocks alone, which makes
/// it of DS1-HT, and a magnitude bound B within the class's MMAGB of 20.
#[test]
#[ignore = "needs the HTJ2K conformance data: set PNJ2K_HTJ2K_CONFORMANCE"]
fn hifi_streams_reach_past_class_1() {
    let dir = hifi_dir();
    for case in &HIFI_CASES {
        let data = case.read(&dir);
        assert_eq!(most_bit_planes(&data), 20, "{}", case.name);
        match ccap15(&data) {
            None => assert!(!case.ht, "{}: no Ccap15", case.name),
            Some(ccap) => {
                assert!(case.ht, "{}: Ccap15 {ccap:#06x}", case.name);
                assert_eq!(ccap >> 14, 0, "{}: Ccap15 {ccap:#06x}", case.name);
                let b = magnitude_bound(ccap);
                println!("{}: B {b}", case.name);
                assert!(b <= 20, "{}: B {b}", case.name);
            }
        }
    }
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn decoded_shape_is_the_shape_decodes_give() {
    use pnj2k::decode::PixelFormat;

    let dir = data_dir().join("input").join("conformance");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c", ".jp2"].iter().any(|ext| n.ends_with(ext)))
        .collect();
    names.sort();
    assert!(names.len() > 50, "{} files", names.len());
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let mut compared = 0;
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        let Ok(cs) = Codestream::parse(&data, Mode::Lenient) else {
            continue;
        };
        let n = cs.components().len() as u16;
        let mut requests = vec![
            DecodeRequest::new().fixed_point(false),
            DecodeRequest::new().fixed_point(false).components(0..1),
        ];
        if n > 1 {
            requests.push(DecodeRequest::new().fixed_point(false).components(1..n));
            requests.push(
                DecodeRequest::new()
                    .fixed_point(false)
                    .format(PixelFormat::Rgba8),
            );
            requests.push(
                DecodeRequest::new()
                    .fixed_point(false)
                    .components(0..1)
                    .format(PixelFormat::Gray16),
            );
        }
        for reduce in 0..=cs.max_reduce() + 1 {
            let (w, h) = reduced_size(&cs, reduce);
            let regions = requests
                .iter()
                .map(|r| r.clone().region(w / 3, h / 4, w / 2 + 1, h));
            for req in requests.clone().into_iter().chain(regions) {
                let req = req.reduce(reduce);
                let shape = cs.decoded_shape(&req);
                let decoded = decoder.decode(&cs, &data, &req);
                match (shape, decoded) {
                    (Ok(shape), Ok(image)) => {
                        compared += 1;
                        let got = (image.format(), image.width(), image.height());
                        if (shape.format, shape.width, shape.height) != got {
                            failures.push(format!("{name} {req:?}: {shape:?}, decode {got:?}"));
                        }
                    }
                    (Err(e), Ok(_)) => failures.push(format!("{name} {req:?}: refused: {e}")),
                    (Ok(_), Err(e @ Error::InvalidRequest(_))) => {
                        failures.push(format!("{name} {req:?}: a shape, but the decode: {e}"));
                    }
                    (Ok(_) | Err(_), Err(_)) => {}
                }
            }
        }
    }
    assert!(compared > 1000, "{compared} decodes compared");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The size of component 0 decoded at `reduce`: the image's in the
/// coordinates a region takes, from the reference grid.
fn reduced_size(cs: &Codestream, reduce: u8) -> (u32, u32) {
    let info = cs.info();
    let comp = cs.components()[0];
    let side = |offset: u32, len: u32, sub: u8| {
        let e = u64::from(sub) << reduce;
        let end = u64::from(offset) + u64::from(len);
        (end.div_ceil(e) - u64::from(offset).div_ceil(e)) as u32
    };
    (
        side(info.x_offset, info.width, comp.dx),
        side(info.y_offset, info.height, comp.dy),
    )
}

/// Whether the region `(x, y, width, height)` of the first component's
/// samples at reduction `reduce`, clipped to the image, holds a sample of
/// every component: its area on the reference grid, as T.800 B.2 maps a
/// component's samples there, meets each component's grid in both axes.
fn region_holds_every_component(
    cs: &Codestream,
    reduce: u8,
    (x, y, width, height): (u32, u32, u32, u32),
) -> bool {
    let info = cs.info();
    let comps = cs.components();
    let (dx, dy) = (comps[0].dx, comps[0].dy);
    // The grid positions the first component's samples `at..at + len`
    // stand for, from one image edge to the other.
    let axis = |lo: u32, len_image: u32, at: u32, len: u32, sub: u8| {
        let e = u64::from(sub) << reduce;
        let hi = u64::from(lo) + u64::from(len_image);
        let first = u64::from(lo).div_ceil(e) + u64::from(at);
        let last = (first + u64::from(len)).min(hi.div_ceil(e));
        (first * e, (last * e).min(hi))
    };
    let (x0, x1) = axis(info.x_offset, info.width, x, width, dx);
    let (y0, y1) = axis(info.y_offset, info.height, y, height, dy);
    comps.iter().all(|c| {
        let (ex, ey) = (u64::from(c.dx) << reduce, u64::from(c.dy) << reduce);
        x1.div_ceil(ex) > x0.div_ceil(ex) && y1.div_ceil(ey) > y0.div_ceil(ey)
    })
}

/// Samples `x..x + w` by `y..y + h` of a plane, its origin at (0, 0).
fn crop_plane(plane: &Plane, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<i64> {
    let mut out = Vec::new();
    for row in y..y + h {
        for col in x..x + w {
            out.push(plane.get(col, row));
        }
    }
    out
}

/// Regions must match crops of full decodes at every discard level.
/// Checks planes and, where supported, pixels for all conformance
/// codestreams and JP2 files. Covers tiles, offsets, subsampled and 12-bit
/// components, both wavelets and both colour transforms.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn regions_decode_as_whole_images_cropped() {
    let dir = data_dir().join("input").join("conformance");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c", ".jp2"].iter().any(|ext| n.ends_with(ext)))
        .collect();
    names.sort();
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let mut compared = 0;
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        let Ok(cs) = Codestream::parse(&data, Mode::Lenient) else {
            continue;
        };
        for reduce in 0..=cs.max_reduce() {
            let whole = DecodeRequest::new().fixed_point(false).reduce(reduce);
            let Ok(full) = decoder.decode_planes(&cs, &data, &whole) else {
                continue;
            };
            let pixels = decoder.decode(&cs, &data, &whole).ok();
            let (w, h) = reduced_size(&cs, reduce);
            let regions = [
                (0, 0, 1, 1),
                (w - 1, h - 1, 1, 1),
                (w / 3, h / 5, w / 3 + 2, h / 2 + 3),
                (w / 2, 0, w, h / 3 + 1),
                (0, h / 2, w / 4 + 1, h),
            ];
            for region in regions {
                let (x, y, rw, rh) = region;
                let req = whole.clone().region(x, y, rw, rh);
                let at = format!("{name} reduce {reduce} region {region:?}");
                let part = match decoder.decode_planes(&cs, &data, &req) {
                    Ok(p) => p,
                    // A subsampled component may hold no sample of it,
                    // which alone makes a region within the image invalid.
                    Err(pnj2k::Error::InvalidRequest(_))
                        if !region_holds_every_component(&cs, reduce, region) =>
                    {
                        continue;
                    }
                    Err(e) => {
                        failures.push(format!("{at}: {e}"));
                        continue;
                    }
                };
                for (c, (p, f)) in part.planes().iter().zip(full.planes()).enumerate() {
                    let (ox, oy) = (p.origin().0 - f.origin().0, p.origin().1 - f.origin().1);
                    let want = crop_plane(f, (ox, oy, p.width(), p.height()));
                    let got = crop_plane(p, (0, 0, p.width(), p.height()));
                    if got != want {
                        failures.push(format!("{at}: component {c} differs"));
                    }
                }
                if let Some(full_px) = &pixels {
                    if (full_px.width(), full_px.height()) != (w, h) {
                        failures.push(format!(
                            "{at}: whole image {}x{}, grid {w}x{h}",
                            full_px.width(),
                            full_px.height()
                        ));
                        continue;
                    }
                    let image = decoder.decode(&cs, &data, &req).unwrap();
                    let (rw, rh) = (rw.min(w - x), rh.min(h - y));
                    let channels = full_px.format().channels();
                    let row = |px: &pnj2k::decode::Image, i: u32, x: u32, len: u32| -> Vec<u16> {
                        let start = ((i * px.width() + x) as usize) * channels;
                        let len = len as usize * channels;
                        match (px.as_u8(), px.as_u16()) {
                            (Some(v), _) => v[start..start + len]
                                .iter()
                                .map(|&s| u16::from(s))
                                .collect(),
                            (_, Some(v)) => v[start..start + len].to_vec(),
                            _ => unreachable!("8- or 16-bit pixels"),
                        }
                    };
                    let same = (image.width(), image.height()) == (rw, rh)
                        && (0..rh).all(|i| row(&image, i, 0, rw) == row(full_px, y + i, x, rw));
                    if !same {
                        failures.push(format!("{at}: pixels differ"));
                    }
                }
                compared += 1;
            }
        }
    }
    assert!(compared > 500, "{compared} regions compared");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every conformance stream decodes spread over threads as it decodes on
/// one, at every discard, in lenient and strict mode, whole and in a
/// region, into pixels and into planes: the same samples, warnings and
/// reach, or the same error.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn threaded_decodes_match_one_thread() {
    let dir = data_dir().join("input").join("conformance");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c", ".jp2"].iter().any(|ext| n.ends_with(ext)))
        .collect();
    names.sort();
    let threads = [
        pnj2k::decode::ScopedThreads::new(3),
        pnj2k::decode::ScopedThreads::new(8),
    ];
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let mut compared = 0;
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        for mode in [Mode::Lenient, Mode::Strict] {
            let Ok(cs) = Codestream::parse(&data, mode) else {
                continue;
            };
            for reduce in 0..=cs.max_reduce() {
                let whole = DecodeRequest::new().fixed_point(false).reduce(reduce);
                let (w, h) = reduced_size(&cs, reduce);
                let requests = [
                    whole.clone(),
                    whole.clone().region(w / 3, h / 4, w / 2 + 1, h / 2 + 1),
                ];
                for req in requests {
                    let pixels = decoder.decode(&cs, &data, &req);
                    let planes = decoder.decode_planes(&cs, &data, &req);
                    for ex in &threads {
                        let threaded = req.clone().parallel_in(ex);
                        let at = format!("{name} {mode:?} reduce {reduce} {req:?}");
                        if decoder.decode(&cs, &data, &threaded) != pixels {
                            failures.push(format!("{at}: pixels"));
                        }
                        if decoder.decode_planes(&cs, &data, &threaded) != planes {
                            failures.push(format!("{at}: planes"));
                        }
                        compared += 1;
                    }
                }
            }
        }
    }
    eprintln!("{compared} decodes compared");
    assert!(compared > 500, "{compared} decodes compared");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Where a codestream's first SOT marker starts, the end of its main
/// header, or of a JP2 file's boxes and main header.
fn first_tile_part(data: &[u8]) -> usize {
    data.windows(2)
        .position(|w| w == [0xFF, 0x90])
        .unwrap_or(data.len())
}

/// How far apart `data` decodes into planes in 16-bit fixed point, which a
/// request leaves the 9/7 of components of up to 8 bits in, and in
/// floating point; `None` where it does not decode.
fn fixed_from_floating(
    decoder: &mut Decoder,
    cs: &Codestream,
    data: &[u8],
    reduce: u8,
) -> Option<u32> {
    let fixed = DecodeRequest::new().reduce(reduce);
    let floating = fixed.clone().fixed_point(false);
    let a = decoder.decode_planes(cs, data, &fixed).ok()?;
    let b = decoder.decode_planes(cs, data, &floating).ok()?;
    let mut most = 0;
    for (a, b) in a.planes().iter().zip(b.planes()) {
        // The components fixed point decodes are of up to 8 bits.
        let (Some(a), Some(b)) = (a.as_i32(), b.as_i32()) else {
            continue;
        };
        let apart = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
        most = most.max(apart.max().unwrap_or(0));
    }
    Some(most)
}

/// The prefixes of the conformance files that fixed point decodes are
/// within 2 code values of what they decode to in floating point, as the
/// whole files are. A file of no 9/7 component of up to 8 bits has no
/// component for fixed point, and is passed over. The whole files decode
/// in floating point but `p1_05`, for their data is fine; their prefixes
/// with packets still to come keep fixed point, and those of at least five
/// files lie apart from floating point's, which shows they took it.
///
/// A prefix may decode to an area far outside a component's range, which
/// fixed point holds less of than floating point, and once wrapped on. No
/// prefix of these files reaches that far, so this holds the two paths
/// together on cut codestreams and no more; `pnj2k-oracle`'s
/// `tests/truncation.rs` does it on a sample of textures, among which one
/// in 532 did.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn prefixes_decode_alike_in_fixed_and_floating_point() {
    let dir = data_dir().join("input").join("conformance");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c", ".jp2"].iter().any(|ext| n.ends_with(ext)))
        .collect();
    names.sort();
    let mut decoder = Decoder::new();
    let mut failures = Vec::new();
    let (mut files, mut compared) = (0, 0);
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        let Ok(whole) = Codestream::parse(&data, Mode::Lenient) else {
            continue;
        };
        let info = whole.info();
        if info.reversible || info.precision > 8 {
            continue;
        }
        if let Some(most) = fixed_from_floating(&mut decoder, &whole, &data, 0)
            && most > 2
        {
            failures.push(format!("{name}: {most} apart"));
        }
        let mut fixed = false;
        // Every 64 bytes of the first 4096 after the main header, and nine
        // lengths over the rest.
        let start = first_tile_part(&data);
        let near = (start..data.len().min(start + 4096)).step_by(64);
        let far = (1..10).map(|k| start + (data.len() - start) * k / 10);
        for len in near.chain(far) {
            let prefix = &data[..len];
            let Ok(cs) = Codestream::parse(prefix, Mode::Lenient) else {
                continue;
            };
            // A cut codestream costs its whole size to transform, so the
            // larger images are decoded from where a megapixel is left.
            let most_levels = cs.max_reduce();
            let small = |reduce: &u8| {
                let (w, h) = reduced_size(&cs, *reduce);
                u64::from(w) * u64::from(h) <= 1 << 20
            };
            let from = (0..=most_levels).find(small).unwrap_or(most_levels);
            for reduce in from..=most_levels.min(from + 2) {
                let Some(most) = fixed_from_floating(&mut decoder, &cs, prefix, reduce) else {
                    continue;
                };
                compared += 1;
                fixed |= most > 0;
                if most > 2 {
                    failures.push(format!(
                        "{name} at {len} bytes, discard {reduce}: {most} apart"
                    ));
                }
            }
        }
        files += usize::from(fixed);
    }
    eprintln!("{compared} prefixes compared, of {files} files in fixed point");
    assert!(files >= 5, "{files} files for fixed point");
    assert!(
        failures.is_empty(),
        "{}",
        failures.join(
            "
"
        )
    );
}

/// Where a raw codestream's main header ends, found by its segments'
/// lengths: where its first SOT or EOC marker starts. And where its COD
/// marker segment ends.
fn main_header_ends(data: &[u8]) -> (usize, usize) {
    let (mut pos, mut cod_end) = (2, 0);
    while pos + 4 <= data.len() {
        let code = u16::from_be_bytes([data[pos], data[pos + 1]]);
        if code == 0xFF90 || code == 0xFFD9 {
            break;
        }
        if (0xFF30..=0xFF3F).contains(&code) {
            pos += 2;
            continue;
        }
        pos += 2 + usize::from(u16::from_be_bytes([data[pos + 2], data[pos + 3]]));
        if code == 0xFF52 {
            cod_end = pos;
        }
    }
    (pos, cod_end)
}

/// Every prefix of T.803's Part 1 and HTJ2K codestreams that ends inside
/// their main headers, or between their segments before the SOT marker
/// that ends them, is truncated in either mode: a longer prefix holds
/// more of the header. Their segments hold byte pairs a marker begins
/// with: packed packet headers (`p1_03`, `ds1_ht_03_b12`), registration
/// offsets and a comment of markers' codes (`p0_03`, `p0_15`), quantisation
/// steps. A probe of one is truncated before COD ends and reads what the
/// whole codestream's does after. A prefix that holds the SOT marker
/// parses, its tile-part cut short.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE and PNJ2K_HTJ2K_CONFORMANCE"]
fn main_header_prefixes_are_truncated() {
    let dir = data_dir().join("input").join("conformance");
    let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c"].iter().any(|ext| n.ends_with(ext)))
        .map(|n| {
            let data = fs::read(dir.join(&n)).unwrap();
            (n, data)
        })
        .collect();
    files.extend(HT_CASES.iter().map(|ht| (ht.name(), ht.read())));
    files.sort();
    let (mut tested, mut cuts) = (0, 0);
    let mut failures = Vec::new();
    for (name, data) in &files {
        match Codestream::parse(data, Mode::Lenient) {
            Ok(cs) if cs.warnings().is_empty() => {}
            _ => continue,
        }
        tested += 1;
        let (end, cod_end) = main_header_ends(data);
        let whole = pnj2k::probe(data).unwrap();
        for cut in 0..end + 2 {
            cuts += 1;
            let prefix = &data[..cut];
            for mode in [Mode::Lenient, Mode::Strict] {
                match Codestream::parse(prefix, mode) {
                    Err(pnj2k::Error::Truncated) => {}
                    Ok(cs) => failures.push(format!(
                        "{name} cut at {cut} in {mode:?}: Ok, {:?}",
                        cs.warnings()
                    )),
                    Err(e) => failures.push(format!("{name} cut at {cut} in {mode:?}: {e:?}")),
                }
            }
            let probed = pnj2k::probe(prefix);
            let want = if cut < cod_end {
                Err(pnj2k::Error::Truncated)
            } else {
                Ok(whole)
            };
            if probed != want {
                failures.push(format!("{name} cut at {cut}: probe {probed:?}"));
            }
        }
        match Codestream::parse(&data[..end + 2], Mode::Lenient) {
            Ok(cs) if cs.warnings() == [pnj2k::Warning::Truncated] => {}
            Ok(cs) => failures.push(format!("{name} with its SOT marker: {:?}", cs.warnings())),
            Err(e) => failures.push(format!("{name} with its SOT marker: {e:?}")),
        }
        failures.truncate(50);
    }
    eprintln!("{cuts} prefixes of {tested} codestreams");
    assert!(tested >= 60, "{tested} codestreams");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Where each marker segment of a raw codestream's tile-part headers
/// starts, and where it ends, found by the tile-parts' lengths and the
/// segments' own, in the order the codestream holds them.
fn tile_part_header_segments(data: &[u8]) -> Vec<(usize, usize)> {
    let u16_at = |at: usize| u16::from_be_bytes([data[at], data[at + 1]]);
    let mut segments = Vec::new();
    let mut sot = main_header_ends(data).0;
    while sot + 12 <= data.len() && u16_at(sot) == 0xFF90 {
        let psot = u32::from_be_bytes(data[sot + 6..sot + 10].try_into().unwrap()) as usize;
        let mut pos = sot + 12;
        while pos + 4 <= data.len() && u16_at(pos) != 0xFF93 {
            if (0xFF30..=0xFF3F).contains(&u16_at(pos)) {
                pos += 2;
                continue;
            }
            let end = pos + 2 + usize::from(u16_at(pos + 2));
            segments.push((pos, end));
            pos = end;
        }
        if psot == 0 {
            break;
        }
        sot += psot;
    }
    segments
}

/// Every prefix of T.803's Part 1 and HTJ2K codestreams that ends inside a
/// tile-part header's marker segment, or its length, or between the
/// segments of one, is truncated: it parses with no warning but that the
/// data ends there and that the tile-part's length runs past it, and fails
/// strict mode with the first. A segment's body is not searched for
/// markers, which the comment in tile 29's header of `p1_04`, holding a
/// whole codestream, has many of.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE and PNJ2K_HTJ2K_CONFORMANCE"]
fn tile_part_header_prefixes_are_truncated() {
    let dir = data_dir().join("input").join("conformance");
    let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| [".j2k", ".j2c"].iter().any(|ext| n.ends_with(ext)))
        .map(|n| {
            let data = fs::read(dir.join(&n)).unwrap();
            (n, data)
        })
        .collect();
    files.extend(HT_CASES.iter().map(|ht| (ht.name(), ht.read())));
    files.sort();
    let (mut tested, mut cuts) = (0, 0);
    let mut failures = Vec::new();
    for (name, data) in &files {
        match Codestream::parse(data, Mode::Lenient) {
            Ok(cs) if cs.warnings().is_empty() => {}
            _ => continue,
        }
        tested += 1;
        for (start, end) in tile_part_header_segments(data) {
            let mut at = vec![
                start,
                start + 1,
                start + 3,
                start + 4,
                usize::midpoint(start, end),
                end - 1,
            ];
            at.dedup();
            for cut in at.into_iter().filter(|&c| c >= start && c < end) {
                cuts += 1;
                let prefix = &data[..cut];
                match Codestream::parse(prefix, Mode::Lenient) {
                    Ok(cs)
                        if cs.warnings().contains(&pnj2k::Warning::Truncated)
                            && cs.warnings().iter().all(|w| {
                                matches!(
                                    w,
                                    pnj2k::Warning::Truncated
                                        | pnj2k::Warning::LengthPastEnd { .. }
                                )
                            }) => {}
                    Ok(cs) => failures.push(format!("{name} cut at {cut}: {:?}", cs.warnings())),
                    Err(e) => failures.push(format!("{name} cut at {cut}: {e:?}")),
                }
                match Codestream::parse(prefix, Mode::Strict) {
                    Err(pnj2k::Error::Strict(pnj2k::Warning::Truncated)) => {}
                    other => failures.push(format!(
                        "{name} cut at {cut} in strict mode: {:?}",
                        other.map(|cs| cs.warnings().to_vec())
                    )),
                }
            }
        }
        failures.truncate(50);
    }
    eprintln!("{cuts} prefixes of {tested} codestreams");
    assert!(tested >= 60, "{tested} codestreams");
    assert!(cuts >= 1000, "{cuts} prefixes");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The prefixes of T.803's `p1_04` that end inside the comment in tile
/// 29's tile-part header (bytes 14303 to 79840), which holds a whole
/// codestream, decode as the prefix that ends where that tile-part's SOT
/// marker begins: the tiles before it as the whole file does, tile 29 and
/// those after it missing, none filled from the comment's bytes. Prefixes
/// past it decode tiles 29 and 30 as the whole file does once they hold
/// them whole. A codestream extended over the prefixes decodes each as a
/// fresh parse of it does: samples, warnings and reach.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn prefixes_ending_in_a_tile_part_header_comment_decode_as_before_it() {
    let data = fs::read(data_dir().join("input/conformance/p1_04.j2k")).unwrap();
    let (sot, com, com_end, tile_30) = (14291, 14303, 79840, 80486);
    assert_eq!(data[sot..sot + 6], [0xFF, 0x90, 0, 10, 0, 29]);
    assert_eq!(data[com..com + 4], [0xFF, 0x64, 0xFF, 0xFF]);
    assert_eq!(data[tile_30..tile_30 + 6], [0xFF, 0x90, 0, 10, 0, 30]);
    let request = DecodeRequest::new().fixed_point(false);
    let mut decoder = Decoder::new();
    let mut decode = |cs: &Codestream, data: &[u8]| {
        let planes = decoder.decode_planes(cs, data, &request).unwrap();
        let reach = cs.reach(data).unwrap();
        (planes, reach)
    };
    let lenient = |data: &[u8]| Codestream::parse(data, Mode::Lenient).unwrap();
    let (before, before_reach) = decode(&lenient(&data[..sot]), &data[..sot]);
    let (whole, _) = decode(&lenient(&data), &data);
    // The tiles are 128 x 128, eight across, of one component of 12 bits.
    let tile = |planes: &pnj2k::decode::Planes, t: usize| -> Vec<i32> {
        let p = &planes.planes()[0];
        let w = p.width() as usize;
        let Samples::I32(s) = p.samples() else {
            panic!("12-bit samples come as 32-bit integers");
        };
        (0..128)
            .flat_map(|y| {
                let at = (t / 8 * 128 + y) * w + t % 8 * 128;
                s[at..at + 128].to_vec()
            })
            .collect()
    };
    let cuts = [
        com,
        com + 3,
        com + 540,
        40_000,
        40_808,
        59_577,
        76_180,
        com_end - 1,
        com_end,
        com_end + 1,
    ];
    let mut extended = lenient(&data[..sot]);
    for cut in cuts {
        let prefix = &data[..cut];
        let cs = lenient(prefix);
        assert_eq!(
            cs.warnings(),
            [
                pnj2k::Warning::Truncated,
                pnj2k::Warning::LengthPastEnd { offset: sot }
            ],
            "cut at {cut}"
        );
        let (planes, reach) = decode(&cs, prefix);
        assert_eq!(reach, before_reach, "cut at {cut}");
        assert!(planes.planes() == before.planes(), "cut at {cut}");
        extended.extend(prefix).unwrap();
        assert!(
            decode(&extended, prefix) == (planes, reach),
            "extended to {cut}"
        );
    }
    for t in 0..29 {
        assert!(tile(&before, t) == tile(&whole, t), "tile {t}");
    }
    // Past the comment, once tile 29's tile-part is whole, and once tile
    // 30's is.
    for (cut, holds) in [(tile_30, 30), (tile_30 + 721, 31)] {
        let prefix = &data[..cut];
        let cs = lenient(prefix);
        let (planes, reach) = decode(&cs, prefix);
        for t in 0..holds {
            assert!(
                tile(&planes, t) == tile(&whole, t),
                "cut at {cut}: tile {t}"
            );
        }
        extended.extend(prefix).unwrap();
        assert!(
            decode(&extended, prefix) == (planes, reach),
            "extended to {cut}"
        );
    }
}

#[test]
fn pgx_headers_take_either_byte_order_and_sign() {
    let dir = std::env::temp_dir().join(format!("pnj2k-pgx-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.pgx");
    fs::write(&path, b"PG LM -12 2 1\n\x01\x00\xff\xff").unwrap();
    let p = read_pgx(&path);
    assert_eq!((p.width, p.height, p.samples), (2, 1, vec![1, -1]));
    fs::write(&path, b"PG ML + 8 1 1\n\x80").unwrap();
    assert_eq!(read_pgx(&path).samples, vec![128]);
    fs::remove_dir_all(&dir).unwrap();
}
