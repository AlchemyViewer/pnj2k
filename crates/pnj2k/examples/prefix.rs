//! Decodes ever longer prefixes of a file, as a fetcher reading byte
//! ranges would, and prints what each reaches.
//!
//! ```text
//! cargo run --release --example prefix -- image.j2c [steps]
//! ```

use std::process::ExitCode;

use pnj2k::{DecodeRequest, Decoder, Limits, Mode, Stream, StreamState};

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
    let mut stream = Stream::new(Mode::Lenient, Limits::default());
    let mut decoder = Decoder::new();
    for k in 1..=steps {
        // All that has come of the file, from its first byte.
        let prefix = &data[..data.len() * k / steps];
        if let Err(e) = stream.update(prefix) {
            eprintln!("{:>9} bytes: {e}", prefix.len());
            return ExitCode::FAILURE;
        }
        let Some(cs) = stream.codestream() else {
            println!("{:>9} bytes: waiting for the main header", prefix.len());
            continue;
        };
        if stream.state() == StreamState::HeaderOnly {
            println!("{:>9} bytes: the main header alone", prefix.len());
            continue;
        }
        match decoder.decode_planes(cs, prefix, &DecodeRequest::new()) {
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
