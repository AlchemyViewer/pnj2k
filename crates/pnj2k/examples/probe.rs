//! Prints what a codestream's or JP2 file's main header says.
//!
//! ```text
//! cargo run --example probe -- image.j2c
//! ```

use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: probe <file>");
        return ExitCode::FAILURE;
    };
    let data = match std::fs::read(&path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}: {e}", path.to_string_lossy());
            return ExitCode::FAILURE;
        }
    };
    match pnj2k::probe(&data) {
        Ok(info) => {
            println!(
                "{}x{} at ({}, {}), {} components of up to {} bits{}",
                info.width,
                info.height,
                info.x_offset,
                info.y_offset,
                info.components,
                info.precision,
                if info.signed { ", signed" } else { "" }
            );
            println!(
                "{} tiles of {}x{}, {} levels, {} layers, {:?}, {} wavelet{}",
                info.tiles,
                info.tile_width,
                info.tile_height,
                info.levels,
                info.layers,
                info.progression,
                if info.reversible { "5/3" } else { "9/7" },
                if info.colour_transform {
                    ", colour transform"
                } else {
                    ""
                }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}: {e}", path.to_string_lossy());
            ExitCode::FAILURE
        }
    }
}
