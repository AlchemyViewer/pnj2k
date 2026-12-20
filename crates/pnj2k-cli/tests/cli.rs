//! Runs the built `pnj2k` binary on images made here, and checks what it
//! writes, prints and exits with.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Runs `pnj2k` with `args`.
fn pnj2k<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(env!("CARGO_BIN_EXE_pnj2k"))
        .args(args)
        .output()
        .expect("pnj2k runs")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Asserts that `out` exited with `code`, showing its output where not.
fn assert_exit(out: &Output, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "stdout:\n{}\nstderr:\n{}",
        stdout(out),
        stderr(out)
    );
}

/// A fresh, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory is made");
    dir
}

/// A smooth image of `channels` interleaved 8-bit channels, with an alpha
/// (the fourth channel) that varies so that the encoder keeps it.
fn gradient(width: u32, height: u32, channels: usize) -> Vec<u8> {
    let mut v = Vec::new();
    for y in 0..height {
        for x in 0..width {
            for c in 0..channels {
                let s = match c {
                    0 => x * 255 / (width - 1),
                    1 => y * 255 / (height - 1),
                    2 => (x + y) * 255 / (width + height - 2),
                    3 => 255 - (x * 128 / width),
                    _ => (x * 7 + y * 13 + c as u32 * 31) % 256,
                };
                v.push(s as u8);
            }
        }
    }
    v
}

fn write_png(path: &Path, width: u32, height: u32, channels: usize, samples: &[u8]) {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(match channels {
        1 => png::ColorType::Grayscale,
        2 => png::ColorType::GrayscaleAlpha,
        3 => png::ColorType::Rgb,
        _ => png::ColorType::Rgba,
    });
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(samples).unwrap();
    writer.finish().unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A PNG's width, height, channels, bit depth and samples, 16-bit ones
/// big-endian pairs of bytes.
fn read_png(path: &Path) -> (u32, u32, usize, u8, Vec<u8>) {
    let file = std::io::Cursor::new(std::fs::read(path).unwrap());
    let mut reader = png::Decoder::new(file).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let channels = info.color_type.samples();
    (info.width, info.height, channels, info.bit_depth as u8, buf)
}

/// Writes a binary PGM or PPM.
fn write_pnm(path: &Path, width: u32, height: u32, channels: usize, samples: &[u8]) {
    let magic = if channels == 1 { "P5" } else { "P6" };
    let mut bytes = format!("{magic}\n{width} {height}\n255\n").into_bytes();
    bytes.extend_from_slice(samples);
    std::fs::write(path, bytes).unwrap();
}

/// Writes a PAM of any depth.
fn write_pam(path: &Path, width: u32, height: u32, depth: usize, samples: &[u8]) {
    let mut bytes =
        format!("P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH {depth}\nMAXVAL 255\nENDHDR\n")
            .into_bytes();
    bytes.extend_from_slice(samples);
    std::fs::write(path, bytes).unwrap();
}

/// Reads a binary PGM, PPM or PAM file of 8-bit samples: width, height,
/// channels and samples.
fn read_netpbm(path: &Path) -> (u32, u32, usize, Vec<u8>) {
    let data = std::fs::read(path).unwrap();
    let text_end = |lines: usize| {
        let mut seen = 0;
        data.iter()
            .position(|&c| {
                seen += usize::from(c == b'\n');
                seen == lines
            })
            .unwrap()
            + 1
    };
    let header = String::from_utf8_lossy(&data[..data.len().min(200)]).into_owned();
    let words: Vec<&str> = header.split_whitespace().collect();
    match words[0] {
        "P5" | "P6" => {
            let start = text_end(3);
            let channels = if words[0] == "P5" { 1 } else { 3 };
            assert_eq!(words[3], "255");
            (
                words[1].parse().unwrap(),
                words[2].parse().unwrap(),
                channels,
                data[start..].to_vec(),
            )
        }
        "P7" => {
            let lines: Vec<&str> = header.lines().collect();
            let end = lines.iter().position(|l| *l == "ENDHDR").unwrap();
            let value = |key: &str| -> u32 {
                lines
                    .iter()
                    .find_map(|l| l.strip_prefix(key))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap()
            };
            assert_eq!(value("MAXVAL"), 255);
            (
                value("WIDTH"),
                value("HEIGHT"),
                value("DEPTH") as usize,
                data[text_end(end + 1)..].to_vec(),
            )
        }
        other => panic!("not a Netpbm file: {other}"),
    }
}

/// The peak signal-to-noise ratio of `b` against `a`, in decibels.
fn psnr(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mse = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum::<f64>()
        / a.len() as f64;
    10.0 * (255.0f64 * 255.0 / mse.max(1e-12)).log10()
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("a UTF-8 path")
}

#[test]
fn a_png_encoded_losslessly_decodes_exactly() {
    let dir = scratch("png_lossless");
    let (input, j2c, output) = (dir.join("in.png"), dir.join("a.j2c"), dir.join("out.png"));
    let pixels = gradient(48, 40, 4);
    write_png(&input, 48, 40, 4, &pixels);

    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--lossless",
    ]);
    assert_exit(&out, 0);
    let out = pnj2k(["decode", path_str(&j2c), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert!(stdout(&out).contains("48x40, RGBA, 8 bits per sample"));

    let (w, h, channels, depth, samples) = read_png(&output);
    assert_eq!((w, h, channels, depth), (48, 40, 4, 8));
    assert_eq!(samples, pixels);
}

#[test]
fn pgm_and_ppm_encoded_losslessly_decode_exactly() {
    let dir = scratch("pnm_lossless");
    for (channels, ext) in [(1, "pgm"), (3, "ppm")] {
        let input = dir.join(format!("in.{ext}"));
        let j2c = dir.join(format!("{ext}.j2c"));
        let output = dir.join(format!("out.{ext}"));
        // Odd sizes, so that every level's halving rounds.
        let pixels = gradient(37, 29, channels);
        write_pnm(&input, 37, 29, channels, &pixels);

        let out = pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--lossless",
        ]);
        assert_exit(&out, 0);
        let out = pnj2k(["decode", path_str(&j2c), "-o", path_str(&output)]);
        assert_exit(&out, 0);

        assert_eq!(read_netpbm(&output), (37, 29, channels, pixels));
    }
}

#[test]
fn a_lossy_encode_decodes_within_tolerance() {
    let dir = scratch("lossy");
    let (input, j2c, output) = (dir.join("in.ppm"), dir.join("a.j2c"), dir.join("out.pam"));
    let pixels = gradient(64, 64, 3);
    write_pnm(&input, 64, 64, 3, &pixels);

    let out = pnj2k(["encode", path_str(&input), "-o", path_str(&j2c)]);
    assert_exit(&out, 0);
    let out = pnj2k(["decode", path_str(&j2c), "-o", path_str(&output)]);
    assert_exit(&out, 0);

    let (w, h, channels, samples) = read_netpbm(&output);
    assert_eq!((w, h, channels), (64, 64, 3));
    assert_ne!(samples, pixels, "a lossy encode of this image is not exact");
    let db = psnr(&pixels, &samples);
    assert!(db > 40.0, "PSNR {db:.1} dB");
}

#[test]
fn info_describes_a_codestream_as_text() {
    let dir = scratch("info_text");
    let (input, j2c) = (dir.join("in.ppm"), dir.join("a.j2c"));
    write_pnm(&input, 64, 48, 3, &gradient(64, 48, 3));
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--comment",
        "made by a test",
    ]);
    assert_exit(&out, 0);

    let out = pnj2k(["info", path_str(&j2c)]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    for line in [
        "  container         raw codestream,",
        "  image             64x48 at (0, 0)",
        "  components        3",
        "    0               8 bits, unsigned, 1x1 sub-sampling, 5 levels",
        "  tiles             1 of 64x48, in 1 tile-part",
        "  progression       LRCP",
        "  code-blocks       64x64, no style flags",
        "  wavelet           9/7 irreversible",
        "  colour transform  yes",
        "  markers           SOC SIZ COD QCD COM SOT SOD EOC",
        "  comment           \"made by a test\"",
        "  reach             complete",
        "    reduce 1        ",
        "  warnings          none",
    ] {
        assert!(text.contains(line), "{line:?} missing from:\n{text}");
    }
}

#[test]
fn info_describes_codestreams_as_json() {
    let dir = scratch("info_json");
    let (input, j2c, garbage) = (dir.join("in.pgm"), dir.join("a.j2c"), dir.join("g.bin"));
    write_pnm(&input, 40, 30, 1, &gradient(40, 30, 1));
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--comment",
        "quote \" and slash \\",
    ]);
    assert_exit(&out, 0);
    std::fs::write(&garbage, b"no JPEG 2000 here").unwrap();

    let out = pnj2k(["info", "--json", "--layer-ends", path_str(&j2c)]);
    assert_exit(&out, 0);
    let json = json::parse(&stdout(&out));
    let files = json.array();
    assert_eq!(files.len(), 1);
    let f = &files[0];
    assert_eq!(f.get("file").str(), path_str(&j2c));
    assert_eq!(f.get("container").str(), "codestream");
    assert_eq!(f.get("width").num(), 40.0);
    assert_eq!(f.get("height").num(), 30.0);
    assert_eq!(f.get("components").array().len(), 1);
    assert_eq!(f.get("components").array()[0].get("precision").num(), 8.0);
    assert_eq!(f.get("progression").str(), "LRCP");
    assert_eq!(f.get("reversible"), &json::Value::Bool(false));
    assert_eq!(
        f.get("comments").array()[0].get("text").str(),
        "quote \" and slash \\"
    );
    assert_eq!(f.get("reach").get("complete"), &json::Value::Bool(true));
    let layers = f.get("layers").num() as usize;
    assert_eq!(f.get("layer_ends").array().len(), layers);
    assert_eq!(f.get("warnings").array().len(), 0);

    // Every file is reported, and a file that fails fails the run.
    let out = pnj2k(["info", "--json", path_str(&garbage), path_str(&j2c)]);
    assert_exit(&out, 1);
    let json = json::parse(&stdout(&out));
    let files = json.array();
    assert_eq!(files.len(), 2);
    assert!(files[0].get("error").str().contains("not a JPEG 2000"));
    assert_eq!(files[1].get("width").num(), 40.0);
    assert_eq!(files[1].get("layer_ends"), &json::Value::Null);
    assert!(stderr(&out).contains("g.bin"));
}

/// Of a codestream whose main header holds a segment of a wrong length
/// before its COD, which the parse searches past, `info` prints the
/// coding style the parse read, beside its warning: the code-block style,
/// the precincts, the packet markers and, the header holding no COC, the
/// levels of the undamaged file, as text and as JSON. The quantisation,
/// which lies past where its own walk of the header stops, it calls
/// unknown.
#[test]
fn info_prints_the_coding_style_the_parse_read_past_damage() {
    let dir = scratch("info_damaged_header");
    let (input, j2c, damaged) = (dir.join("in.pgm"), dir.join("a.j2c"), dir.join("d.j2c"));
    write_pnm(&input, 40, 30, 1, &gradient(40, 30, 1));
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--levels",
        "2",
        "--block-style",
        "bypass,segmark",
        "--precincts",
        "64x64,32x32",
        "--sop",
        "--eph",
    ]);
    assert_exit(&out, 0);
    let mut bytes = std::fs::read(&j2c).unwrap();
    // COD follows SIZ, whose length is at byte 4.
    let cod = 4 + usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    assert_eq!(bytes[cod..cod + 2], [0xFF, 0x52]);
    // A comment whose length, 6, leaves two of its eight bytes out.
    bytes.splice(cod..cod, [0xFF, 0x64, 0, 6, 0, 1, b'a', b'b', b'c', b'd']);
    std::fs::write(&damaged, &bytes).unwrap();

    for path in [&j2c, &damaged] {
        let out = pnj2k(["info", path_str(path)]);
        assert_exit(&out, 0);
        let text = stdout(&out);
        for want in [
            "  code-blocks       64x64, bypass, segmark\n",
            "  precincts         32x32 64x64 64x64\n",
            "  packet markers    SOP yes, EPH yes\n",
            "sub-sampling, 2 levels\n",
        ] {
            assert!(text.contains(want), "{want:?} missing from:\n{text}");
        }
        let whole = path == &j2c;
        let quantisation = text.contains("  quantisation      scalar");
        assert_eq!(quantisation, whole, "{text}");
        assert_eq!(text.contains("wrong length"), !whole, "{text}");

        let out = pnj2k(["info", "--json", path_str(path)]);
        assert_exit(&out, 0);
        let json = json::parse(&stdout(&out));
        let f = &json.array()[0];
        let style: Vec<&str> = f
            .get("code_block")
            .get("style")
            .array()
            .iter()
            .map(json::Value::str)
            .collect();
        assert_eq!(style, ["bypass", "segmark"]);
        let precincts: Vec<Vec<f64>> = f
            .get("precincts")
            .array()
            .iter()
            .map(|p| p.array().iter().map(json::Value::num).collect())
            .collect();
        assert_eq!(precincts, [[32.0, 32.0], [64.0, 64.0], [64.0, 64.0]]);
        assert_eq!(f.get("sop"), &json::Value::Bool(true));
        assert_eq!(f.get("eph"), &json::Value::Bool(true));
        assert_eq!(f.get("components").array()[0].get("levels").num(), 2.0);
        assert_eq!(f.get("quantisation") == &json::Value::Null, !whole);
        assert_eq!(f.get("warnings").array().is_empty(), whole);
    }
}

#[test]
fn decode_reduce_halves_each_side() {
    let dir = scratch("reduce");
    let (input, j2c) = (dir.join("in.ppm"), dir.join("a.j2c"));
    write_pnm(&input, 37, 29, 3, &gradient(37, 29, 3));
    assert_exit(
        &pnj2k(["encode", path_str(&input), "-o", path_str(&j2c)]),
        0,
    );

    for (reduce, size) in [("1", (19, 15)), ("2", (10, 8)), ("5", (2, 1))] {
        let output = dir.join(format!("r{reduce}.ppm"));
        let out = pnj2k([
            "decode",
            path_str(&j2c),
            "-o",
            path_str(&output),
            "--reduce",
            reduce,
        ]);
        assert_exit(&out, 0);
        let (w, h, channels, _) = read_netpbm(&output);
        assert_eq!(((w, h), channels), (size, 3));
    }
}

/// A decode of a file's first layer gives the same image on every core,
/// its default, as on one thread or three. Asked for floating point, it
/// gives one within two code values of the fixed point's, and not the
/// same.
#[test]
fn decode_takes_threads_and_floating_point() {
    let dir = scratch("threads");
    let (input, j2c) = (dir.join("in.ppm"), dir.join("a.j2c"));
    let pixels: Vec<u8> = (0..256 * 256 * 3usize)
        .map(|i| (i * 31 % 251 + i / 768 % 5) as u8)
        .collect();
    write_pnm(&input, 256, 256, 3, &pixels);
    assert_exit(
        &pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--second-life",
        ]),
        0,
    );
    // The first of the preset's layers: a decode whose data is fine takes
    // floating point either way.
    let decode = |name: &str, more: &[&str]| {
        let output = dir.join(name);
        let mut args = vec![
            "decode",
            path_str(&j2c),
            "-o",
            path_str(&output),
            "--layers",
            "1",
        ];
        args.extend_from_slice(more);
        assert_exit(&pnj2k(args), 0);
        let (w, h, channels, samples) = read_netpbm(&output);
        assert_eq!((w, h, channels), (256, 256, 3));
        samples
    };
    let by_default = decode("all.ppm", &[]);
    assert_eq!(decode("one.ppm", &["--threads", "1"]), by_default);
    assert_eq!(decode("three.ppm", &["--threads", "3"]), by_default);
    let floating = decode("float.ppm", &["--floating-point"]);
    assert_ne!(
        floating, by_default,
        "floating point gave fixed point's image"
    );
    let apart = floating
        .iter()
        .zip(&by_default)
        .map(|(a, b)| a.abs_diff(*b));
    assert!(apart.max() <= Some(2));
    let on_one = decode("float1.ppm", &["--floating-point", "--threads", "1"]);
    assert_eq!(on_one, floating);
}

/// An encode writes the same file on every core, its default, as on one
/// thread or three: lossy and lossless, and as HT code-blocks.
#[test]
fn encode_takes_threads() {
    let dir = scratch("encode-threads");
    let input = dir.join("in.ppm");
    let pixels: Vec<u8> = (0..384 * 320 * 3usize)
        .map(|i| (i * 31 % 251 + i / 768 % 5) as u8)
        .collect();
    write_pnm(&input, 384, 320, 3, &pixels);
    let encode = |name: &str, more: &[&str]| {
        let output = dir.join(name);
        let mut args = vec!["encode", path_str(&input), "-o", path_str(&output)];
        args.extend_from_slice(more);
        assert_exit(&pnj2k(args), 0);
        std::fs::read(&output).unwrap()
    };
    for (kind, how) in [
        ("sl", &["--second-life"][..]),
        ("lossless", &["--second-life", "--lossless"]),
        ("ht", &["--block-style", "ht", "--layers", "9000,all"]),
    ] {
        let by_default = encode(&format!("{kind}.j2c"), how);
        for threads in ["1", "3", "64"] {
            let mut with = how.to_vec();
            with.extend_from_slice(&["--threads", threads]);
            let got = encode(&format!("{kind}-{threads}.j2c"), &with);
            assert!(got == by_default, "{kind} on {threads} threads");
        }
    }
}

/// A transcode writes the same file on every core, its default, as on one
/// thread or three, in each form, and the output decodes to the input's
/// samples.
#[test]
fn transcode_takes_threads() {
    let dir = scratch("transcode-threads");
    let (input, j2c) = (dir.join("in.ppm"), dir.join("in.j2c"));
    let pixels: Vec<u8> = (0..384 * 320 * 3usize)
        .map(|i| (i * 31 % 251 + i / 768 % 5) as u8)
        .collect();
    write_pnm(&input, 384, 320, 3, &pixels);
    assert_exit(
        &pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--second-life",
        ]),
        0,
    );
    let transcode = |name: &str, more: &[&str]| {
        let output = dir.join(name);
        let mut args = vec!["transcode", path_str(&j2c), "-o", path_str(&output)];
        args.extend_from_slice(more);
        let out = pnj2k(args);
        assert_exit(&out, 0);
        (std::fs::read(&output).unwrap(), stdout(&out))
    };
    for form in ["one", "kept", "exact"] {
        let (by_default, said) = transcode(&format!("{form}.jhc"), &["--layers", form, "--check"]);
        assert!(said.contains("check: the output decodes"), "{said}");
        for threads in ["1", "3", "64"] {
            let (got, _) = transcode(
                &format!("{form}-{threads}.jhc"),
                &["--layers", form, "--threads", threads],
            );
            assert!(got == by_default, "{form} on {threads} threads");
        }
    }
}

/// A JP2 file transcodes to a JPH file, and a codestream to a codestream:
/// an output named for the other kind is refused.
#[test]
fn a_jp2_file_transcodes_to_a_jph_file() {
    let dir = scratch("transcode-jp2");
    let (input, jp2, j2c) = (dir.join("in.ppm"), dir.join("a.jp2"), dir.join("a.j2c"));
    write_pnm(&input, 96, 64, 3, &gradient(96, 64, 3));
    for out in [&jp2, &j2c] {
        assert_exit(&pnj2k(["encode", path_str(&input), "-o", path_str(out)]), 0);
    }
    let jph = dir.join("a.jph");
    let out = pnj2k([
        "transcode",
        path_str(&jp2),
        "-o",
        path_str(&jph),
        "--layers",
        "kept",
        "--check",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("check: the output decodes"),
        "{}",
        stdout(&out)
    );
    let bytes = std::fs::read(&jph).unwrap();
    assert_eq!(&bytes[..12], b"\x00\x00\x00\x0cjP  \r\n\x87\n");
    assert_eq!(&bytes[16..20], b"ftyp");
    assert_eq!(&bytes[20..24], b"jph ");
    let out = pnj2k(["info", path_str(&jph)]);
    assert_exit(&out, 0);
    assert!(stdout(&out).contains("JPH"), "{}", stdout(&out));
    // The other kind of file, by name, is refused before any is written.
    for (from, to) in [(&jp2, "b.jhc"), (&jp2, "b.jp2"), (&j2c, "b.jph")] {
        let to = dir.join(to);
        let out = pnj2k(["transcode", path_str(from), "-o", path_str(&to)]);
        assert_exit(&out, 2);
        assert!(!to.exists(), "{}", to.display());
    }
}

/// A transcode prints what the parse of its input worked around, as a
/// decode does: a prefix's end, of which it keeps the layers held whole.
#[test]
fn a_truncated_file_transcodes_with_a_warning() {
    let dir = scratch("transcode-truncated");
    let (input, j2c, cut) = (dir.join("in.ppm"), dir.join("a.j2c"), dir.join("cut.j2c"));
    let pixels: Vec<u8> = (0..128 * 128 * 3usize)
        .map(|i| (i * 31 % 251 + i / 384 % 5) as u8)
        .collect();
    write_pnm(&input, 128, 128, 3, &pixels);
    assert_exit(
        &pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--layers",
            "2000,all",
        ]),
        0,
    );
    let bytes = std::fs::read(&j2c).unwrap();
    assert!(bytes.len() > 8000, "{}", bytes.len());
    // The first layer's 2000 bytes whole, the second's cut.
    std::fs::write(&cut, &bytes[..bytes.len() * 3 / 4]).unwrap();
    let output = dir.join("cut.jhc");
    let out = pnj2k([
        "transcode",
        path_str(&cut),
        "-o",
        path_str(&output),
        "--check",
    ]);
    assert_exit(&out, 0);
    assert!(stderr(&out).contains("warning: "), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("the input holds whole"),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("check: the output decodes"),
        "{}",
        stdout(&out)
    );
    // The whole file parses with nothing to work around.
    let out = pnj2k(["transcode", path_str(&j2c), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert_eq!(stderr(&out), "");
}

/// A prefix of an HTJ2K codestream passes through as it is, whatever it
/// holds whole, and the tool says how much that is: one of two layers, and
/// none, of which `--check` finds the same samples.
#[test]
fn a_truncated_htj2k_file_passes_through() {
    let dir = scratch("transcode-truncated-ht");
    let (input, whole, cut) = (dir.join("in.ppm"), dir.join("a.jhc"), dir.join("cut.jhc"));
    let pixels: Vec<u8> = (0..128 * 128 * 3usize)
        .map(|i| (i * 31 % 251 + i / 384 % 5) as u8)
        .collect();
    write_pnm(&input, 128, 128, 3, &pixels);
    let mut args = vec!["encode", path_str(&input), "-o", path_str(&whole)];
    args.extend(["--block-style", "ht", "--layers", "9000,all"]);
    assert_exit(&pnj2k(args), 0);
    let bytes = std::fs::read(&whole).unwrap();
    assert!(bytes.len() > 16_000, "{}", bytes.len());
    let output = dir.join("out.jhc");
    for (len, held) in [
        (bytes.len(), None),
        (bytes.len() * 3 / 4, Some(1)),
        (1000, Some(0)),
    ] {
        std::fs::write(&cut, &bytes[..len]).unwrap();
        let args = ["transcode", path_str(&cut), "-o", path_str(&output)];
        let out = pnj2k(args.into_iter().chain(["--check"]));
        assert_exit(&out, 0);
        assert!(std::fs::read(&output).unwrap() == bytes[..len], "{len}");
        let said = stdout(&out);
        let layers = match held {
            None => "2 layers, magnitude bound".to_owned(),
            Some(n) => format!("2 layers, of which the input holds {n} whole, magnitude"),
        };
        assert!(said.contains(&layers), "{len}: {said}");
        assert!(said.contains("check: the output decodes"), "{len}: {said}");
    }
}

/// A colour transform named for one component, which a decode skips, is
/// written as none: the output conforms, and `--check`, which decodes it
/// strictly, finds the input's samples in it.
#[test]
fn a_colour_transform_a_decode_skips_transcodes_to_none() {
    let dir = scratch("transcode-colour-transform");
    let (input, j2c) = (dir.join("in.pgm"), dir.join("a.j2c"));
    write_pnm(&input, 64, 48, 1, &gradient(64, 48, 1));
    assert_exit(
        &pnj2k(["encode", path_str(&input), "-o", path_str(&j2c)]),
        0,
    );
    let mut bytes = std::fs::read(&j2c).unwrap();
    let cod = bytes.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
    assert_eq!(bytes[cod + 8], 0, "COD's colour transform");
    bytes[cod + 8] = 1;
    std::fs::write(&j2c, &bytes).unwrap();
    for form in ["one", "kept", "exact"] {
        let output = dir.join(format!("{form}.jhc"));
        let out = pnj2k([
            "transcode",
            path_str(&j2c),
            "-o",
            path_str(&output),
            "--layers",
            form,
            "--check",
        ]);
        assert_exit(&out, 0);
        assert!(
            stdout(&out).contains("check: the output decodes"),
            "{form}: {}",
            stdout(&out)
        );
        let out = pnj2k(["info", path_str(&output)]);
        assert_exit(&out, 0);
        let said = stdout(&out);
        assert!(
            said.contains(
                "  colour transform  no
"
            ),
            "{form}: {said}"
        );
    }
}

/// A lenient transcode repairs what a lenient decode works around and says
/// so: here a bit T.800 A.1.3 marks "x" set in COD's code-block width
/// byte, which the parse warns of and the output's headers, made again,
/// leave clear. `--check` decodes the output strictly and finds the
/// input's samples.
#[test]
fn a_damaged_header_transcodes_repaired() {
    let dir = scratch("transcode-repaired");
    let (input, j2c) = (dir.join("in.pgm"), dir.join("a.j2c"));
    write_pnm(&input, 64, 48, 1, &gradient(64, 48, 1));
    assert_exit(
        &pnj2k(["encode", path_str(&input), "-o", path_str(&j2c)]),
        0,
    );
    let mut bytes = std::fs::read(&j2c).unwrap();
    let cod = bytes.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
    bytes[cod + 10] |= 0x40;
    std::fs::write(&j2c, &bytes).unwrap();
    for form in ["one", "kept", "exact"] {
        let output = dir.join(format!("{form}.jhc"));
        let out = pnj2k([
            "transcode",
            path_str(&j2c),
            "-o",
            path_str(&output),
            "--layers",
            form,
            "--check",
        ]);
        assert_exit(&out, 0);
        assert!(
            stderr(&out).contains("warning: "),
            "{form}: {}",
            stderr(&out)
        );
        let said = stdout(&out);
        assert!(said.contains("repaired: marker segments"), "{form}: {said}");
        assert!(said.contains("check: the output decodes"), "{form}: {said}");
    }
}

/// `--strict` parses the input in strict mode, and so transcodes it
/// strictly, as `decode --strict` decodes it: a file with nothing to work
/// around transcodes to the bytes it does without it, and `--check` finds
/// the input's samples; a colour transform named for one component, which
/// a lenient transcode writes as none, and a prefix, which a lenient one
/// transcodes to the layers it holds whole, fail with exit code 1 and
/// write nothing.
#[test]
fn transcode_strict_refuses_what_a_strict_decode_refuses() {
    let dir = scratch("transcode-strict");
    let (input, j2c) = (dir.join("in.pgm"), dir.join("a.j2c"));
    let pixels: Vec<u8> = (0..128 * 128usize)
        .map(|i| (i * 31 % 251 + i / 128 % 5) as u8)
        .collect();
    write_pnm(&input, 128, 128, 1, &pixels);
    assert_exit(
        &pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--layers",
            "1000,all",
        ]),
        0,
    );
    let transcode = |from: &Path, name: &str, strict: bool| {
        let output = dir.join(name);
        let mut args = vec!["transcode", path_str(from), "-o", path_str(&output)];
        args.extend(["--layers", "kept", "--check"]);
        if strict {
            args.push("--strict");
        }
        (pnj2k(args), output)
    };
    let (out, lenient) = transcode(&j2c, "lenient.jhc", false);
    assert_exit(&out, 0);
    let (out, strict) = transcode(&j2c, "strict.jhc", true);
    assert_exit(&out, 0);
    assert_eq!(stderr(&out), "");
    assert!(
        stdout(&out).contains("check: the output decodes"),
        "{}",
        stdout(&out)
    );
    assert!(std::fs::read(&strict).unwrap() == std::fs::read(&lenient).unwrap());

    // COD's colour transform, over one component.
    let bytes = std::fs::read(&j2c).unwrap();
    assert!(bytes.len() > 4000, "{}", bytes.len());
    let mut mct = bytes.clone();
    let cod = mct.windows(2).position(|w| w == [0xFF, 0x52]).unwrap();
    assert_eq!(mct[cod + 8], 0, "COD's colour transform");
    mct[cod + 8] = 1;
    let mct_path = dir.join("mct.j2c");
    std::fs::write(&mct_path, &mct).unwrap();
    // The first layer whole, the second cut.
    let cut_path = dir.join("cut.j2c");
    std::fs::write(&cut_path, &bytes[..bytes.len() * 3 / 4]).unwrap();
    for (from, what) in [(&mct_path, "mct"), (&cut_path, "cut")] {
        let (out, _) = transcode(from, &format!("{what}-lenient.jhc"), false);
        assert_exit(&out, 0);
        let (out, output) = transcode(from, &format!("{what}-strict.jhc"), true);
        assert_exit(&out, 1);
        assert!(
            stderr(&out).contains("strict mode"),
            "{what}: {}",
            stderr(&out)
        );
        assert!(!output.exists(), "{what}: {}", output.display());
    }
}

#[test]
fn a_truncated_file_decodes_with_a_warning() {
    let dir = scratch("truncated");
    let (input, j2c, cut) = (dir.join("in.ppm"), dir.join("a.j2c"), dir.join("cut.j2c"));
    write_pnm(&input, 128, 128, 3, &gradient(128, 128, 3));
    assert_exit(
        &pnj2k(["encode", path_str(&input), "-o", path_str(&j2c)]),
        0,
    );
    let bytes = std::fs::read(&j2c).unwrap();
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();

    let output = dir.join("out.png");
    let out = pnj2k(["decode", path_str(&cut), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert!(stderr(&out).contains("warning: "), "{}", stderr(&out));
    assert!(stdout(&out).contains("the data held"), "{}", stdout(&out));
    let (w, h, channels, _, _) = read_png(&output);
    assert_eq!((w, h, channels), (128, 128, 3));

    let out = pnj2k(["info", path_str(&cut)]);
    assert_exit(&out, 0);
    assert!(stdout(&out).contains("  reach             partial"));

    // Strict mode refuses what lenient mode works around.
    let out = pnj2k([
        "decode",
        "--strict",
        path_str(&cut),
        "-o",
        path_str(&output),
    ]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("strict mode"), "{}", stderr(&out));
}

#[test]
fn garbage_fails_with_exit_code_1() {
    let dir = scratch("garbage");
    let garbage = dir.join("g.j2c");
    // Bytes from a fixed linear congruential sequence.
    let mut x = 12345u32;
    let bytes: Vec<u8> = (0..4096)
        .map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (x >> 16) as u8
        })
        .collect();
    std::fs::write(&garbage, &bytes).unwrap();

    let out = pnj2k([
        "decode",
        path_str(&garbage),
        "-o",
        path_str(&dir.join("o.png")),
    ]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("g.j2c: cannot parse: not a JPEG 2000"));
    assert_exit(&pnj2k(["info", path_str(&garbage)]), 1);
    let out = pnj2k([
        "encode",
        path_str(&garbage),
        "-o",
        path_str(&dir.join("o.j2c")),
    ]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("cannot read the image"));

    // A codestream whose main header is damaged fails cleanly too.
    let mut bytes = pnj2k_sample(&dir);
    // An image of no width.
    bytes[8..12].fill(0);
    let damaged = dir.join("damaged.j2c");
    std::fs::write(&damaged, &bytes).unwrap();
    let out = pnj2k([
        "decode",
        path_str(&damaged),
        "-o",
        path_str(&dir.join("d.png")),
    ]);
    assert_exit(&out, 1);
    assert!(stderr(&out).starts_with("error: "), "{}", stderr(&out));

    let missing = dir.join("missing.j2c");
    let out = pnj2k([
        "decode",
        path_str(&missing),
        "-o",
        path_str(&dir.join("m.png")),
    ]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("cannot read"));
}

/// A small codestream made by the tool.
fn pnj2k_sample(dir: &Path) -> Vec<u8> {
    let (input, j2c) = (dir.join("sample.pgm"), dir.join("sample.j2c"));
    write_pnm(&input, 16, 16, 1, &gradient(16, 16, 1));
    assert_exit(
        &pnj2k(["encode", path_str(&input), "-o", path_str(&j2c)]),
        0,
    );
    std::fs::read(&j2c).unwrap()
}

#[test]
fn bad_arguments_fail_with_exit_code_2() {
    let dir = scratch("usage");
    let j2c = dir.join("sample.j2c");
    pnj2k_sample(&dir);
    let input = dir.join("sample.pgm");
    let (j, i) = (path_str(&j2c), path_str(&input));
    let png = path_str(&dir.join("o.png")).to_owned();
    let png = png.as_str();
    for args in [
        &[][..],
        &["frobnicate"],
        &["info"],
        &["decode", j],
        &["decode", j, "-o", png, "--reduce", "x"],
        &["decode", j, "-o", png, "--format", "12"],
        &["decode", j, "-o", png, "--components", "2..1"],
        &["decode", j, "-o", "o.bmp"],
        &["decode", j, "-o", "o.ppm"],
        &["decode", j, "-o", png, "--reduce", "9"],
        &["decode", j, "-o", png, "--components", "3"],
        &["decode", j, "-o", png, "--threads", "0"],
        &["decode", j, "-o", png, "--threads", "many"],
        &["decode", j, "-o", png, "--fixed-point"],
        // 0 is every layer in C and none in Rust: neither is taken.
        &["decode", j, "-o", png, "--layers", "0"],
        &["encode", i, "-o", "o.j2c", "--threads", "0"],
        &["encode", i, "-o", "o.j2c", "--threads", "many"],
        &["encode", i, "-o", "o.j2c", "--rate", "0"],
        &["encode", i, "-o", "o.j2c", "--weighting", "far"],
        &["encode", i, "-o", "o.j2c", "--content", "paint"],
        &[
            "encode",
            i,
            "-o",
            "o.j2c",
            "--no-quality-cap",
            "--quality-cap",
            "1",
        ],
        &["encode", i, "-o", "o.j2c", "--resize", "0x10"],
        &["encode", i, "-o", "o.jpx"],
        &["encode", i, "-o", "o.j2c", "--colour", "srgb"],
        &["encode", i, "-o", "o.j2c", "--tiles", "0x8"],
        &["encode", i, "-o", "o.j2c", "--block-style", "fast"],
        &["encode", i, "-o", "o.j2c", "--precincts", "100x100"],
        &["encode", i, "-o", "o.j2c", "--layers", "lots"],
        &["encode", i, "-o", "o.j2c", "--poc", "0,0,1"],
        &["encode", i, "-o", "o.j2c", "--profile", "2"],
        &["encode", i, "-o", "o.j2c", "--levels", "40"],
        &[
            "encode",
            i,
            "-o",
            "o.j2c",
            "--roi",
            "0,0,4,4:0",
            "--roi",
            "4,4,4,4",
        ],
        &["encode", i, "-o", "o.j2c", "--ppm", "--ppt"],
        &["encode", "-o", "o.j2c"],
        &["info", j, "--frobnicate"],
    ] {
        let out = pnj2k(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        assert!(!stderr(&out).is_empty(), "{args:?}");
    }
}

/// A comment is written in Latin-9, its registered character set, and
/// held to what a comment marker segment holds in it; text Latin-9 does
/// not have is a usage error.
#[test]
fn a_comment_is_held_to_its_latin_9_length() {
    let dir = scratch("comment");
    let (input, j2c) = (dir.join("in.pgm"), dir.join("a.j2c"));
    write_pnm(&input, 16, 16, 1, &gradient(16, 16, 1));
    let encode = |comment: &str| {
        pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--comment",
            comment,
        ])
    };
    // 22,000 euro signs: 66,000 bytes of UTF-8, 22,000 of Latin-9.
    assert_exit(&encode(&"\u{20ac}".repeat(22_000)), 0);
    let out = pnj2k(["info", "--json", path_str(&j2c)]);
    assert_exit(&out, 0);
    let json = json::parse(&stdout(&out));
    let comment = &json.array()[0].get("comments").array()[0];
    assert_eq!(comment.get("length").num(), 22_000.0);
    let out = encode("\u{65e5}\u{672c}");
    assert_exit(&out, 2);
    assert!(stderr(&out).contains("8859-15"), "{}", stderr(&out));
}

#[test]
fn more_than_four_components_decode_one_image_each() {
    let dir = scratch("five");
    let (input, j2c) = (dir.join("in.pam"), dir.join("a.j2c"));
    let pixels = gradient(20, 12, 5);
    write_pam(&input, 20, 12, 5, &pixels);
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--lossless",
        "--content",
        "data",
    ]);
    assert_exit(&out, 0);

    let out = pnj2k([
        "decode",
        path_str(&j2c),
        "-o",
        path_str(&dir.join("out.png")),
    ]);
    assert_exit(&out, 0);
    for c in 0..5 {
        let (w, h, channels, depth, samples) = read_png(&dir.join(format!("out-{c}.png")));
        assert_eq!((w, h, channels, depth), (20, 12, 1, 8));
        let want: Vec<u8> = pixels.iter().skip(c).step_by(5).copied().collect();
        assert_eq!(samples, want, "component {c}");
    }

    // Four or fewer of them go to one image.
    let out = pnj2k([
        "decode",
        path_str(&j2c),
        "-o",
        path_str(&dir.join("two.pam")),
        "--components",
        "3..5",
    ]);
    assert_exit(&out, 0);
    let (_, _, channels, samples) = read_netpbm(&dir.join("two.pam"));
    assert_eq!(channels, 2);
    let want: Vec<u8> = pixels.chunks(5).flat_map(|p| [p[3], p[4]]).collect();
    assert_eq!(samples, want);
}

/// A decode into one image per component whose standard output's reader
/// has gone writes every image all the same, and succeeds: only its
/// reports have no one to read them.
#[test]
fn a_closed_standard_output_loses_no_component_image() {
    let dir = scratch("closed");
    let (input, j2c) = (dir.join("in.pam"), dir.join("a.j2c"));
    let pixels = gradient(20, 12, 6);
    write_pam(&input, 20, 12, 6, &pixels);
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--lossless",
        "--content",
        "data",
    ]);
    assert_exit(&out, 0);

    let mut child = Command::new(env!("CARGO_BIN_EXE_pnj2k"))
        .args([
            "decode",
            path_str(&j2c),
            "-o",
            path_str(&dir.join("out.png")),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("pnj2k runs");
    // The pipe's reader goes before the decode has anything to report.
    drop(child.stdout.take());
    let out = child.wait_with_output().expect("pnj2k ends");
    assert_exit(&out, 0);
    for c in 0..6 {
        let (w, h, channels, depth, samples) = read_png(&dir.join(format!("out-{c}.png")));
        assert_eq!((w, h, channels, depth), (20, 12, 1, 8));
        let want: Vec<u8> = pixels.iter().skip(c).step_by(6).copied().collect();
        assert_eq!(samples, want, "component {c}");
    }
}

#[test]
fn encode_prints_where_each_layer_ends() {
    let dir = scratch("layers");
    let (input, j2c) = (dir.join("in.png"), dir.join("a.j2c"));
    write_png(&input, 128, 96, 3, &gradient(128, 96, 3));
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--second-life",
        "--no-quality-cap",
    ]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    let bytes = std::fs::read(&j2c).unwrap();
    assert!(text.contains(&format!("{} bytes, 128x96, 3 components", bytes.len())));

    let ends: Vec<usize> = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("layer"))
        .skip(1)
        .map(|l| l.split_whitespace().nth(1).unwrap().parse().unwrap())
        .collect();
    assert!(ends.len() >= 3, "{text}");
    assert!(ends[0] <= 600, "{text}");
    assert!(ends.windows(2).all(|w| w[0] < w[1]), "{text}");
    // The last layer's packets end where the EOC marker begins.
    assert_eq!(*ends.last().unwrap(), bytes.len() - 2);

    // A prefix ending at a layer's end holds that layer whole, and one a
    // byte shorter does not.
    for (k, &end) in ends.iter().enumerate() {
        for (len, layers) in [(end, k + 1), (end - 1, k)] {
            let prefix = dir.join(format!("p{len}.j2c"));
            std::fs::write(&prefix, &bytes[..len]).unwrap();
            let out = pnj2k(["info", "--json", path_str(&prefix)]);
            assert_exit(&out, 0);
            let json = json::parse(&stdout(&out));
            let held = json.array()[0].get("reach").get("layers").array()[0].num();
            assert_eq!(held as usize, layers, "a prefix of {len} bytes");
        }
    }

    // info finds the same ends.
    let out = pnj2k(["info", "--json", "--layer-ends", path_str(&j2c)]);
    let json = json::parse(&stdout(&out));
    let found: Vec<usize> = json.array()[0]
        .get("layer_ends")
        .array()
        .iter()
        .map(|v| v.num() as usize)
        .collect();
    assert_eq!(found, ends);
}

#[test]
fn decode_writes_sixteen_bits_when_asked() {
    let dir = scratch("sixteen");
    let (input, j2c, output) = (dir.join("in.pgm"), dir.join("a.j2c"), dir.join("out.png"));
    let pixels = gradient(24, 16, 1);
    write_pnm(&input, 24, 16, 1, &pixels);
    assert_exit(
        &pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--lossless",
        ]),
        0,
    );
    let out = pnj2k([
        "decode",
        path_str(&j2c),
        "-o",
        path_str(&output),
        "--format",
        "16",
    ]);
    assert_exit(&out, 0);
    let (w, h, channels, depth, samples) = read_png(&output);
    assert_eq!((w, h, channels, depth), (24, 16, 1, 16));
    let wide: Vec<u16> = samples
        .chunks(2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .collect();
    let want: Vec<u16> = pixels.iter().map(|&v| u16::from(v) * 257).collect();
    assert_eq!(wide, want);

    // A 16-bit image encodes as a 16-bit component, and decodes back.
    let (b, again) = (dir.join("b.j2c"), dir.join("again.png"));
    let out = pnj2k([
        "encode",
        path_str(&output),
        "-o",
        path_str(&b),
        "--lossless",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("PNG, 1 channel, 16 bits"),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("24x16, 1 component, 5/3 wavelet"),
        "{}",
        stdout(&out)
    );
    let out = pnj2k(["decode", path_str(&b), "-o", path_str(&again)]);
    assert_exit(&out, 0);
    let (_, _, _, depth, back) = read_png(&again);
    assert_eq!((depth, back), (16, samples));
}

#[test]
fn info_and_decode_read_jp2_files() {
    let dir = scratch("jp2");
    let codestream = pnj2k_sample(&dir);
    let boxed = |kind: &[u8; 4], contents: &[u8]| {
        let mut b = (contents.len() as u32 + 8).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(contents);
        b
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&1u16.to_be_bytes());
    ihdr.extend_from_slice(&[7, 7, 0, 0]);
    let colr = [1, 0, 0, 0, 0, 0, 17];
    let mut header = boxed(b"ihdr", &ihdr);
    header.extend(boxed(b"colr", &colr));
    let mut file = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    file.extend(boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
    file.extend(boxed(b"jp2h", &header));
    file.extend(boxed(b"jp2c", &codestream));
    let jp2 = dir.join("a.jp2");
    std::fs::write(&jp2, &file).unwrap();

    let out = pnj2k(["info", path_str(&jp2)]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    assert!(text.contains("  container         JP2,"), "{text}");
    assert!(
        text.contains("  jp2 header        16x16, 1 component"),
        "{text}"
    );
    assert!(
        text.contains("    colour          enumerated 17 (greyscale)"),
        "{text}"
    );
    assert!(
        text.contains("  markers           SOC SIZ COD QCD SOT SOD EOC"),
        "{text}"
    );

    let out = pnj2k(["info", "--json", path_str(&jp2)]);
    let json = json::parse(&stdout(&out));
    let f = &json.array()[0];
    assert_eq!(f.get("container").str(), "jp2");
    assert_eq!(
        f.get("jp2").get("colour").array()[0].get("space").num(),
        17.0
    );

    let output = dir.join("out.pgm");
    assert_exit(
        &pnj2k(["decode", path_str(&jp2), "-o", path_str(&output)]),
        0,
    );
    let (w, h, channels, _) = read_netpbm(&output);
    assert_eq!((w, h, channels), (16, 16, 1));
}

/// `info` shows the image header's flags, the bits and the resolutions,
/// and marks colour specifications after the first ignored; `decode
/// --srgb` takes grey through a monochrome ICC profile.
#[test]
fn info_and_decode_read_jp2_colour() {
    let dir = scratch("jp2-colour");
    let codestream = pnj2k_sample(&dir);
    let boxed = |kind: &[u8; 4], contents: &[u8]| {
        let mut b = (contents.len() as u32 + 8).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(contents);
        b
    };
    // A monochrome input profile whose grey curve is the identity.
    let mut profile = vec![0u8; 128];
    profile[12..16].copy_from_slice(b"scnr");
    profile[16..20].copy_from_slice(b"GRAY");
    profile[20..24].copy_from_slice(b"XYZ ");
    profile.extend_from_slice(&1u32.to_be_bytes());
    profile.extend_from_slice(b"kTRC");
    profile.extend_from_slice(&144u32.to_be_bytes());
    profile.extend_from_slice(&12u32.to_be_bytes());
    profile.extend_from_slice(b"curv\0\0\0\0\0\0\0\0");
    let size = profile.len() as u32;
    profile[..4].copy_from_slice(&size.to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&1u16.to_be_bytes());
    ihdr.extend_from_slice(&[7, 7, 1, 1]);
    let mut header = boxed(b"ihdr", &ihdr);
    header.extend(boxed(b"colr", &[&[2, 0, 0][..], &profile].concat()));
    header.extend(boxed(b"colr", &[1, 0, 0, 0, 0, 0, 17]));
    let resd = [0x0E, 0xC4, 0, 1, 0x0E, 0xC4, 0, 1, 0, 0];
    header.extend(boxed(b"res ", &boxed(b"resd", &resd)));
    let mut file = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    file.extend(boxed(b"ftyp", b"jp2 \0\0\0\0jp2 "));
    file.extend(boxed(b"jp2h", &header));
    file.extend(boxed(b"jp2c", &codestream));
    let jp2 = dir.join("icc.jp2");
    std::fs::write(&jp2, &file).unwrap();

    let out = pnj2k(["info", path_str(&jp2)]);
    assert_exit(&out, 0);
    let text = stdout(&out);
    for want in [
        "    bits            8 unsigned",
        "    colour space    unknown (UnkC)",
        "    rights          intellectual property box (IPR)",
        "    colour          ICC profile, 156 bytes",
        "    colour          enumerated 17 (greyscale), ignored",
        "    display         3780 by 3780 grid points per metre",
    ] {
        assert!(text.contains(want), "{want:?} in {text}");
    }
    let out = pnj2k(["info", "--json", path_str(&jp2)]);
    let json = json::parse(&stdout(&out));
    let h = json.array()[0].get("jp2");
    assert_eq!(h.get("bits_per_component").num(), 7.0);
    assert_eq!(h.get("colourspace_unknown"), &json::Value::Bool(true));
    assert_eq!(h.get("capture_resolution"), &json::Value::Null);
    assert_eq!(h.get("display_resolution").get("vertical").num(), 3780.0);

    let (plain, srgb) = (dir.join("plain.pgm"), dir.join("srgb.pgm"));
    assert_exit(
        &pnj2k(["decode", path_str(&jp2), "-o", path_str(&plain)]),
        0,
    );
    let args = ["decode", path_str(&jp2), "--srgb", "-o", path_str(&srgb)];
    assert_exit(&pnj2k(args), 0);
    let (_, _, _, grey) = read_netpbm(&plain);
    let (w, h, channels, converted) = read_netpbm(&srgb);
    assert_eq!((w, h, channels), (16, 16, 1));
    for (&v, &got) in grey.iter().zip(&converted) {
        let linear = f64::from(v) / 255.0;
        let encoded = if linear <= 0.003_130_8 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        assert_eq!(f64::from(got), (encoded * 255.0).round(), "{v}");
    }
    // sRGB converts the channels, which --components turns off.
    let args = ["decode", path_str(&jp2), "--srgb", "--components", "0"];
    assert_exit(&pnj2k(args.iter().chain(&["-o", path_str(&srgb)])), 2);
}

/// Just enough JSON to check `info --json`: it refuses anything malformed.
mod json {
    #[derive(Debug, PartialEq)]
    pub(crate) enum Value {
        Null,
        Bool(bool),
        Number(f64),
        String(String),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    impl Value {
        pub(crate) fn get(&self, key: &str) -> &Value {
            match self {
                Value::Object(fields) => fields
                    .iter()
                    .find(|(k, _)| k == key)
                    .map_or_else(|| panic!("no key {key:?}"), |(_, v)| v),
                _ => panic!("not an object: {self:?}"),
            }
        }

        pub(crate) fn array(&self) -> &[Value] {
            match self {
                Value::Array(items) => items,
                _ => panic!("not an array: {self:?}"),
            }
        }

        pub(crate) fn str(&self) -> &str {
            match self {
                Value::String(s) => s,
                _ => panic!("not a string: {self:?}"),
            }
        }

        pub(crate) fn num(&self) -> f64 {
            match self {
                Value::Number(n) => *n,
                _ => panic!("not a number: {self:?}"),
            }
        }
    }

    pub(crate) fn parse(text: &str) -> Value {
        let mut p = Parser {
            s: text.as_bytes(),
            i: 0,
        };
        let v = p.value();
        p.space();
        assert_eq!(p.i, p.s.len(), "text after the JSON value");
        v
    }

    struct Parser<'a> {
        s: &'a [u8],
        i: usize,
    }

    impl Parser<'_> {
        fn space(&mut self) {
            while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
                self.i += 1;
            }
        }

        fn eat(&mut self, c: u8) {
            self.space();
            assert_eq!(
                self.s.get(self.i),
                Some(&c),
                "expected {:?} at {}",
                c as char,
                self.i
            );
            self.i += 1;
        }

        fn peek(&mut self) -> u8 {
            self.space();
            *self.s.get(self.i).expect("more JSON")
        }

        fn value(&mut self) -> Value {
            match self.peek() {
                b'{' => {
                    self.eat(b'{');
                    let mut fields = Vec::new();
                    if self.peek() == b'}' {
                        self.eat(b'}');
                        return Value::Object(fields);
                    }
                    loop {
                        let key = self.string();
                        self.eat(b':');
                        fields.push((key, self.value()));
                        if self.peek() == b',' {
                            self.eat(b',');
                        } else {
                            self.eat(b'}');
                            return Value::Object(fields);
                        }
                    }
                }
                b'[' => {
                    self.eat(b'[');
                    let mut items = Vec::new();
                    if self.peek() == b']' {
                        self.eat(b']');
                        return Value::Array(items);
                    }
                    loop {
                        items.push(self.value());
                        if self.peek() == b',' {
                            self.eat(b',');
                        } else {
                            self.eat(b']');
                            return Value::Array(items);
                        }
                    }
                }
                b'"' => Value::String(self.string()),
                b't' => self.word("true", Value::Bool(true)),
                b'f' => self.word("false", Value::Bool(false)),
                b'n' => self.word("null", Value::Null),
                _ => {
                    let start = self.i;
                    while self
                        .s
                        .get(self.i)
                        .is_some_and(|c| c.is_ascii_digit() || b"-+.eE".contains(c))
                    {
                        self.i += 1;
                    }
                    let text = std::str::from_utf8(&self.s[start..self.i]).unwrap();
                    Value::Number(text.parse().expect("a number"))
                }
            }
        }

        fn word(&mut self, w: &str, v: Value) -> Value {
            assert!(self.s[self.i..].starts_with(w.as_bytes()), "expected {w}");
            self.i += w.len();
            v
        }

        fn string(&mut self) -> String {
            self.eat(b'"');
            let mut out = Vec::new();
            loop {
                let c = *self.s.get(self.i).expect("an unterminated string");
                self.i += 1;
                match c {
                    b'"' => return String::from_utf8(out).expect("UTF-8"),
                    b'\\' => {
                        let e = self.s[self.i];
                        self.i += 1;
                        match e {
                            b'"' | b'\\' | b'/' => out.push(e),
                            b'n' => out.push(b'\n'),
                            b'r' => out.push(b'\r'),
                            b't' => out.push(b'\t'),
                            b'b' => out.push(8),
                            b'f' => out.push(12),
                            b'u' => {
                                let hex = std::str::from_utf8(&self.s[self.i..self.i + 4]).unwrap();
                                let c = char::from_u32(u32::from_str_radix(hex, 16).unwrap())
                                    .expect("a scalar value");
                                self.i += 4;
                                out.extend_from_slice(c.to_string().as_bytes());
                            }
                            _ => panic!("a bad escape"),
                        }
                    }
                    c if c < 0x20 => panic!("a control character in a string"),
                    c => out.push(c),
                }
            }
        }
    }
}

#[test]
fn encode_takes_codestream_options() {
    let dir = scratch("options");
    let (input, j2c, output) = (dir.join("in.ppm"), dir.join("a.j2c"), dir.join("out.ppm"));
    let pixels = gradient(70, 50, 3);
    write_pnm(&input, 70, 50, 3, &pixels);
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--lossless",
        "--tiles",
        "32x32",
        "--tile-parts",
        "layer",
        "--levels",
        "2",
        "--blocks",
        "16x32",
        "--block-style",
        "termall,segmark",
        "--precincts",
        "64x64,32x32",
        "--progression",
        "rpcl",
        "--layers",
        "bpp:1,all",
        "--sop",
        "--eph",
        "--tlm",
        "--plt",
        "--roi",
        "10,10,20,20",
        "--comment",
        "one",
        "--comment",
        "two",
    ]);
    assert_exit(&out, 0);
    let out = pnj2k(["info", "--json", path_str(&j2c)]);
    assert_exit(&out, 0);
    let json = json::parse(&stdout(&out));
    let f = &json.array()[0];
    assert_eq!(f.get("progression").str(), "RPCL");
    assert_eq!(f.get("layers").num(), 2.0);
    assert_eq!(f.get("comments").array().len(), 2);
    // The last size listed is the lowest resolution's, and the first
    // repeats for those above the list, as the help says.
    let precincts: Vec<Vec<f64>> = f
        .get("precincts")
        .array()
        .iter()
        .map(|p| p.array().iter().map(json::Value::num).collect())
        .collect();
    assert_eq!(precincts, [[32.0, 32.0], [64.0, 64.0], [64.0, 64.0]]);
    let text = stdout(&pnj2k(["info", path_str(&j2c)]));
    for want in ["SOP", "EPH", "TLM", "PLT", "RGN", "6 of 32x32", "16x32"] {
        assert!(text.contains(want), "{want} missing from:\n{text}");
    }
    let out = pnj2k(["decode", path_str(&j2c), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert_eq!(read_netpbm(&output), (70, 50, 3, pixels));
}

/// `--guard-bits` takes 0 to 7, as its help says: what a quantisation
/// marker segment holds.
#[test]
fn guard_bits_run_from_0_to_7() {
    let dir = scratch("guard-bits");
    let (input, j2c) = (dir.join("in.pgm"), dir.join("a.j2c"));
    write_pnm(&input, 16, 16, 1, &gradient(16, 16, 1));
    let encode = |bits: &str| {
        pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--guard-bits",
            bits,
        ])
    };
    for (bits, fewest) in [("0", 0.0), ("7", 7.0)] {
        assert_exit(&encode(bits), 0);
        let out = pnj2k(["info", "--json", path_str(&j2c)]);
        assert_exit(&out, 0);
        let json = json::parse(&stdout(&out));
        let written = json.array()[0].get("quantisation").get("guard_bits").num();
        assert!((fewest..=7.0).contains(&written), "{bits}: {written}");
    }
    let out = encode("8");
    assert_exit(&out, 2);
    assert!(
        stderr(&out).contains("0 to 7 guard bits"),
        "{}",
        stderr(&out)
    );
    let help = stdout(&pnj2k(["encode", "--help"]));
    assert!(help.contains("The fewest guard bits, 0 to 7"), "{help}");
}

/// A bit rate is of the image as coded: after `--resize`, its area.
#[test]
fn bit_rates_count_the_resized_image() {
    let dir = scratch("bpp-resize");
    let (input, j2c) = (dir.join("in.png"), dir.join("a.j2c"));
    // Noise, which no target reaches before it runs out of bytes.
    let noise: Vec<u8> = (0..128 * 128 * 3u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    write_png(&input, 128, 128, 3, &noise);
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--resize",
        "64x64",
        "--layers",
        "bpp:1",
    ]);
    assert_exit(&out, 0);
    // One bit a pixel of 64x64 is 512 bytes; of the 128x128 input, 2048.
    let len = std::fs::metadata(&j2c).unwrap().len();
    assert!(len <= 512, "{len} bytes");
}

/// An origin, even the grid's own, leaves resizing and alpha handling to
/// 8-bit images as they are without one.
#[test]
fn an_origin_keeps_resizing_and_alpha_handling() {
    let dir = scratch("origin-resize");
    let input = dir.join("in.png");
    write_png(&input, 64, 48, 4, &gradient(64, 48, 4));
    for origin in ["0,0", "10,20"] {
        let (j2c, output) = (dir.join("a.j2c"), dir.join("out.png"));
        let out = pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--origin",
            origin,
            "--resize",
            "32x24",
            "--fill-transparent",
        ]);
        assert_exit(&out, 0);
        let out = pnj2k(["decode", path_str(&j2c), "-o", path_str(&output)]);
        assert_exit(&out, 0);
        let (w, h, channels, ..) = read_png(&output);
        assert_eq!((w, h, channels), (32, 24, 4), "--origin {origin}");
    }
}

/// Tiles given no start take the image's origin, so that the first tile
/// reaches into an image placed away from the grid's origin.
#[test]
fn tiles_start_at_the_origin_by_default() {
    let dir = scratch("tiles-origin");
    let (input, j2c, output) = (dir.join("in.pgm"), dir.join("a.j2c"), dir.join("out.pgm"));
    let pixels = gradient(100, 80, 1);
    write_pnm(&input, 100, 80, 1, &pixels);
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&j2c),
        "--lossless",
        "--origin",
        "100,100",
        "--tiles",
        "64x64",
        "--levels",
        "0",
    ]);
    assert_exit(&out, 0);
    let out = pnj2k(["decode", path_str(&j2c), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert_eq!(read_netpbm(&output), (100, 80, 1, pixels));
}

#[test]
fn encode_writes_jp2_files() {
    let dir = scratch("jp2_out");
    let (input, jp2) = (dir.join("in.pgm"), dir.join("a.jp2"));
    write_pnm(&input, 20, 16, 1, &gradient(20, 16, 1));
    let out = pnj2k(["encode", path_str(&input), "-o", path_str(&jp2)]);
    assert_exit(&out, 0);
    assert!(stdout(&out).contains("JP2, 20x16"), "{}", stdout(&out));
    let out = pnj2k(["info", "--json", path_str(&jp2)]);
    let json = json::parse(&stdout(&out));
    assert_eq!(json.array()[0].get("container").str(), "jp2");
    // --jp2 makes one whatever the extension.
    let other = dir.join("b.j2c");
    let out = pnj2k([
        "encode",
        path_str(&input),
        "-o",
        path_str(&other),
        "--jp2",
        "--colour",
        "grey",
    ]);
    assert_exit(&out, 0);
    assert!(
        std::fs::read(&other)
            .unwrap()
            .starts_with(b"\0\0\0\x0cjP  ")
    );
}

/// The kind and association of each channel definition of the JP2 or JPH
/// file at `path`, as `info --json` gives them.
fn channel_definitions(path: &Path) -> Vec<(f64, f64)> {
    let out = pnj2k(["info", "--json", path_str(path)]);
    assert_exit(&out, 0);
    let json = json::parse(&stdout(&out));
    json.array()[0]
        .get("jp2")
        .get("channels")
        .array()
        .iter()
        .map(|d| (d.get("kind").num(), d.get("association").num()))
        .collect()
}

/// The alpha of a PNG or PAM image, the second channel of two or the
/// fourth of four, goes into a JP2 or JPH file defined as opacity of the
/// whole image (T.800 Table I.16), which the encoder takes it for; `--alpha`
/// says premultiplied or unspecified instead, and is a usage error for an
/// image of three channels or a codestream. `info` and `decode` say what
/// such a channel is: `decode` warns where it writes premultiplied
/// opacity as an alpha that is not.
#[test]
fn an_alpha_is_written_as_opacity_unless_alpha_says_otherwise() {
    let dir = scratch("alpha");
    let (rgba, grey) = (dir.join("rgba.png"), dir.join("ga.pam"));
    write_png(&rgba, 24, 16, 4, &gradient(24, 16, 4));
    let mut ga = gradient(24, 16, 4);
    ga = ga.chunks(4).flat_map(|p| [p[0], p[3]]).collect();
    write_pam(&grey, 24, 16, 2, &ga);
    for (input, last) in [(&rgba, 3.0), (&grey, 1.0)] {
        for name in ["a.jp2", "a.jph"] {
            let output = dir.join(name);
            let out = pnj2k(["encode", path_str(input), "-o", path_str(&output)]);
            assert_exit(&out, 0);
            let defs = channel_definitions(&output);
            assert_eq!(defs.last(), Some(&(1.0, 0.0)), "{name}: {defs:?}");
            assert_eq!(defs.len(), last as usize + 1);
        }
    }
    let output = dir.join("p.jp2");
    let out = pnj2k([
        "encode",
        path_str(&rgba),
        "-o",
        path_str(&output),
        "--alpha",
        "premultiplied",
    ]);
    assert_exit(&out, 0);
    assert_eq!(channel_definitions(&output)[3], (2.0, 0.0));
    let out = pnj2k(["info", path_str(&output)]);
    assert!(
        stdout(&out).contains("    channel 3       premultiplied opacity of the whole image\n"),
        "{}",
        stdout(&out)
    );
    let png = dir.join("p.png");
    let out = pnj2k(["decode", path_str(&output), "-o", path_str(&png)]);
    assert_exit(&out, 0);
    assert!(
        stderr(&out).contains("channel 3 is premultiplied opacity"),
        "{}",
        stderr(&out)
    );
    let straight = dir.join("s.jp2");
    assert_exit(
        &pnj2k(["encode", path_str(&rgba), "-o", path_str(&straight)]),
        0,
    );
    let out = pnj2k(["decode", path_str(&straight), "-o", path_str(&png)]);
    assert_exit(&out, 0);
    assert!(!stderr(&out).contains("premultiplied"), "{}", stderr(&out));
    let output = dir.join("u.jp2");
    let out = pnj2k([
        "encode",
        path_str(&rgba),
        "-o",
        path_str(&output),
        "--alpha",
        "unspecified",
    ]);
    assert_exit(&out, 0);
    assert_eq!(channel_definitions(&output)[3], (65535.0, 65535.0));
    let rgb = dir.join("rgb.png");
    write_png(&rgb, 24, 16, 3, &gradient(24, 16, 3));
    for (input, name) in [(&rgb, "b.jp2"), (&rgba, "b.j2c")] {
        let output = dir.join(name);
        let out = pnj2k([
            "encode",
            path_str(input),
            "-o",
            path_str(&output),
            "--alpha",
            "opacity",
        ]);
        assert_exit(&out, 2);
        assert!(!output.exists(), "{name}");
    }
}

/// A PNG whose colour may not be sRGB's, here of a gamma of 1, is written
/// to a JP2 file that names sRGB, the default, and says its colour space
/// is unknown (UnkC), with a warning; `--colour` naming a space, or a PNG
/// of sRGB's own gamma, leaves it known.
#[test]
fn a_png_of_another_colour_space_is_marked_unknown() {
    let dir = scratch("unkc");
    let pixels = gradient(16, 16, 3);
    let write = |path: &Path, gamma: f32| {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, 16, 16);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_gamma(png::ScaledFloat::new(gamma));
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    let (linear, srgb) = (dir.join("linear.png"), dir.join("srgb.png"));
    write(&linear, 1.0);
    write(&srgb, 1.0 / 2.2);
    let unknown = |path: &Path| {
        let out = pnj2k(["info", "--json", path_str(path)]);
        assert_exit(&out, 0);
        let json = json::parse(&stdout(&out));
        json.array()[0].get("jp2").get("colourspace_unknown") == &json::Value::Bool(true)
    };
    let output = dir.join("a.jp2");
    let out = pnj2k(["encode", path_str(&linear), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert!(
        stderr(&out).contains("its gamma is not sRGB's"),
        "{}",
        stderr(&out)
    );
    assert!(unknown(&output));
    let out = pnj2k([
        "encode",
        path_str(&linear),
        "-o",
        path_str(&output),
        "--colour",
        "srgb",
    ]);
    assert_exit(&out, 0);
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
    assert!(!unknown(&output));
    let out = pnj2k(["encode", path_str(&srgb), "-o", path_str(&output)]);
    assert_exit(&out, 0);
    assert!(!unknown(&output));
}

/// An output that names an input file, however spelt, is a usage error
/// before anything is written, and the input is left as it was: `encode`
/// over its image, `transcode` over its codestream, `decode` over its file
/// as the output or as one of the images numbered by component.
#[test]
fn an_output_that_is_an_input_is_refused() {
    let dir = scratch("same");
    let image = dir.join("same.pgm");
    write_pnm(&image, 20, 16, 1, &gradient(20, 16, 1));
    let kept = std::fs::read(&image).unwrap();
    let respelt = dir.join(".").join("same.pgm");
    for output in [&image, &respelt] {
        let out = pnj2k(["encode", path_str(&image), "-o", path_str(output)]);
        assert_exit(&out, 2);
        assert!(
            stderr(&out).contains("the output is the input"),
            "{}",
            stderr(&out)
        );
        assert_eq!(std::fs::read(&image).unwrap(), kept);
    }
    let codestream = dir.join("same.jhc");
    assert_exit(
        &pnj2k([
            "encode",
            path_str(&image),
            "-o",
            path_str(&dir.join("a.j2c")),
        ]),
        0,
    );
    std::fs::copy(dir.join("a.j2c"), &codestream).unwrap();
    let kept = std::fs::read(&codestream).unwrap();
    let out = pnj2k([
        "transcode",
        path_str(&codestream),
        "-o",
        path_str(&codestream),
    ]);
    assert_exit(&out, 2);
    assert_eq!(std::fs::read(&codestream).unwrap(), kept);
    let named_png = dir.join("x.png");
    std::fs::copy(dir.join("a.j2c"), &named_png).unwrap();
    let out = pnj2k(["decode", path_str(&named_png), "-o", path_str(&named_png)]);
    assert_exit(&out, 2);
    assert_eq!(std::fs::read(&named_png).unwrap(), kept);
    // Five components go one image each, the second of them the input.
    let pam = dir.join("five.pam");
    write_pam(&pam, 8, 8, 5, &gradient(8, 8, 5));
    let second = dir.join("o-1.png");
    assert_exit(
        &pnj2k(["encode", path_str(&pam), "-o", path_str(&second)]),
        0,
    );
    let kept = std::fs::read(&second).unwrap();
    let out = pnj2k([
        "decode",
        path_str(&second),
        "-o",
        path_str(&dir.join("o.png")),
    ]);
    assert_exit(&out, 2);
    assert_eq!(std::fs::read(&second).unwrap(), kept);
    assert!(!dir.join("o-0.png").exists());
}

/// Writes a big-endian PGX file of one component.
fn write_pgx(path: &Path, w: u32, h: u32, depth: u32, signed: bool, samples: &[i32]) {
    let sign = if signed { '-' } else { '+' };
    let mut data = format!("PG ML {sign} {depth} {w} {h}\n").into_bytes();
    for &v in samples {
        if depth <= 8 {
            data.push(v as u8);
        } else {
            data.extend_from_slice(&(v as u16).to_be_bytes());
        }
    }
    std::fs::write(path, data).unwrap();
}

#[test]
fn encode_reads_pgx_components() {
    let dir = scratch("pgx");
    let (a, b, j2c) = (dir.join("a.pgx"), dir.join("b.pgx"), dir.join("out.j2c"));
    let first: Vec<i32> = (0..30 * 20).map(|i| i * 7 % 4096).collect();
    let second: Vec<i32> = (0..15 * 10).map(|i| i * 11 % 512 - 256).collect();
    write_pgx(&a, 30, 20, 12, false, &first);
    write_pgx(&b, 15, 10, 9, true, &second);
    let out = pnj2k([
        "encode",
        "--component",
        path_str(&a),
        "--component",
        path_str(&b),
        "-o",
        path_str(&j2c),
        "--lossless",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("2 PGX components: 30x20"),
        "{}",
        stdout(&out)
    );
    let bytes = std::fs::read(&j2c).unwrap();
    let cs = pnj2k::Codestream::parse(&bytes, pnj2k::Mode::Strict).unwrap();
    let comps = cs.components();
    assert_eq!((comps[0].precision, comps[0].signed), (12, false));
    assert_eq!(
        (comps[1].precision, comps[1].signed, comps[1].dx),
        (9, true, 2)
    );
    let planes = pnj2k::Decoder::new()
        .decode_planes(&cs, &bytes, &pnj2k::DecodeRequest::new())
        .unwrap();
    let p = &planes.planes()[1];
    for (i, &v) in second.iter().enumerate() {
        let i = i as u32;
        assert_eq!(p.get(i % 15, i / 15), i64::from(v), "sample {i}");
    }
    // A component no subsampling fits.
    let c = dir.join("c.pgx");
    write_pgx(&c, 7, 20, 8, false, &[0; 140]);
    let out = pnj2k([
        "encode",
        "--component",
        path_str(&a),
        "--component",
        path_str(&c),
        "-o",
        path_str(&j2c),
    ]);
    assert_exit(&out, 2);
    // An origin that runs the components past the reference grid's end.
    let out = pnj2k([
        "encode",
        "--component",
        path_str(&a),
        "--component",
        path_str(&b),
        "--origin",
        "4294967295,0",
        "-o",
        path_str(&j2c),
    ]);
    assert_exit(&out, 2);
}

/// A PNG of fewer bits a sample expands past what its compressed size
/// bounds, so the bound is on its scanlines as the file holds them: a
/// 4096 x 4096 one-bit greyscale PNG of a few kilobytes encodes. A side
/// past what the encoder takes is refused before the image is read.
/// `--interpolate` blends a subsampled component's samples where
/// `--upsample` repeats them.
#[test]
fn decode_interpolates_what_upsample_repeats() {
    let dir = scratch("interpolate");
    let (a, b, j2c) = (dir.join("a.pgx"), dir.join("b.pgx"), dir.join("out.j2c"));
    write_pgx(&a, 4, 4, 8, false, &[0; 16]);
    write_pgx(&b, 2, 2, 8, false, &[0, 100, 0, 100]);
    let out = pnj2k([
        "encode",
        "--component",
        path_str(&a),
        "--component",
        path_str(&b),
        "-o",
        path_str(&j2c),
        "--lossless",
    ]);
    assert_exit(&out, 0);
    let pam = dir.join("out.pam");
    for (flags, row) in [
        (&["--upsample"][..], [0, 0, 100, 100]),
        (&["--upsample", "--interpolate"], [0, 50, 100, 100]),
    ] {
        let args = ["decode", path_str(&j2c), "-o", path_str(&pam)];
        assert_exit(&pnj2k(args.iter().chain(flags)), 0);
        let (w, h, channels, samples) = read_netpbm(&pam);
        assert_eq!((w, h, channels), (4, 4, 2));
        // The first row's second channel.
        assert_eq!([samples[1], samples[3], samples[5], samples[7]], row);
    }
}

#[test]
fn encode_reads_one_bit_pngs_and_refuses_sides_past_the_encoders() {
    let dir = scratch("onebit");
    let one_bit = |path: &Path, side: u32| {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, side, side);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::One);
        let mut writer = encoder.write_header().unwrap();
        let row = (side as usize).div_ceil(8);
        let pixels: Vec<u8> = (0..row * side as usize)
            .map(|i| u8::from(i % 7 == 0) * 0xAA)
            .collect();
        writer.write_image_data(&pixels).unwrap();
        writer.finish().unwrap();
        std::fs::write(path, bytes).unwrap();
    };
    let (png, j2c) = (dir.join("one.png"), dir.join("one.j2c"));
    one_bit(&png, 4096);
    assert_exit(&pnj2k(["encode", path_str(&png), "-o", path_str(&j2c)]), 0);
    let big = dir.join("big.png");
    one_bit(&big, 40_000);
    let out = pnj2k(["encode", path_str(&big), "-o", path_str(&j2c)]);
    assert_exit(&out, 1);
    assert!(stderr(&out).contains("32768"), "{}", stderr(&out));
}

/// `bench` times every codestream of a folder, by size, with prefixes,
/// and says what the machine was doing; JSON or text.
#[test]
fn bench_times_a_folder_of_codestreams() {
    let dir = scratch("bench");
    let input = dir.join("in.png");
    for (name, width, height, channels) in [("a", 64, 48, 3), ("b", 33, 20, 4), ("c", 128, 128, 1)]
    {
        let pixels = gradient(width, height, channels);
        write_png(&input, width, height, channels, &pixels);
        let j2c = dir.join(format!("{name}.j2c"));
        let out = pnj2k([
            "encode",
            path_str(&input),
            "-o",
            path_str(&j2c),
            "--second-life",
        ]);
        assert_exit(&out, 0);
    }
    std::fs::write(dir.join("notes.txt"), "not a codestream").unwrap();
    let out = pnj2k([
        "bench",
        path_str(&dir),
        "--runs",
        "1",
        "--cpu",
        "none",
        "--decode",
        "--encode",
        "--prefixes",
        "600,50%,layers",
        "--json",
    ]);
    assert_exit(&out, 0);
    let json = stdout(&out);
    for field in [
        "\"machine\"",
        "\"power\"",
        "\"load_before\"",
        "\"pinning\": \"not pinned\"",
        "\"classes\"",
        "\"decode_mp_s\"",
        "\"encode_mp_s\"",
        "\"prefix\": \"50%\"",
        "\"prefix\": \"layer 1\"",
    ] {
        assert!(json.contains(field), "{field} in {json}");
    }
    assert_eq!(json.matches("\"path\"").count(), 3, "{json}");
    let out = pnj2k([
        "bench",
        path_str(&dir),
        "--runs",
        "1",
        "--cpu",
        "none",
        "--decode",
    ]);
    assert_exit(&out, 0);
    assert!(
        stdout(&out).contains("Megapixels a second"),
        "{}",
        stdout(&out)
    );
    let out = pnj2k(["bench", path_str(&dir), "--prefixes", "0%"]);
    assert_exit(&out, 2);
    let out = pnj2k(["bench", path_str(&dir), "--cpu", "100000"]);
    assert_exit(&out, 2);
}

/// `bench` of `paths`, each decode timed once, as JSON.
fn bench_json(paths: &[&Path]) -> Output {
    let mut args = vec!["bench"];
    args.extend(paths.iter().map(|p| path_str(p)));
    args.extend(["--runs", "1", "--cpu", "none", "--decode", "--json"]);
    pnj2k(args)
}

/// Encodes a small texture at `path`.
fn small_texture(path: &Path) {
    let input = path.with_extension("png");
    write_png(&input, 32, 32, 3, &gradient(32, 32, 3));
    let args = ["encode", path_str(&input), "-o", path_str(path)];
    assert_exit(&pnj2k(args), 0);
    std::fs::remove_file(input).unwrap();
}

/// `bench` times the files it can, then exits as its failures say: 1 where
/// a file could not be read or decoded, and 2 where the request does not
/// fit the images. Each failure is in the report and on standard error.
#[test]
fn bench_exits_with_its_files_failures() {
    let dir = scratch("bench-failures");
    let (good, bad) = (dir.join("good.j2c"), dir.join("bad.j2c"));
    small_texture(&good);
    std::fs::write(&bad, "not a codestream").unwrap();
    let gone = dir.join("gone.j2c");
    let out = bench_json(&[&bad, &gone, &good]);
    assert_exit(&out, 1);
    let json = stdout(&out);
    assert_eq!(json.matches("\"path\"").count(), 3, "{json}");
    assert_eq!(json.matches("\"error\"").count(), 2, "{json}");
    assert_eq!(json.matches("\"decode_ms\": null").count(), 2, "{json}");
    for failed in [&bad, &gone] {
        let message = format!("error: {}: ", path_str(failed));
        assert!(stderr(&out).contains(&message), "{}", stderr(&out));
    }
    let reduced = |paths: &[&Path]| {
        let mut args = vec!["bench", "--reduce", "30", "--cpu", "none"];
        args.extend(paths.iter().map(|p| path_str(p)));
        pnj2k(args)
    };
    let out = reduced(&[&good]);
    assert_exit(&out, 2);
    assert!(
        stdout(&out).contains("1 read, 1 failed"),
        "{}",
        stdout(&out)
    );
    assert_exit(&reduced(&[&good, &bad]), 1);
}

/// Makes `link` a link to the folder `to`: on Windows a junction, which
/// takes no privilege.
fn link_folder(to: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
    #[cfg(windows)]
    {
        let args = ["/C", "mklink", "/J", path_str(link), path_str(to)];
        let out = Command::new("cmd").args(args).output().unwrap();
        assert_exit(&out, 0);
    }
}

/// Makes `link` a link to the file `to`, where the system lets it: Windows
/// asks for a privilege.
fn link_file(to: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(to, link).is_ok();
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(to, link).is_ok();
}

/// `bench` follows no link in a folder it searches, so that one that leads
/// back up is no loop and none leads out of the folder; but a path given
/// may be a link.
#[test]
fn bench_follows_no_link_in_a_folder() {
    let dir = scratch("bench-links");
    let (inside, outside) = (dir.join("inside"), dir.join("outside"));
    let deep = inside.join("deep");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    small_texture(&deep.join("a.j2c"));
    small_texture(&outside.join("b.j2c"));
    link_folder(&inside, &deep.join("up"));
    link_folder(&outside, &inside.join("out"));
    link_file(&outside.join("b.j2c"), &inside.join("c.j2c"));
    let given = dir.join("given");
    link_folder(&inside, &given);
    for folder in [&inside, &given] {
        let out = bench_json(&[folder]);
        assert_exit(&out, 0);
        let json = stdout(&out);
        assert_eq!(json.matches("\"path\"").count(), 1, "{json}");
        assert!(json.contains("a.j2c"), "{json}");
    }
}

/// `bench` decodes the first four components of an image of more, and
/// reports it with the images of four channels.
#[test]
fn bench_reports_the_channels_it_decodes() {
    let dir = scratch("bench-channels");
    let (input, j2c) = (dir.join("in.pam"), dir.join("five.j2c"));
    write_pam(&input, 32, 32, 5, &gradient(32, 32, 5));
    let args = ["encode", path_str(&input), "-o", path_str(&j2c)];
    assert_exit(&pnj2k(args), 0);
    let out = bench_json(&[&dir]);
    assert_exit(&out, 0);
    let json = stdout(&out);
    // The file's, and its class's.
    assert_eq!(json.matches("\"channels\": 4").count(), 2, "{json}");
    assert!(!json.contains("\"channels\": 5"), "{json}");
}
