//! Encodes a binary PGM or PPM image as a JPEG 2000 codestream in Second
//! Life's upload profile, lossy or lossless.
//!
//! ```text
//! cargo run --release --example encode -- image.ppm out.j2c [lossless]
//! ```

use std::path::Path;
use std::process::ExitCode;

use pnj2k::{Codestream, EncodeParams, Encoder, ImageRef, Mode};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [input, output, ..] = args.as_slice() else {
        eprintln!("usage: encode <input.pgm|input.ppm> <output.j2c> [lossless]");
        return ExitCode::FAILURE;
    };
    let lossless = args.get(2).is_some_and(|a| a == "lossless");
    match run(Path::new(input), Path::new(output), lossless) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(input: &Path, output: &Path, lossless: bool) -> Result<(), Box<dyn std::error::Error>> {
    let data = std::fs::read(input)?;
    let ppm = read_netpbm(&data)?;
    let stride = ppm.width as usize * usize::from(ppm.channels);
    let image = ImageRef::new(&ppm.samples, ppm.width, ppm.height, stride, ppm.channels);
    let params = EncodeParams::second_life()
        .into_builder()
        .reversible(lossless)
        .build()?;
    let bytes = Encoder::new(params).encode(&image)?;
    std::fs::write(output, &bytes)?;

    // Parse what was written, in strict mode, to report it.
    let info = Codestream::parse(&bytes, Mode::Strict)?.info();
    println!(
        "wrote {}: {} bytes, {}x{}, {} components, {} quality layers",
        output.display(),
        bytes.len(),
        info.width,
        info.height,
        info.components,
        info.layers
    );
    Ok(())
}

/// A Netpbm image of 8-bit samples.
struct Netpbm {
    width: u32,
    height: u32,
    channels: u8,
    /// The samples, row after row, scaled to 0 to 255.
    samples: Vec<u8>,
}

/// Reads a binary PGM (P5) or PPM (P6) image of up to 8 bits per sample.
fn read_netpbm(data: &[u8]) -> Result<Netpbm, Box<dyn std::error::Error>> {
    let channels: u8 = match data.get(..2) {
        Some(b"P5") => 1,
        Some(b"P6") => 3,
        _ => return Err("not a binary PGM or PPM file".into()),
    };
    let mut pos = 2;
    let mut fields = [0u32; 3];
    for field in &mut fields {
        // Whitespace and comments, then a decimal number.
        loop {
            match data.get(pos) {
                Some(b) if b.is_ascii_whitespace() => pos += 1,
                Some(b'#') => {
                    while data.get(pos).is_some_and(|&b| b != b'\n') {
                        pos += 1;
                    }
                }
                _ => break,
            }
        }
        let start = pos;
        while data.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        *field = std::str::from_utf8(&data[start..pos])?.parse()?;
    }
    let [width, height, max] = fields;
    if max == 0 || max > 255 {
        return Err("the encoder takes samples of up to 8 bits".into());
    }
    // One whitespace byte ends the header.
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(usize::from(channels)))
        .ok_or("the image is too large")?;
    let raster = data
        .get(pos + 1..)
        .and_then(|r| r.get(..len))
        .ok_or("the file ends inside its samples")?;
    let samples = raster
        .iter()
        .map(|&v| ((u32::from(v) * 255 + max / 2) / max).min(255) as u8)
        .collect();
    Ok(Netpbm {
        width,
        height,
        channels,
        samples,
    })
}
