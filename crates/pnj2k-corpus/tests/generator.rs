//! The generator's directory holds one corpus, and no manifest until the
//! corpus is whole.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use pnj2k_corpus::{Scale, entries};

/// An empty directory of the name `name`.
fn empty(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs the generator for the small corpus in `dir`.
fn generate(dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pnj2k-corpus"))
        .args(["--scale", "small", "--out"])
        .arg(dir)
        .output()
        .unwrap()
}

/// A texture of the full corpus alone, left by a run at that scale, would
/// be timed with the small one's.
#[test]
fn a_directory_with_another_codestream_is_refused() {
    let dir = empty("corpus-other");
    let small = entries(Scale::Small);
    let other = entries(Scale::Full)
        .into_iter()
        .find(|e| small.iter().all(|s| s.name != e.name))
        .unwrap();
    let other = format!("{}.j2c", other.name);
    fs::write(dir.join(&other), b"full").unwrap();
    fs::write(dir.join("manifest.tsv"), b"full").unwrap();

    let run = generate(&dir);
    let said = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success(), "{said}");
    assert!(said.contains(&other), "{said}");
    assert_eq!(fs::read(dir.join(&other)).unwrap(), b"full");
    assert_eq!(fs::read(dir.join("manifest.tsv")).unwrap(), b"full");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "wrote a file");
}

#[test]
fn a_run_cut_short_leaves_no_manifest() {
    let dir = empty("corpus-cut-short");
    for manifest in ["manifest.tsv", "manifest.json"] {
        fs::write(dir.join(manifest), b"an earlier run's").unwrap();
    }
    // A directory where the first texture's file goes fails the run there.
    let first = format!("{}.j2c", entries(Scale::Small)[0].name);
    fs::create_dir(dir.join(&first)).unwrap();

    let run = generate(&dir);
    let said = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success(), "{said}");
    assert!(said.contains(&first), "{said}");
    assert!(!dir.join("manifest.tsv").exists());
    assert!(!dir.join("manifest.json").exists());
}
