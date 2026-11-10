//! Decodes ever longer prefixes of a file, as a fetcher reading byte
//! ranges would, and prints what each reaches.
//!
//! ```text
//! cargo run --release --example prefix -- image.j2c [steps]
//! ```

use std::process::ExitCode;

use pnj2k::{Codestream, DecodeRequest, Decoder, Mode};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some(path) = args.first() else {
        eprintln!("usage: prefix <file> [steps]");
        return ExitCode::FAILURE;
    };
    let steps: usize = args
        .get(1)
        .and_then(|s| s.to_str()?.parse().ok())
        .unwrap_or(10)
        .max(1);
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}: {e}", path.to_string_lossy());
            return ExitCode::FAILURE;
        }
    };
    let mut decoder = Decoder::new();
    for k in 1..=steps {
        let prefix = &data[..data.len() * k / steps];
        let result = Codestream::parse(prefix, Mode::Lenient)
            .and_then(|cs| decoder.decode_planes(&cs, prefix, &DecodeRequest::new()));
        match result {
            Ok(planes) => {
                let reach = planes.reach();
                let layers: Vec<String> = (0..=5)
                    .map_while(|d| reach.layers(d))
                    .map(|l| l.to_string())
                    .collect();
                println!(
                    "{:>9} bytes: layers at discards 0.. [{}]{}",
                    prefix.len(),
                    layers.join(", "),
                    if reach.is_complete() {
                        ", complete"
                    } else {
                        ""
                    }
                );
            }
            Err(e) => println!("{:>9} bytes: {e}", prefix.len()),
        }
    }
    ExitCode::SUCCESS
}
