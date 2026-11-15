//! Decodes a codestream or JP2 file to a PGM, PPM or PAM file.
//!
//! ```text
//! cargo run --release --example decode -- image.j2c out.ppm [reduce]
//! ```

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Mode, decode::Pixels};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output, ..] = args.as_slice() else {
        eprintln!("usage: decode <input> <output> [reduce]");
        return ExitCode::FAILURE;
    };
    let reduce = args
        .get(2)
        .and_then(|r| r.to_str()?.parse().ok())
        .unwrap_or(0);
    match run(Path::new(input), Path::new(output), reduce) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(input: &Path, output: &Path, reduce: u8) -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read(input)?;
    let cs = Codestream::parse(&data, Mode::Lenient)?;
    let request = DecodeRequest::new().reduce(reduce);
    let mut decoder = Decoder::new();
    // A colour space the conversion does not take is written unconverted.
    let image = match decoder.decode(&cs, &data, &request.clone().srgb(true)) {
        Err(e @ (Error::Unsupported(_) | Error::Invalid { .. })) => {
            eprintln!("warning: writing the channels unconverted: {e}");
            decoder.decode(&cs, &data, &request)?
        }
        result => result?,
    };
    for w in image.warnings() {
        eprintln!("warning: {w}");
    }
    let (w, h, channels) = (image.width(), image.height(), image.format().channels());
    let max = if image.format().bits() == 8 {
        255
    } else {
        65535
    };
    let mut out = std::io::BufWriter::new(std::fs::File::create(output)?);
    match channels {
        1 => write!(out, "P5\n{w} {h}\n{max}\n")?,
        3 => write!(out, "P6\n{w} {h}\n{max}\n")?,
        _ => write!(
            out,
            "P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH {channels}\nMAXVAL {max}\nTUPLTYPE {}\nENDHDR\n",
            if channels == 2 {
                "GRAYSCALE_ALPHA"
            } else {
                "RGB_ALPHA"
            }
        )?,
    }
    match image.pixels() {
        Pixels::U8(v) => out.write_all(v)?,
        Pixels::U16(v) => {
            for s in v {
                out.write_all(&s.to_be_bytes())?;
            }
        }
        _ => return Err("an unknown sample width".into()),
    }
    // Dropping the writer would flush it too, but lose any error.
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::run;
    use pnj2k::{
        EncodeParams, Encoder, ImageRef,
        encode::{ComponentRef, Components},
        jp2::{Colour, Jp2},
    };

    /// What the example writes for the file `bytes`, run in a directory
    /// of its own under `name`.
    fn written(name: &str, bytes: &[u8]) -> Vec<u8> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "pnj2k-decode-example-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("in.jp2");
        let output = dir.join("out.ppm");
        std::fs::write(&input, bytes).unwrap();
        let result = run(&input, &output, 0);
        let ppm = std::fs::read(&output);
        std::fs::remove_file(&input).unwrap();
        if output.exists() {
            std::fs::remove_file(&output).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
        result.unwrap();
        ppm.unwrap()
    }

    #[test]
    fn an_unsupported_colour_space_is_written_unconverted() {
        let pixels = [10u8, 20, 30, 40, 50, 60];
        let mut bytes = Encoder::new(
            EncodeParams::builder()
                .reversible(true)
                .levels(0)
                .colour_transform(Some(false))
                .jp2(Jp2::new().colour(Colour::SRGB))
                .build()
                .unwrap(),
        )
        .encode(&ImageRef::new(&pixels, 2, 1, 6, 3))
        .unwrap();
        // The colour specification box's method 1 and enumerated space 16,
        // sRGB, made 21, ROMM-RGB, which the conversion does not take.
        let at = bytes.windows(4).position(|w| w == b"colr").unwrap() + 4;
        assert_eq!(bytes[at], 1);
        assert_eq!(bytes[at + 3..at + 7], 16u32.to_be_bytes());
        bytes[at + 3..at + 7].copy_from_slice(&21u32.to_be_bytes());
        let mut expected = b"P6\n2 1\n255\n".to_vec();
        expected.extend_from_slice(&pixels);
        assert_eq!(written("romm", &bytes), expected);
    }

    #[test]
    fn jp2_sycc_is_upsampled_and_converted_before_writing_ppm() {
        let y = [76u8; 2];
        let cb = [85u8];
        let cr = [255u8];
        let components = [
            ComponentRef::new(&y[..], 2, 1, 2),
            ComponentRef::new(&cb[..], 1, 1, 1).subsampling(2, 1),
            ComponentRef::new(&cr[..], 1, 1, 1).subsampling(2, 1),
        ];
        let params = EncodeParams::builder()
            .reversible(true)
            .levels(0)
            .jp2(Jp2::new().colour(Colour::SYCC))
            .build()
            .unwrap();
        let bytes = Encoder::new(params)
            .encode_components(&Components::new(2, 1, &components))
            .unwrap();
        assert_eq!(
            written("sycc", &bytes),
            b"P6\n2 1\n255\n\xfe\x00\x00\xfe\x00\x00"
        );
    }
}
