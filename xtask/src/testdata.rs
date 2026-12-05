//! `cargo xtask testdata`: the files pnj2k's data tests read, each set a
//! sparse checkout of its repository at a pinned commit.
//!
//! From OpenJPEG's test data repository:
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
//! decodes and encodes, are left out.
//!
//! From the JPEG committee's HTJ2K test codestreams, ISO/IEC 15444-4's
//! for Part 15:
//!
//! - the HTJ2K codestreams of `htj2k_bsets_profile0` and
//!   `htj2k_bsets_profile1`, transcoded from the conformance codestreams;
//! - the class 0 and class 1 reference images of both profiles, which the
//!   HTJ2K codestreams are held to as the conformance codestreams are;
//! - the JPH files of `testfiles_jph`, with the reference images of the
//!   tenth and those of the JP2 files the others were made from;
//! - the two codestreams of T.803 (02/2024)'s HiFi class, of Part 1 and
//!   of HTJ2K, and its reference images;
//! - the notices that travel with them.
//!
//! The `files` directory of T.803's 2024 electronic attachment holds the
//! same files, and can be named in place of this checkout.
//!
//! None of it is ever committed: the conformance notices allow those
//! files to be used for conformance testing only, and the nonregression
//! files come with no licence.
//!
//! The checkouts are sparse and blob-less, so only the files named are
//! downloaded, and running the task again on a checkout fetches only what
//! it lacks.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A set of test data: where it comes from, what of it is fetched, and
/// the directory and variable that name it.
struct Source {
    name: &'static str,
    repository: &'static str,
    commit: &'static str,
    /// The sparse checkout's patterns, as `.gitignore` reads them.
    paths: &'static [&'static str],
    /// Its directory under `target/test-data`, and the argument and the
    /// variable that give another.
    directory: &'static str,
    argument: &'static str,
    variable: &'static str,
}

const SOURCES: [Source; 2] = [
    Source {
        name: "OpenJPEG's test data",
        repository: "https://github.com/uclouvain/openjpeg-data",
        commit: "39524bd3a601d90ed8e0177559400d23945f96a9",
        paths: &[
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
        ],
        directory: "openjpeg-data",
        argument: "--dir",
        variable: "PNJ2K_CONFORMANCE",
    },
    Source {
        name: "the HTJ2K test codestreams",
        repository: "https://gitlab.com/wg1/htj2k-codestreams.git",
        commit: "f6b9ede094a0bd6e1e0427e12721e3f3ee1b704b",
        paths: &[
            "/COPYRIGHT.txt",
            "/README.licence",
            "/README.txt",
            "/VERSION.txt",
            "/htj2k_bsets_profile0/**/*.j2k",
            "/htj2k_bsets_profile1/**/*.j2k",
            "/reference_class0_profile0/",
            "/reference_class0_profile1/",
            "/reference_class1_profile0/",
            "/reference_class1_profile1/",
            "/testfiles_jph/*.jph",
            "/reference_jph/",
            "/reference_jp2/",
            "/codestreams_hifi/*.j2k",
            "/reference_class1HF_profile1/",
        ],
        directory: "htj2k-codestreams",
        argument: "--htj2k-dir",
        variable: "PNJ2K_HTJ2K_CONFORMANCE",
    },
];

pub(crate) fn run(args: &[&str], root: &Path) -> Result<(), String> {
    let usage = || {
        let dirs: Vec<String> = SOURCES
            .iter()
            .map(|s| format!("[{} <directory>]", s.argument))
            .collect();
        format!("usage: cargo xtask testdata {}", dirs.join(" "))
    };
    let mut dirs: Vec<PathBuf> = SOURCES
        .iter()
        .map(|s| root.join("target").join("test-data").join(s.directory))
        .collect();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let source = SOURCES.iter().position(|s| s.argument == *arg);
        match (source, args.next()) {
            (Some(i), Some(dir)) => dirs[i] = PathBuf::from(dir),
            _ => return Err(usage()),
        }
    }
    for (source, dir) in SOURCES.iter().zip(&dirs) {
        fetch(source, dir)?;
        println!("{} at {}", source.name, dir.display());
    }
    for (source, dir) in SOURCES.iter().zip(&dirs) {
        println!("set {}={}", source.variable, dir.display());
    }
    Ok(())
}

/// Checks out `source`'s files at its commit into `dir`.
fn fetch(source: &Source, dir: &Path) -> Result<(), String> {
    if !checked_out(source, dir)? {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        git(dir, &["init", "--quiet"])?;
        git(dir, &["remote", "add", "origin", source.repository])?;
    }
    let mut sparse = vec!["sparse-checkout", "set", "--no-cone"];
    sparse.extend(source.paths);
    git(dir, &sparse)?;
    git(
        dir,
        &[
            "fetch",
            "--quiet",
            "--depth",
            "1",
            "--filter=blob:none",
            "origin",
            source.commit,
        ],
    )?;
    git(dir, &["checkout", "--quiet", "--detach", source.commit])
}

/// Whether `dir` is a checkout of `source`'s repository already, before
/// anything is done to it: fails where it is a git checkout of another
/// repository, whose worktree the sparse checkout would empty of every
/// file its patterns do not name, or where it holds files and is no
/// checkout, which the checkout would mix with. A directory that does not
/// exist, or is empty, is to be made one.
fn checked_out(source: &Source, dir: &Path) -> Result<bool, String> {
    if dir.join(".git").exists() {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["remote", "get-url", "origin"])
            .output()
            .map_err(|e| format!("git: {e}"))?;
        let origin = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if out.status.success() && origin == source.repository {
            return Ok(true);
        }
        let what = if origin.is_empty() {
            "a git checkout with no origin".to_owned()
        } else {
            format!("a git checkout of {origin}")
        };
        return Err(format!(
            "{} is {what}, not of {}: name another directory for {}",
            dir.display(),
            source.repository,
            source.name
        ));
    }
    let holds_files = std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some());
    if holds_files {
        return Err(format!(
            "{} holds files and is no checkout of {}: name a new or empty directory for {}",
            dir.display(),
            source.repository,
            source.name
        ));
    }
    Ok(false)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty directory under the system's temporary directory.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pnj2k-xtask-testdata-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A git repository in `dir` whose origin is `url`, where there is one.
    fn repository(dir: &Path, url: Option<&str>) {
        git(dir, &["init", "--quiet"]).unwrap();
        if let Some(url) = url {
            git(dir, &["remote", "add", "origin", url]).unwrap();
        }
    }

    /// A checkout of another repository is refused before anything is done
    /// to it, where the sparse checkout would have emptied its worktree of
    /// every file the test data's patterns do not name: its committed file
    /// stays. So are a checkout with no origin and a directory of files that
    /// is no checkout, which is left with no repository; a new or empty
    /// directory, and a checkout of the source's own repository, are taken.
    #[test]
    fn a_directory_that_is_not_the_sources_checkout_is_left_alone() {
        let source = &SOURCES[0];
        let other = scratch("other");
        repository(&other, Some("https://example.invalid/other.git"));
        std::fs::write(other.join("kept.txt"), b"kept").unwrap();
        git(&other, &["add", "kept.txt"]).unwrap();
        let identity = [
            "-c",
            "user.name=pnj2k",
            "-c",
            "user.email=pnj2k@example.invalid",
        ];
        let mut commit = identity.to_vec();
        commit.extend(["commit", "--quiet", "-m", "kept"]);
        git(&other, &commit).unwrap();
        let error = fetch(source, &other).unwrap_err();
        assert!(
            error.contains("is a git checkout of https://example.invalid/other.git"),
            "{error}"
        );
        assert!(other.join("kept.txt").is_file());

        let bare = scratch("no-origin");
        repository(&bare, None);
        let error = fetch(source, &bare).unwrap_err();
        assert!(error.contains("a git checkout with no origin"), "{error}");

        let files = scratch("files");
        std::fs::write(files.join("notes.txt"), b"notes").unwrap();
        let error = fetch(source, &files).unwrap_err();
        assert!(error.contains("holds files and is no checkout"), "{error}");
        assert!(!files.join(".git").exists());

        let empty = scratch("empty");
        assert_eq!(checked_out(source, &empty), Ok(false));
        assert_eq!(checked_out(source, &empty.join("new")), Ok(false));
        let own = scratch("own");
        repository(&own, Some(source.repository));
        assert_eq!(checked_out(source, &own), Ok(true));
        for dir in [other, bare, files, empty, own] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
