//! Development tasks for the pnj2k workspace, run as `cargo xtask <task>`.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

mod ctest;
mod fuzzcov;
mod seed;
mod testdata;
mod wasm;

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  header            write crates/pnj2k-capi/include/pnj2k.h from the C API
  header --check    fail if the committed header differs from the C API
  c-test            build the C API's static library and run the C program
                    that calls every function in its header
  c-test --asan     the same, the library and the program both built with
                    AddressSanitizer; needs a nightly toolchain with
                    rust-src (cargo +nightly xtask c-test --asan)
  c-test --mimalloc the same, the library built with its `mimalloc` feature
  fuzz-coverage [--corpus <dir>] [<target>...]
                    run every fuzz target's corpus (default: each fuzz
                    directory's corpus/<target>; with --corpus,
                    <dir>/<target>) under coverage instrumentation and
                    report which of the library and the C API they reach,
                    into target/fuzz-coverage; needs a nightly toolchain
                    with llvm-tools and cargo-fuzz
  testdata [--dir <dir>] [--htj2k-dir <dir>]
                    fetch OpenJPEG's test data: the ISO/IEC 15444-4
                    conformance files and reference images, and its
                    nonregression files and header dumps (default:
                    target/test-data/openjpeg-data); and the JPEG
                    committee's HTJ2K test codestreams, HiFi codestreams
                    and JPH files (default:
                    target/test-data/htj2k-codestreams);
                    `conformance` is the same task under its older name
  seed [--data <dir>] [--htj2k-data <dir>] [--out <dir>] [--max-bytes <n>]
                    seed the corpora of the fuzz targets that read
                    codestreams (parse, decode, extend, region,
                    transcode) with the JPEG 2000 files of the test data
                    at <dir> (default:
                    PNJ2K_CONFORMANCE, else target/test-data/openjpeg-data)
                    and of the HTJ2K test codestreams (default:
                    PNJ2K_HTJ2K_CONFORMANCE, else
                    target/test-data/htj2k-codestreams) in <dir> (default:
                    fuzz/corpus), skipping files over <n> bytes (default:
                    1048576)
  wasm [--out <dir>] [--test]
                    build the JavaScript package of crates/pnj2k-wasm
                    into <dir> (default: target/wasm/pkg): the crate in
                    the wasm profile for wasm32-unknown-unknown with
                    simd128, whole and decoding alone, then wasm-bindgen
                    --target web for each; needs that target (rustup
                    target add wasm32-unknown-unknown) and wasm-bindgen-cli
                    at the version Cargo.lock holds; with --test, run the
                    package's Node tests on it (Node 20 or later)
  corpus [--scale small|full] [--out <dir>]
                    generate textures in the mix of a Second Life viewer's
                    cache, encoded as codestreams with a manifest
                    (manifest.tsv, manifest.json): small is the golden
                    tests' 40, full the benchmarks' 160 (default: full,
                    into target/corpus/<scale>)
  baseline <sample dir> [options]
                    time pnj2k and the reference decoders on a sample, in
                    release, on one thread or with --threads <n,...> over
                    several; --mimalloc gives its Rust code that allocator;
                    needs PNJ2K_OPENJPEG_DIR (see CONTRIBUTING.md)
  help              show this message
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["header"] => header(false),
        ["header", "--check"] => header(true),
        ["c-test"] => ctest::run(&workspace_root(), false, false),
        ["c-test", "--asan"] => ctest::run(&workspace_root(), true, false),
        ["c-test", "--mimalloc"] => ctest::run(&workspace_root(), false, true),
        ["fuzz-coverage", rest @ ..] => fuzzcov::run(rest, &workspace_root()),
        ["testdata" | "conformance", rest @ ..] => testdata::run(rest, &workspace_root()),
        ["seed", rest @ ..] => seed::run(rest, &workspace_root()),
        ["wasm", rest @ ..] => wasm::run(rest, &workspace_root()),
        ["baseline", rest @ ..] => baseline(rest),
        ["corpus", rest @ ..] => corpus(rest),
        [] | ["help" | "--help" | "-h"] => {
            print!("{USAGE}");
            Ok(())
        }
        _ => Err(format!("unknown task: {}\n\n{USAGE}", args.join(" "))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Runs the oracle's timing harness in release with every reference built,
/// and with mimalloc as its Rust code's allocator where `--mimalloc` is
/// among `args`; the harness is given the others.
fn baseline(args: &[&str]) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let features = if args.contains(&"--mimalloc") {
        "all,mimalloc"
    } else {
        "all"
    };
    let status = Command::new(cargo)
        .current_dir(workspace_root())
        .args(["run", "--quiet", "--release", "--package", "pnj2k-oracle"])
        .args(["--features", features, "--bin", "baseline", "--"])
        .args(args.iter().filter(|a| **a != "--mimalloc"))
        .status()
        .map_err(|e| format!("cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("baseline: {status}"))
    }
}

/// Runs the corpus generator in release, writing into
/// `target/corpus/<scale>` unless `args` name a directory.
fn corpus(args: &[&str]) -> Result<(), String> {
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let root = workspace_root();
    let mut command = Command::new(cargo);
    command
        .current_dir(&root)
        .args([
            "run",
            "--quiet",
            "--release",
            "--package",
            "pnj2k-corpus",
            "--",
        ])
        .args(args);
    if !args.contains(&"--out") {
        // The last `--scale` is the one the generator takes.
        let scale = args
            .iter()
            .rposition(|a| *a == "--scale")
            .and_then(|i| args.get(i + 1))
            .copied()
            .unwrap_or("full");
        command
            .arg("--out")
            .arg(root.join("target").join("corpus").join(scale));
    }
    let status = command.status().map_err(|e| format!("cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("corpus: {status}"))
    }
}

fn workspace_root() -> PathBuf {
    let xtask = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask.parent().unwrap_or(xtask).to_path_buf()
}

/// Generates the C header with cbindgen, then writes it or checks the
/// committed copy against it.
fn header(check: bool) -> Result<(), String> {
    let crate_dir = workspace_root().join("crates").join("pnj2k-capi");
    let config = cbindgen::Config::from_file(crate_dir.join("cbindgen.toml"))?;
    let bindings = cbindgen::Builder::new()
        .with_crate(&crate_dir)
        .with_config(config)
        .generate()
        .map_err(|e| format!("cbindgen: {e}"))?;
    let mut generated = Vec::new();
    bindings.write(&mut generated);

    let path = crate_dir.join("include").join("pnj2k.h");
    if check {
        let committed = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if committed != generated {
            return Err(format!(
                "{} is stale: run `cargo xtask header`",
                path.display()
            ));
        }
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(&path, &generated).map_err(|e| format!("{}: {e}", path.display()))
}
