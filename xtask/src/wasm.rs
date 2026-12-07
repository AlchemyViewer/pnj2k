//! `cargo xtask wasm`: builds the JavaScript package of
//! `crates/pnj2k-wasm`. The crate is built in the `wasm` profile (release
//! with fat LTO) for wasm32-unknown-unknown with simd128, which every
//! current browser and Node runs and which fearless_simd only uses where
//! the build turns it on, then wasm-bindgen writes the JavaScript and
//! TypeScript around it for `--target web`, which browsers, workers,
//! bundlers, Deno and Node all load, leaving out the name and producers
//! sections. It is built twice: whole, as the package's `pnj2k.js`, and
//! with none of its features, as `decode.js`, which decodes alone and
//! leaves the encoder and the transcoder out of what a page fetches. The
//! package's `package.json`, README and licences go beside them.
//!
//! `cargo xtask wasm --test` then runs the package's Node tests,
//! `crates/pnj2k-wasm/tests/*.test.mjs`, on it.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::ctest::target_dir;

const TARGET: &str = "wasm32-unknown-unknown";

pub(crate) fn run(args: &[&str], root: &Path) -> Result<(), String> {
    let mut out = None;
    let mut test = false;
    let mut args = args.iter();
    while let Some(&arg) = args.next() {
        match arg {
            "--out" => {
                let dir = args.next().ok_or("--out needs a directory")?;
                out = Some(PathBuf::from(dir));
            }
            "--test" => test = true,
            _ => return Err(format!("wasm: unknown argument {arg}")),
        }
    }
    let target = target_dir(root);
    let out = out.unwrap_or_else(|| target.join("wasm").join("pkg"));
    let crate_dir = root.join("crates").join("pnj2k-wasm");

    let version = locked_version(root, "wasm-bindgen")?;
    check_wasm_bindgen(&version)?;
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    // Each build writes the same file, which wasm-bindgen reads before the
    // next.
    let wasm = target.join(TARGET).join("wasm").join("pnj2k_wasm.wasm");
    for (name, whole) in [("pnj2k", true), ("decode", false)] {
        build(root, whole)?;
        bindgen(&wasm, &out, name)?;
    }

    let package = package_json(&locked_version(root, "pnj2k-wasm")?);
    write(&out.join("package.json"), package.as_bytes())?;
    copy(&crate_dir.join("README.md"), &out.join("README.md"))?;
    copy(&root.join("LICENSE-MIT"), &out.join("LICENSE-MIT"))?;
    copy(&root.join("LICENSE-APACHE"), &out.join("LICENSE-APACHE"))?;
    let kib = |name: &str| fs::metadata(out.join(name)).map_or(0, |m| m.len()) / 1024;
    println!(
        "wrote {} ({} KiB of wasm, {} KiB decoding alone)",
        out.display(),
        kib("pnj2k_bg.wasm"),
        kib("decode_bg.wasm")
    );

    if test {
        node_tests(&crate_dir, &out)
    } else {
        Ok(())
    }
}

/// Builds the crate for the web, with simd128 on: `whole`, or with none of
/// its features, to decode alone.
fn build(root: &Path, whole: bool) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command.current_dir(root).args([
        "build",
        "--profile",
        "wasm",
        "--locked",
        "--package",
        "pnj2k-wasm",
        "--target",
        TARGET,
    ]);
    if !whole {
        command.arg("--no-default-features");
    }
    // Cargo reads CARGO_ENCODED_RUSTFLAGS before RUSTFLAGS, and RUSTFLAGS
    // before the target's own flags, and takes the first that is set:
    // simd128 is added to that one.
    let simd = ["-C", "target-feature=+simd128"];
    if let Some(flags) = env::var_os("CARGO_ENCODED_RUSTFLAGS") {
        let mut flags = flags
            .into_string()
            .map_err(|_| "CARGO_ENCODED_RUSTFLAGS is not UTF-8")?;
        for flag in simd {
            if !flags.is_empty() {
                flags.push('\x1f');
            }
            flags.push_str(flag);
        }
        command.env("CARGO_ENCODED_RUSTFLAGS", flags);
    } else if let Ok(flags) = env::var("RUSTFLAGS") {
        command.env("RUSTFLAGS", format!("{flags} {}", simd.join(" ")));
    } else {
        command.env(
            "CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS",
            simd.join(" "),
        );
    }
    let status = command.status().map_err(|e| format!("cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "cargo build: {status}; the target is added by `rustup target add {TARGET}`"
        ))
    }
}

/// Checks that the wasm-bindgen on the path is the version the crate links,
/// as the two must be.
fn check_wasm_bindgen(version: &str) -> Result<(), String> {
    let install = format!("cargo install wasm-bindgen-cli --version {version} --locked");
    let out = Command::new("wasm-bindgen")
        .arg("--version")
        .output()
        .map_err(|e| format!("wasm-bindgen: {e}; install it with `{install}`"))?;
    let found = String::from_utf8_lossy(&out.stdout);
    let found = found.trim();
    if found == format!("wasm-bindgen {version}") {
        Ok(())
    } else {
        Err(format!(
            "found {found}, but Cargo.lock holds wasm-bindgen {version}; install it with `{install}`"
        ))
    }
}

/// The version of `package` that Cargo.lock holds.
fn locked_version(root: &Path, package: &str) -> Result<String, String> {
    let path = root.join("Cargo.lock");
    let lock = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = format!("name = \"{package}\"");
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line == name
            && let Some(version) = lines
                .next()
                .and_then(|l| l.strip_prefix("version = \""))
                .and_then(|l| l.strip_suffix('"'))
        {
            return Ok(version.to_owned());
        }
    }
    Err(format!("{} holds no {package}", path.display()))
}

/// Writes `name.js`, `name.d.ts` and `name_bg.wasm` into `out` from the
/// module `wasm`, without its name and producers sections.
fn bindgen(wasm: &Path, out: &Path, name: &str) -> Result<(), String> {
    let status = Command::new("wasm-bindgen")
        .args([
            "--target",
            "web",
            "--remove-name-section",
            "--remove-producers-section",
        ])
        .args(["--out-name", name, "--out-dir"])
        .arg(out)
        .arg(wasm)
        .status()
        .map_err(|e| format!("wasm-bindgen: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wasm-bindgen: {status}"))
    }
}

fn package_json(version: &str) -> String {
    format!(
        r#"{{
  "name": "pnj2k",
  "version": "{version}",
  "description": "JPEG 2000 Part 1 and HTJ2K decoder and encoder, in WebAssembly",
  "license": "MIT OR Apache-2.0",
  "repository": {{
    "type": "git",
    "url": "git+https://github.com/AlchemyViewer/pnj2k.git"
  }},
  "keywords": ["jpeg2000", "j2k", "jp2", "htj2k", "image", "codec", "wasm"],
  "type": "module",
  "main": "./pnj2k.js",
  "types": "./pnj2k.d.ts",
  "exports": {{
    ".": {{
      "types": "./pnj2k.d.ts",
      "default": "./pnj2k.js"
    }},
    "./decode": {{
      "types": "./decode.d.ts",
      "default": "./decode.js"
    }},
    "./pnj2k_bg.wasm": "./pnj2k_bg.wasm",
    "./decode_bg.wasm": "./decode_bg.wasm"
  }},
  "files": [
    "pnj2k.js",
    "pnj2k.d.ts",
    "pnj2k_bg.wasm",
    "pnj2k_bg.wasm.d.ts",
    "decode.js",
    "decode.d.ts",
    "decode_bg.wasm",
    "decode_bg.wasm.d.ts",
    "README.md",
    "LICENSE-MIT",
    "LICENSE-APACHE"
  ],
  "sideEffects": false
}}
"#
    )
}

/// Runs the Node tests on the package at `pkg`.
fn node_tests(crate_dir: &Path, pkg: &Path) -> Result<(), String> {
    let tests = crate_dir.join("tests");
    let mut files: Vec<PathBuf> = fs::read_dir(&tests)
        .map_err(|e| format!("{}: {e}", tests.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".test.mjs"))
        .collect();
    files.sort();
    let status = Command::new("node")
        .arg("--test")
        .args(&files)
        .env("PNJ2K_WASM_PKG", pkg)
        .status()
        .map_err(|e| format!("node: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("node --test: {status}"))
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to)
        .map(drop)
        .map_err(|e| format!("{} to {}: {e}", from.display(), to.display()))
}
