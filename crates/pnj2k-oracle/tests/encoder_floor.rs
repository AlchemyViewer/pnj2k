//! pnj2k's encoder against OpenJPEG 2.5.4's at the same byte targets: the
//! encoder test images of the conformance data, each encoded in one layer
//! to a size by both, decoded by pnj2k in floating point and scored by
//! PSNR against the image. pnj2k's encode never scores under OpenJPEG's:
//! quality is never below OpenJPEG's (CONTRIBUTING.md).
//!
//! Both encodes are unweighted. CI's OpenJPEG is the stock library, which
//! has no component weights, so the Second Life preset, whose colour
//! weighting is measured against an OpenJPEG-based viewer's weighted
//! uploads, is left to `encode_quality`.
#![cfg(feature = "openjpeg")]

use std::fs;
use std::path::{Path, PathBuf};

use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, ImageRef, Mode, encode::Layer,
};
use pnj2k_oracle::openjpeg;
use pnj2k_oracle::quality::{self, Image};

/// A binary PGM (P5) or PPM (P6) file of 8-bit samples.
fn read_pnm(path: &Path) -> Image {
    let file = fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let channels = match &file[..2] {
        b"P5" => 1,
        b"P6" => 3,
        other => panic!(
            "{}: not a binary PGM or PPM file: {other:?}",
            path.display()
        ),
    };
    // Width, height and the largest value, after whitespace and comments.
    let (mut fields, mut pos) = (Vec::new(), 2);
    while fields.len() < 3 {
        match file[pos] {
            b'#' => {
                while file[pos] != b'\n' {
                    pos += 1;
                }
            }
            b if b.is_ascii_whitespace() => pos += 1,
            _ => {
                let start = pos;
                while file[pos].is_ascii_digit() {
                    pos += 1;
                }
                let text = std::str::from_utf8(&file[start..pos]).unwrap();
                fields.push(text.parse::<u32>().expect("a PNM number"));
            }
        }
    }
    let (width, height) = (fields[0], fields[1]);
    assert_eq!(fields[2], 255, "{}: 8-bit samples", path.display());
    let len = width as usize * height as usize * channels;
    // One whitespace byte ends the header.
    let samples = file[pos + 1..][..len].to_vec();
    Image {
        width,
        height,
        channels: channels as u8,
        samples,
    }
}

/// The PSNR of pnj2k's floating-point decode of `bytes` against `image`.
fn score(bytes: &[u8], image: &Image) -> f64 {
    let cs = Codestream::parse(bytes, Mode::Strict).unwrap();
    let req = DecodeRequest::new().fixed_point(false);
    let decoded = Decoder::new().decode(&cs, bytes, &req).unwrap();
    let decoded = Image {
        width: decoded.width(),
        height: decoded.height(),
        channels: decoded.format().channels() as u8,
        samples: decoded.as_u8().unwrap().to_vec(),
    };
    quality::psnr(&decoded, image)
}

#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn pnj2k_never_encodes_under_openjpeg_at_a_byte_target() {
    let dir = std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask testdata` fetches into")
        .join("baseline")
        .join("conformance");
    let mut failures = Vec::new();
    let mut compared = 0;
    // A grey image and two colour ones, of the encoder conformance tests.
    for name in ["a1_mono.ppm", "a2_colr.ppm", "subsampling_2.ppm"] {
        let image = read_pnm(&dir.join(name));
        let (w, h, c) = (image.width, image.height, image.channels);
        let px = ImageRef::new(&image.samples, w, h, (w * u32::from(c)) as usize, c);
        for bits in [0.25, 0.5, 1.0, 2.0] {
            let target = (f64::from(w) * f64::from(h) * bits / 8.0) as u32;
            let params = EncodeParams::builder()
                .layers(&[Layer::Bytes(u64::from(target))])
                .build()
                .unwrap();
            let ours = Encoder::new(params).encode(&px).unwrap();
            let theirs = openjpeg::encode(&image.samples, w, h, c, false, &[target], false)
                .unwrap_or_else(|e| panic!("{name}, {target} bytes: OpenJPEG: {e}"));
            let (a, b) = (score(&ours, &image), score(&theirs, &image));
            let row = format!(
                "{name}, {bits} bits a pixel ({target} bytes): pnj2k {a:.2} dB in {} bytes, \
                 OpenJPEG {b:.2} dB in {}",
                ours.len(),
                theirs.len()
            );
            eprintln!("{row}");
            if a < b {
                failures.push(row);
            }
            compared += 1;
        }
    }
    assert_eq!(compared, 12);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
