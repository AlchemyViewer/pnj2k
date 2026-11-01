//! `cargo xtask c-test`: builds the C API's static library in release,
//! compiles `crates/pnj2k-capi/ctest/pnj2k_test.c` against it with the
//! platform's C compiler, warnings as errors, and runs it on the
//! documentation's sample codestream. It also checks that the program calls
//! every function the header declares.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn run(root: &Path) -> Result<(), String> {
    let crate_dir = root.join("crates").join("pnj2k-capi");
    let source = crate_dir.join("ctest").join("pnj2k_test.c");
    let header = crate_dir.join("include").join("pnj2k.h");
    every_function_called(&header, &source)?;

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(&cargo)
        .current_dir(root)
        .args(["build", "--release", "--package", "pnj2k-capi"])
        .status()
        .map_err(|e| format!("cargo: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build: {status}"));
    }

    let host = host_triple()?;
    let msvc = host.ends_with("-msvc");
    let release = target_dir(root).join("release");
    let library = release.join(if msvc {
        "pnj2k_capi.lib"
    } else {
        "libpnj2k_capi.a"
    });
    if !library.is_file() {
        return Err(format!("{} was not built", library.display()));
    }
    let out = target_dir(root).join("ctest");
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let sample = out.join("doc_sample.j2c");
    fs::write(&sample, pnj2k::doc_sample()).map_err(|e| format!("{}: {e}", sample.display()))?;
    let exe = out.join(if msvc { "pnj2k_test.exe" } else { "pnj2k_test" });

    let compiler = cc::Build::new()
        .cargo_metadata(false)
        .cargo_warnings(false)
        .target(&host)
        .host(&host)
        .opt_level(0)
        .debug(false)
        .out_dir(&out)
        .include(crate_dir.join("include"))
        .define("_CRT_SECURE_NO_WARNINGS", None)
        .warnings(true)
        .extra_warnings(true)
        .warnings_into_errors(true)
        .try_get_compiler()
        .map_err(|e| format!("no C compiler: {e}"))?;
    let mut cmd = compiler.to_command();
    let native = native_static_libs(&out)?;
    if compiler.is_like_msvc() {
        cmd.arg(&source)
            .arg(format!("/Fe{}", exe.display()))
            .arg(format!("/Fo{}\\", out.display()))
            .arg("/link")
            .arg(&library)
            .args(&native);
    } else {
        cmd.arg("-std=c99")
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .arg(&library)
            .args(&native);
    }
    let status = cmd.status().map_err(|e| format!("C compiler: {e}"))?;
    if !status.success() {
        return Err(format!("compiling {}: {status}", source.display()));
    }
    let status = Command::new(&exe)
        .arg(&sample)
        .status()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{}: {status}", exe.display()))
    }
}

/// Fails unless every function `header` declares is called in `source`.
fn every_function_called(header: &Path, source: &Path) -> Result<(), String> {
    let header = fs::read_to_string(header).map_err(|e| format!("{}: {e}", header.display()))?;
    let source = fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let declared: BTreeSet<&str> = header
        .lines()
        .filter(|l| !l.starts_with(' ') && !l.starts_with('#') && !l.starts_with("typedef"))
        .filter_map(|l| {
            let before = &l[..l.find('(')?];
            let name = before
                .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .next()?;
            name.starts_with("pnj2k_").then_some(name)
        })
        .collect();
    if declared.len() < 30 {
        return Err(format!(
            "only {} functions found in the header",
            declared.len()
        ));
    }
    let missing: Vec<&str> = declared
        .into_iter()
        .filter(|f| !source.contains(&format!("{f}(")))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the C test program does not call {}",
            missing.join(", ")
        ))
    }
}

fn host_triple() -> Result<String, String> {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let out = Command::new(rustc)
        .arg("-vV")
        .output()
        .map_err(|e| format!("rustc: {e}"))?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("host: ").map(str::to_owned))
        .ok_or_else(|| "rustc -vV names no host".to_owned())
}

fn target_dir(root: &Path) -> PathBuf {
    env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
}

/// The system libraries a Rust static library needs, as rustc prints them
/// for an empty one: the standard library's, which are all pnj2k's.
fn native_static_libs(out: &Path) -> Result<Vec<String>, String> {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let empty = out.join("empty.rs");
    fs::write(&empty, "").map_err(|e| format!("{}: {e}", empty.display()))?;
    let result = Command::new(rustc)
        .args([
            "--crate-type=staticlib",
            "--print=native-static-libs",
            "--crate-name=empty",
        ])
        .arg("--out-dir")
        .arg(out)
        .arg(&empty)
        .output()
        .map_err(|e| format!("rustc: {e}"))?;
    let stderr = String::from_utf8_lossy(&result.stderr);
    let libs = stderr
        .lines()
        .find_map(|l| l.split_once("native-static-libs: ").map(|(_, libs)| libs))
        .ok_or_else(|| format!("rustc printed no native libraries:\n{stderr}"))?;
    Ok(libs.split_whitespace().map(str::to_owned).collect())
}
