//! `cargo xtask conformance`: the ISO/IEC 15444-4 conformance codestreams
//! and their reference images, from OpenJPEG's test data repository.
//!
//! Only the conformance directories are checked out, at a pinned commit,
//! with the copyright notice that travels with the files. They are never
//! committed: the notice allows them to be used for conformance testing
//! only.

use std::path::{Path, PathBuf};
use std::process::Command;

const REPOSITORY: &str = "https://github.com/uclouvain/openjpeg-data";
const COMMIT: &str = "39524bd3a601d90ed8e0177559400d23945f96a9";
const PATHS: [&str; 3] = [
    "/input/conformance/",
    "/baseline/conformance/",
    "/README-OPJ-Data",
];

pub(crate) fn run(args: &[&str], root: &Path) -> Result<(), String> {
    let dir = match args {
        [] => root.join("target").join("test-data").join("openjpeg-data"),
        ["--dir", dir] => PathBuf::from(dir),
        _ => return Err("usage: cargo xtask conformance [--dir <directory>]".into()),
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
    println!("conformance data at {}", dir.display());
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
