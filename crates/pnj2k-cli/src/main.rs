//! `pnj2k`, the command-line tool for the pnj2k JPEG 2000 codec: it
//! describes JPEG 2000 files, decodes them to PNG or PNM, encodes PNG,
//! PNM or PGX images as codestreams or JP2 files, from Part 1's defaults or
//! Second Life's upload profile, and transcodes Part 1 codestreams to HTJ2K
//! and JP2 files to JPH files.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod bench;
mod decode;
mod encode;
mod failure;
mod info;
mod json;
mod layers;
mod pgx;
mod pngfile;
mod pnm;
mod raster;
mod scan;
mod transcode;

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
    /// Decode a JPEG 2000 file to PNG, PGM, PPM or PAM.
    Decode(decode::DecodeArgs),
    /// Encode a PNG, PGM, PPM, PAM or PGX image as a JPEG 2000 codestream
    /// or JP2 file.
    Encode(Box<encode::EncodeArgs>),
    /// Transcode a Part 1 codestream to an HTJ2K one, or a JP2 file to a
    /// JPH file, without decoding to pixels: the output decodes to the same
    /// samples.
    Transcode(transcode::TranscodeArgs),
    /// Time decodes and encodes of a folder of codestreams, by image size
    /// and of prefixes of them, pinned to a core, with the machine's power
    /// plan or governor and load.
    Bench(Box<bench::BenchArgs>),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.command {
        Command::Info(args) => info::run(args),
        Command::Decode(args) => decode::run(args),
        Command::Encode(args) => encode::run(args),
        Command::Transcode(args) => transcode::run(args),
        Command::Bench(args) => bench::run(args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => failure.exit(),
    }
}
