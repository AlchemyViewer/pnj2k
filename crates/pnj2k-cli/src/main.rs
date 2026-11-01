//! `pnj2k`, the command-line tool for the pnj2k JPEG 2000 codec: it
//! describes JPEG 2000 files.

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod failure;
mod info;
mod json;
mod layers;
mod scan;

/// Inspect, decode and encode JPEG 2000 codestreams and JP2 files.
#[derive(Parser)]
#[command(name = "pnj2k", version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Describe JPEG 2000 files: the image, its components, how it is
    /// coded, its markers, and what its data holds.
    Info(info::InfoArgs),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.command {
        Command::Info(args) => info::run(args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.exit(),
    }
}
