//! `cargo xtask testdata`: the files pnj2k's data tests read, from
//! OpenJPEG's test data repository, checked out at a pinned commit:
//!
//! - `input/conformance` and `baseline/conformance`: the ISO/IEC 15444-4
//!   conformance codestreams and JP2 files and their reference images,
//!   with the copyright notice that travels with them;
//! - the JPEG 2000 files of `input/nonregression`: codestreams and JP2
//!   files from OpenJPEG's bug reports and fuzzing, truncated, damaged or
//!   hostile, and some of Part 2 and Part 15;
//! - the header dumps of `baseline/nonregression` (`opj_*.txt`): what
//!   OpenJPEG's `opj_dump` reads from each file's headers.
//!
//! The other files of `input/nonregression` and `baseline/nonregression`,
//! images in other formats for OpenJPEG's encoder tests and its own
//! decodes and encodes, are left out. None of it is ever committed: the
//! conformance notice allows those files to be used for conformance
//! testing only, and the nonregression files come with no licence.
//!
//! The checkout is sparse and blob-less, so only the files named are
//! downloaded, and running the task again on a checkout fetches only what
//! it lacks.

use std::path::{Path, PathBuf};
use std::process::Command;

const REPOSITORY: &str = "https://github.com/uclouvain/openjpeg-data";
const COMMIT: &str = "39524bd3a601d90ed8e0177559400d23945f96a9";
/// The sparse checkout's patterns, as `.gitignore` reads them.
const PATHS: [&str; 10] = [
    "/README-OPJ-Data",
    "/input/conformance/",
    "/baseline/conformance/",
    "/input/nonregression/**/*.j2k",
    "/input/nonregression/**/*.j2c",
    "/input/nonregression/**/*.jpc",
    "/input/nonregression/**/*.jp2",
    "/input/nonregression/**/*.jph",
    "/input/nonregression/**/*.jhc",
    "/baseline/nonregression/opj_*.txt",
];

pub(crate) fn run(args: &[&str], root: &Path) -> Result<(), String> {
    let dir = match args {
        [] => root.join("target").join("test-data").join("openjpeg-data"),
        ["--dir", dir] => PathBuf::from(dir),
        _ => return Err("usage: cargo xtask testdata [--dir <directory>]".into()),
    };
    if !dir.join(".git").exists() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        git(&dir, &["init", "--quiet"])?;
        git(&dir, &["remote", "add", "origin", REPOSITORY])?;
    }
    let mut sparse = vec!["sparse-checkout", "set", "--no-cone"];
    sparse.extend(PATHS);
    git(&dir, &sparse)?;
    git(
        &dir,
        &[
            "fetch",
            "--quiet",
            "--depth",
            "1",
            "--filter=blob:none",
            "origin",
            COMMIT,
        ],
    )?;
    git(&dir, &["checkout", "--quiet", "--detach", COMMIT])?;
    println!("test data at {}", dir.display());
    println!("set PNJ2K_CONFORMANCE={}", dir.display());
    Ok(())
}

fn git(dir: &Path, args: &[&str]) -> Result<(), String> {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .map_err(|e| format!("git: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {} failed: {status}", args.join(" ")))
    }
}
