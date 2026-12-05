//! Reports which library and C API code the fuzz corpora reach.
//! Run `cargo +nightly xtask fuzz-coverage [--corpus <dir>] [--jobs <n>]
//! [<target>...]`.
//!
//! Builds targets from `fuzz` and `fuzz/capi` with coverage instrumentation
//! and AddressSanitizer, as `cargo fuzz coverage` does. On Windows, the
//! sanitizer runtime defines the coverage counter sections.
//!
//! Each target reads its corpus directory with libFuzzer's `-runs=0`.
//! Passing the directory avoids the Windows command-line length limit
//! that `cargo fuzz coverage` can hit by listing every corpus file. The
//! corpora run one after another, or `--jobs` of them at once: a corpus
//! run can take a gigabyte of memory and a core for many minutes.
//!
//! Merges profiles across targets, prints results by file, and writes HTML
//! to `target/fuzz-coverage/html`. Unreached files identify missing seeds
//! or targets. Requires cargo-fuzz and nightly's `llvm-tools` component.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use crate::ctest::{asan_runtime_path, host_triple, target_dir};

/// The fuzz directories, and whether each one's build takes
/// `--no-include-main-msvc` on MSVC (see `fuzz/capi/build.rs`).
const FUZZ_DIRS: [(&str, bool); 2] = [("fuzz", false), ("fuzz/capi", true)];

/// Paths llvm-cov leaves out: dependencies, the standard library, and the
/// fuzz targets themselves, the files of each fuzz directory's
/// `fuzz_targets`. Those are named as files directly in a directory of
/// that name, so that a checkout in a directory named `fuzz` keeps its
/// own files, and so do the command-line tool's modules a target takes by
/// a path through `fuzz_targets/../..`, which llvm-cov matches as written.
const IGNORE: &str = r"[\\/](\.cargo|\.rustup|rustc|library)[\\/]|[\\/]fuzz_targets[\\/][^\\/]+$";

pub(crate) fn run(args: &[&str], root: &Path) -> Result<(), String> {
    let mut corpus_root = None;
    let mut jobs = 1usize;
    let mut only = Vec::new();
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--corpus" => {
                let dir = args.next().ok_or("--corpus needs a directory")?;
                corpus_root = Some(PathBuf::from(dir));
            }
            "--jobs" => {
                let n = args.next().ok_or("--jobs needs a number")?;
                jobs = n
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or(format!("--jobs {n}: a number of runs at once, 1 or more"))?;
            }
            name if !name.starts_with('-') => only.push(name),
            _ => return Err(format!("fuzz-coverage: unknown option {arg}")),
        }
    }

    let host = host_triple()?;
    let msvc = host.ends_with("-msvc");
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = target_dir(root).join("fuzz-coverage");
    let build_dir = out.join("build");
    let raw = out.join("raw");
    // A run's profiles are its own.
    let _ = fs::remove_dir_all(&raw);
    for dir in ["raw", "new", "logs"] {
        let d = out.join(dir);
        fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    }

    // Every target to cover: its fuzz directory, name and corpus.
    let mut targets = Vec::new();
    for (dir, no_main) in FUZZ_DIRS {
        let names = list(&cargo, root, dir)?;
        let names: Vec<String> = names
            .into_iter()
            .filter(|n| only.is_empty() || only.contains(&n.as_str()))
            .collect();
        if names.is_empty() {
            continue;
        }
        let mut build = Command::new(&cargo);
        build
            .current_dir(root)
            .args(["fuzz", "build", "-O", "--fuzz-dir", dir])
            .arg("--target-dir")
            .arg(&build_dir);
        if msvc && no_main {
            build.arg("--no-include-main-msvc");
        }
        let mut flags = env::var("RUSTFLAGS").unwrap_or_default();
        flags.push_str(" -Cinstrument-coverage");
        build.env("RUSTFLAGS", flags.trim_start());
        let status = build
            .status()
            .map_err(|e| format!("cargo fuzz build: {e}"))?;
        if !status.success() {
            return Err(format!("cargo fuzz build --fuzz-dir {dir}: {status}"));
        }
        for name in names {
            let corpus = corpus_root
                .as_ref()
                .map_or_else(|| root.join(dir).join("corpus"), PathBuf::clone)
                .join(&name);
            targets.push((name, corpus));
        }
    }
    if targets.is_empty() {
        return Err("fuzz-coverage: no such target".to_owned());
    }

    // Each corpus in a process of its own, `jobs` of them at once.
    let release = build_dir.join(&host).join("release");
    let runtime_path = if msvc {
        Some(asan_runtime_path(&host)?)
    } else {
        None
    };
    let mut runs: VecDeque<(String, PathBuf, Child)> = VecDeque::new();
    let mut objects = Vec::new();
    let mut failed = Vec::new();
    // Waits for the run started first.
    let mut finish = |runs: &mut VecDeque<(String, PathBuf, Child)>| -> Result<(), String> {
        if let Some((name, bin, mut child)) = runs.pop_front() {
            let status = child.wait().map_err(|e| format!("{name}: {e}"))?;
            if status.success() {
                println!("{name}: corpus run");
            } else {
                failed.push(format!("{name} ({status})"));
            }
            objects.push(bin);
        }
        Ok(())
    };
    for (name, corpus) in &targets {
        if !corpus.is_dir() {
            println!("{name}: no corpus at {}, left out", corpus.display());
            continue;
        }
        let bin = release.join(if msvc {
            format!("{name}.exe")
        } else {
            name.clone()
        });
        // libFuzzer keeps what a run finds in its first directory, so that
        // is a scratch one and the corpus is only read.
        let new = out.join("new").join(name);
        let _ = fs::remove_dir_all(&new);
        fs::create_dir_all(&new).map_err(|e| format!("{}: {e}", new.display()))?;
        let log = out.join("logs").join(format!("{name}.txt"));
        let log_file = fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        // What libFuzzer writes of an input, a slow one's or one that
        // failed, goes beside the log rather than into the directory the
        // run starts in, the checkout.
        let artifacts = out.join("logs").join(format!("{name}-"));
        let mut cmd = Command::new(&bin);
        cmd.arg(&new)
            .arg(corpus)
            .args(["-runs=0", "-timeout=60", "-rss_limit_mb=4096"])
            .arg(format!("-artifact_prefix={}", artifacts.display()))
            .env("LLVM_PROFILE_FILE", raw.join(format!("{name}-%p.profraw")))
            .stdout(log_file.try_clone().map_err(|e| e.to_string())?)
            .stderr(log_file);
        if let Some(path) = &runtime_path {
            cmd.env("PATH", path);
        }
        if runs.len() >= jobs {
            finish(&mut runs)?;
        }
        let child = cmd.spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
        runs.push_back((name.clone(), bin, child));
    }
    while !runs.is_empty() {
        finish(&mut runs)?;
    }
    if !failed.is_empty() {
        return Err(format!(
            "a corpus input failed: {}; the runs' logs are in {}",
            failed.join(", "),
            out.join("logs").display(),
        ));
    }

    let tools = llvm_tools()?;
    let profdata = out.join("coverage.profdata");
    let mut profiles: Vec<PathBuf> = fs::read_dir(&raw)
        .map_err(|e| format!("{}: {e}", raw.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    profiles.sort();
    let status = Command::new(tools.join(exe("llvm-profdata")))
        .args(["merge", "-sparse"])
        .args(&profiles)
        .arg("-o")
        .arg(&profdata)
        .status()
        .map_err(|e| format!("llvm-profdata: {e}"))?;
    if !status.success() {
        return Err(format!("llvm-profdata merge: {status}"));
    }

    let cov = |subcommand: &str| {
        let mut cmd = Command::new(tools.join(exe("llvm-cov")));
        cmd.arg(subcommand)
            .arg(format!("--instr-profile={}", profdata.display()))
            .arg(format!("--ignore-filename-regex={IGNORE}"));
        // llvm-cov takes the first binary bare, and each other after
        // --object.
        for (i, object) in objects.iter().enumerate() {
            if i > 0 {
                cmd.arg("--object");
            }
            cmd.arg(object);
        }
        cmd
    };
    let html = out.join("html");
    let status = cov("show")
        .args(["--format=html", "--show-line-counts-or-regions"])
        .arg(format!("--output-dir={}", html.display()))
        .status()
        .map_err(|e| format!("llvm-cov: {e}"))?;
    if !status.success() {
        return Err(format!("llvm-cov show: {status}"));
    }
    let status = cov("report")
        .status()
        .map_err(|e| format!("llvm-cov: {e}"))?;
    if !status.success() {
        return Err(format!("llvm-cov report: {status}"));
    }
    println!("\n{}", html.join("index.html").display());
    Ok(())
}

/// The targets of the fuzz directory `dir`.
fn list(cargo: &std::ffi::OsStr, root: &Path, dir: &str) -> Result<Vec<String>, String> {
    let output = Command::new(cargo)
        .current_dir(root)
        .args(["fuzz", "list", "--fuzz-dir", dir])
        .output()
        .map_err(|e| format!("cargo fuzz list: {e} (cargo install cargo-fuzz)"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo fuzz list --fuzz-dir {dir}: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

/// The directory of the toolchain's LLVM tools.
fn llvm_tools() -> Result<PathBuf, String> {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(&rustc)
        .args(["--print", "sysroot"])
        .output()
        .map_err(|e| format!("rustc: {e}"))?;
    let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let dir = sysroot
        .join("lib")
        .join("rustlib")
        .join(host_triple()?)
        .join("bin");
    if dir.join(exe("llvm-cov")).is_file() {
        Ok(dir)
    } else {
        Err(format!(
            "no llvm-cov in {} (rustup component add llvm-tools)",
            dir.display()
        ))
    }
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}
