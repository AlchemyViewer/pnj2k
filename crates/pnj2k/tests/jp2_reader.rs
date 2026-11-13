//! ITU-T T.803 Annex G, the JP2 reader test: the nine JP2 files decoded at
//! full resolution, upsampled and converted to sRGB, each compared with its
//! reference image within Table G.1's peak error of 4.
//!
//! The files and references are fetched by `cargo xtask conformance`;
//! `PNJ2K_CONFORMANCE` names the directory. The references are 8-bit RGB
//! TIFF images, uncompressed or LZW-compressed with the horizontal
//! predictor, read by the small reader below; a greyscale decode is
//! compared with each of their channels.

use std::path::PathBuf;

use pnj2k::{Codestream, DecodeRequest, Decoder, ImageMut, Mode, PixelFormat};

/// Table G.1's peak error, the same for every file.
const PEAK: i64 = 4;

/// Each file's channels after conversion: sRGB, or sRGB's greyscale.
const CHANNELS: [usize; 9] = [3, 3, 3, 1, 3, 1, 3, 1, 3];

fn data_dir() -> PathBuf {
    std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask conformance` fetches into")
}

/// A TIFF image: its size, samples per pixel and 8-bit samples.
struct Tiff {
    width: u32,
    height: u32,
    channels: usize,
    samples: Vec<u8>,
}

/// Reads a baseline TIFF of 8-bit samples, interleaved, in strips that are
/// uncompressed or LZW-compressed, with or without the horizontal
/// predictor.
fn read_tiff(data: &[u8]) -> Tiff {
    let big = match &data[..4] {
        b"MM\0*" => true,
        b"II*\0" => false,
        _ => panic!("not a TIFF"),
    };
    let u16_at = |at: usize| {
        let b = [data[at], data[at + 1]];
        if big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        }
    };
    let u32_at = |at: usize| {
        let b = [data[at], data[at + 1], data[at + 2], data[at + 3]];
        if big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let ifd = u32_at(4) as usize;
    let mut tags = std::collections::HashMap::new();
    for i in 0..usize::from(u16_at(ifd)) {
        let at = ifd + 2 + 12 * i;
        let (tag, kind, count) = (u16_at(at), u16_at(at + 2), u32_at(at + 4) as usize);
        let size = match kind {
            3 => 2,
            4 => 4,
            _ => continue,
        };
        // Values that fit in four bytes are held in the entry itself.
        let base = if size * count <= 4 {
            at + 8
        } else {
            u32_at(at + 8) as usize
        };
        let values: Vec<u32> = (0..count)
            .map(|k| match size {
                2 => u32::from(u16_at(base + 2 * k)),
                _ => u32_at(base + 4 * k),
            })
            .collect();
        tags.insert(tag, values);
    }
    let one = |tag: u16, default: u32| tags.get(&tag).map_or(default, |v| v[0]);
    let (width, height) = (one(256, 0), one(257, 0));
    let channels = one(277, 1) as usize;
    assert!(tags[&258].iter().all(|&b| b == 8), "8-bit samples");
    assert_eq!(one(284, 1), 1, "interleaved samples");
    let compression = one(259, 1);
    let mut samples = Vec::new();
    for (&offset, &count) in tags[&273].iter().zip(&tags[&279]) {
        let strip = &data[offset as usize..][..count as usize];
        match compression {
            1 => samples.extend_from_slice(strip),
            5 => samples.extend(lzw(strip)),
            c => panic!("compression {c}"),
        }
    }
    let row = width as usize * channels;
    assert!(
        samples.len() >= row * height as usize,
        "{} samples for {width}x{height} of {channels} channels",
        samples.len()
    );
    samples.truncate(row * height as usize);
    if one(317, 1) == 2 {
        for line in samples.chunks_mut(row) {
            for x in channels..row {
                line[x] = line[x].wrapping_add(line[x - channels]);
            }
        }
    }
    Tiff {
        width,
        height,
        channels,
        samples,
    }
}

/// Decodes TIFF's LZW: codes of 9 to 12 bits, most significant bit first,
/// growing a code early, 256 clearing the table and 257 ending the data.
fn lzw(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let fresh = || {
        (0..=255u8)
            .map(|b| vec![b])
            .chain([vec![], vec![]])
            .collect()
    };
    let mut table: Vec<Vec<u8>> = fresh();
    let (mut width, mut pos) = (9usize, 0usize);
    let mut prev: Option<Vec<u8>> = None;
    while pos + width <= src.len() * 8 {
        let mut code = 0usize;
        for k in 0..width {
            let bit = pos + k;
            code = code << 1 | usize::from(src[bit / 8] >> (7 - bit % 8) & 1);
        }
        pos += width;
        match code {
            256 => {
                table = fresh();
                width = 9;
                prev = None;
                continue;
            }
            257 => break,
            _ => {}
        }
        let entry = match &prev {
            None => table[code].clone(),
            Some(p) if code < table.len() => {
                let e = table[code].clone();
                table.push([(&**p), &e[..1]].concat());
                e
            }
            Some(p) => {
                let e = [(&**p), &p[..1]].concat();
                table.push(e.clone());
                e
            }
        };
        out.extend_from_slice(&entry);
        prev = Some(entry);
        if table.len() + 1 >= 1 << width && width < 12 {
            width += 1;
        }
    }
    out
}

/// The peak error and mean squared error of `got`, of `channels` channels,
/// against `want`, each of whose channels a greyscale decode is compared
/// with.
fn compare(got: &[u8], channels: usize, want: &Tiff) -> (i64, f64) {
    assert_eq!(
        got.len() / channels,
        want.samples.len() / want.channels,
        "as many pixels as the reference"
    );
    let mut peak = 0;
    let mut sum = 0.0;
    for (g, w) in got.chunks(channels).zip(want.samples.chunks(want.channels)) {
        for (c, &w) in w.iter().enumerate() {
            let d = (i64::from(g[c.min(channels - 1)]) - i64::from(w)).abs();
            peak = peak.max(d);
            sum += (d * d) as f64;
        }
    }
    (peak, sum / want.samples.len() as f64)
}

/// Decodes every file, converted to sRGB, and compares it with its
/// reference: a line per file, and whether every one passed.
fn run(mode: Mode) -> (Vec<String>, bool) {
    let dir = data_dir();
    let mut lines = Vec::new();
    let mut pass = true;
    let mut decoder = Decoder::new();
    for (i, &channels) in CHANNELS.iter().enumerate() {
        let n = i + 1;
        let input = dir.join(format!("input/conformance/file{n}.jp2"));
        let reference = dir.join(format!("baseline/conformance/jp2_{n}.tif"));
        let data = std::fs::read(&input).unwrap_or_else(|e| panic!("{}: {e}", input.display()));
        let want = read_tiff(&std::fs::read(&reference).unwrap());
        let format = if channels == 3 {
            PixelFormat::Rgb8
        } else {
            PixelFormat::Gray8
        };
        let req = DecodeRequest::new()
            .fixed_point(false)
            .srgb(true)
            .format(format);
        let image = Codestream::parse(&data, mode).and_then(|cs| decoder.decode(&cs, &data, &req));
        let image = match image {
            Ok(image) => image,
            Err(e) => {
                lines.push(format!("file{n}: {e}"));
                pass = false;
                continue;
            }
        };
        if (image.width(), image.height()) != (want.width, want.height) {
            lines.push(format!(
                "file{n}: {}x{}, the reference {}x{}",
                image.width(),
                image.height(),
                want.width,
                want.height
            ));
            pass = false;
            continue;
        }
        let (peak, mse) = compare(image.as_u8().unwrap(), channels, &want);
        let ok = peak <= PEAK;
        pass &= ok;
        lines.push(format!(
            "file{n}: peak {peak}, mse {mse:.4}{}",
            if ok { "" } else { ", over the limit" }
        ));
    }
    (lines, pass)
}

#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn jp2_files_convert_to_srgb_within_t803_limits() {
    let (lines, pass) = run(Mode::Lenient);
    println!("{}", lines.join("\n"));
    assert!(pass, "{}", lines.join("\n"));
}

/// The nine files conform, so strict mode reads them alike.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn jp2_files_convert_in_strict_mode() {
    let (lines, pass) = run(Mode::Strict);
    assert!(pass, "{}", lines.join("\n"));
}

/// File 3's chroma is subsampled: a region of its sRGB decode, into a
/// caller's buffer too, gives what the whole decode gives there, whether
/// the chroma's samples are repeated or interpolated between.
#[test]
#[ignore = "needs the conformance data: set PNJ2K_CONFORMANCE (cargo xtask conformance)"]
fn regions_of_an_upsampled_decode_are_the_whole_cropped() {
    let data = std::fs::read(data_dir().join("input/conformance/file3.jp2")).unwrap();
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let mut decoder = Decoder::new();
    for (reduce, interpolate) in [0, 1, 3, 0, 1, 3].into_iter().zip([false, true].repeat(3)) {
        let whole = DecodeRequest::new()
            .fixed_point(false)
            .srgb(true)
            .interpolate(interpolate)
            .reduce(reduce);
        let image = decoder.decode(&cs, &data, &whole).unwrap();
        let w = image.width() as usize;
        let px = image.as_u8().unwrap();
        let regions = [(0, 0, 5, 3), (1, 1, 1, 1), (33, 17, 64, 9), (7, 100, 3, 50)];
        for (x, y, rw, rh) in regions {
            if x >= image.width() || y >= image.height() {
                continue;
            }
            let req = whole.clone().region(x, y, rw, rh);
            let part = decoder.decode(&cs, &data, &req).unwrap();
            let (pw, ph) = (part.width() as usize, part.height() as usize);
            let mut want = Vec::new();
            for row in y as usize..y as usize + ph {
                let start = (row * w + x as usize) * 3;
                want.extend_from_slice(&px[start..start + pw * 3]);
            }
            let place = (reduce, interpolate, x, y);
            assert_eq!(part.as_u8().unwrap(), &*want, "{place:?}");
            let shape = cs.decoded_shape(&req).unwrap();
            let mut buf = vec![0u8; pw * ph * 3];
            let out = ImageMut::new(&mut buf, shape.width, shape.height, pw * 3);
            decoder.decode_into(&cs, &data, &req, out).unwrap();
            assert_eq!(buf, want);
        }
    }
}

/// The reader takes what TIFF's LZW and predictor make of a few bytes.
#[test]
fn lzw_codes_grow_early_and_clear() {
    // "ABABABA" coded as TIFF's LZW: clear, A, B, AB, ABA, end.
    let codes = [256u32, 65, 66, 258, 260, 257];
    let mut bits = Vec::new();
    for c in codes {
        for k in (0..9).rev() {
            bits.push((c >> k & 1) as u8);
        }
    }
    let bytes: Vec<u8> = bits
        .chunks(8)
        .map(|b| b.iter().enumerate().fold(0, |v, (i, &x)| v | x << (7 - i)))
        .collect();
    assert_eq!(lzw(&bytes), b"ABABABA");
}
