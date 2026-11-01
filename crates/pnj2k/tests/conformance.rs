//! The ISO/IEC 15444-4 Profile 0 and Profile 1 codestreams, decoded and
//! compared with their reference images within ITU-T T.803's per-file
//! peak error and mean squared error limits.
//!
//! The streams and references are fetched by `cargo xtask conformance`;
//! `PNJ2K_CONFORMANCE` names the directory. The limits are T.803's for
//! class 1 decoders (Tables C.6 and C.7), component by component, as
//! OpenJPEG's conformance tests take them.

use std::fs;
use std::path::{Path, PathBuf};

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode, Plane};

/// A stream, the levels its reference discards, and each compared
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
        limits: &[(40, 8.458), (40, 9.816), (40, 10.154)],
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
            rest[0] = s[1..].to_owned();
            true
        }
        s if s.starts_with('+') => {
            rest[0] = s[1..].to_owned();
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

fn run(mode: Mode) -> Vec<String> {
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
    let failures = run(Mode::Lenient);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn profile_0_and_1_streams_decode_in_strict_mode() {
    let failures = run(Mode::Strict);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every codestream and JP2 file in the conformance directory, at every
/// discard and for several component ranges and formats: where a decode
/// gives pixels, `decoded_shape` gives their format and size, and where
/// `decoded_shape` refuses the request, so does the decode.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn decoded_shape_is_the_shape_decodes_give() {
    use pnj2k::PixelFormat;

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
        let mut requests = vec![DecodeRequest::new(), DecodeRequest::new().components(0..1)];
        if n > 1 {
            requests.push(DecodeRequest::new().components(1..n));
            requests.push(DecodeRequest::new().format(PixelFormat::Rgba8));
            requests.push(
                DecodeRequest::new()
                    .components(0..1)
                    .format(PixelFormat::Gray16),
            );
        }
        for reduce in 0..=cs.min_levels() + 1 {
            for req in &requests {
                let req = req.clone().reduce(reduce);
                let shape = cs.decoded_shape(&req);
                let decoded = decoder.decode(&cs, &data, &req);
                match (shape, decoded) {
                    (Ok(shape), Ok(image)) => {
                        compared += 1;
                        let got = (image.format(), image.width(), image.height());
                        if shape != got {
                            failures.push(format!("{name} {req:?}: {shape:?}, decode {got:?}"));
                        }
                    }
                    (Err(e), Ok(_)) => failures.push(format!("{name} {req:?}: refused: {e}")),
                    // A decode may also fail where a tile-component has
                    // fewer levels than the request discards.
                    (Ok(_) | Err(_), Err(_)) => {}
                }
            }
        }
    }
    assert!(compared > 500, "{compared} decodes compared");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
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
