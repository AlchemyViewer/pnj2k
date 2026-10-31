//! `pnj2k`, the command-line tool for the pnj2k JPEG 2000 codec.

use clap::Parser;

#[derive(Parser)]
#[command(name = "pnj2k", version, about, arg_required_else_help = true)]
struct Cli {}

fn main() {
    Cli::parse();
}
