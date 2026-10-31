//! Decodes a codestream or JP2 file to a PGM, PPM or PAM file.
//!
//! ```text
//! cargo run --release --example decode -- image.j2c out.ppm [reduce]
//! ```

use std::io::Write;
use std::process::ExitCode;

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode, Pixels};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (input, output) = match args.as_slice() {
        [i, o, ..] => (i, o),
        _ => {
            eprintln!("usage: decode <input> <output> [reduce]");
            return ExitCode::FAILURE;
        }
    };
    let reduce = args.get(2).and_then(|r| r.parse().ok()).unwrap_or(0);
    match run(input, output, reduce) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(input: &str, output: &str, reduce: u8) -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read(input)?;
    let cs = Codestream::parse(&data, Mode::Lenient)?;
    let image = Decoder::new().decode(&cs, &data, &DecodeRequest::new().reduce(reduce))?;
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
    Ok(())
}
