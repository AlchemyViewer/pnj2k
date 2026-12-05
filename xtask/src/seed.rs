//! `cargo xtask seed`: the corpora of the fuzz targets that read
//! codestreams (`parse`, `decode`, `extend`, `region`, `transcode` and
//! `oracles`), seeded with every JPEG 2000 file of the test data `cargo
//! xtask testdata` fetches, the conformance files, the nonregression
//! files, and the HTJ2K test codestreams, HiFi codestreams and JPH files,
//! each in the layout its target reads (CONTRIBUTING.md, "Fuzzing").
//!
//! `parse` takes a file as it is; `decode`, `extend`, `region` and
//! `oracles` take it behind parameter bytes that decode it at full
//! resolution in lenient mode, and `transcode` behind bytes that transcode
//! it whole to one layer; `encode` and `encode_params` read images, `icc`
//! ICC profiles, `cli_read` image files and `capi` its own layout, and are
//! left alone. A seed is named after its directory and file, so seeding
//! again overwrites the same seeds and keeps the rest of a corpus. Files
//! larger than `--max-bytes` are skipped: libFuzzer sizes its inputs by
//! its corpus, and the targets' limits refuse such images anyway.

use std::fs;
use std::path::{Path, PathBuf};

/// Each target's parameter bytes, put before the codestream.
const TARGETS: [(&str, &[u8]); 6] = [
    ("parse", &[]),
    // Lenient, pixels, every layer, the whole data; 255 also sets the bit
    // that asks for the 9/7 in fixed point.
    ("decode", &[0x00, 0xff]),
    // Cut at a third and two thirds, no discard, pixels, one thread.
    ("extend", &[0x55, 0xaa, 0x00]),
    // As decode's, then a region a third of the image wide and half of it
    // high, from a third of the way across and a quarter of the way down,
    // on two threads.
    ("region", &[0x00, 0xff, 0x55, 0x40, 0x55, 0x80, 0x01]),
    // One layer, no magnitude bound, one thread; the whole data.
    ("transcode", &[0x00, 0xff]),
    // Into a caller's buffer, no discard, floating point, 8 bits, lenient;
    // the whole data; rows top down, each at its length.
    ("oracles", &[0x00, 0xff, 0x00]),
];

/// The directories of the test data that hold JPEG 2000 files, and those
/// of the HTJ2K test codestreams.
const SOURCES: [&str; 2] = ["input/conformance", "input/nonregression"];
const HTJ2K_SOURCES: [&str; 4] = [
    "htj2k_bsets_profile0",
    "htj2k_bsets_profile1",
    "testfiles_jph",
    "codestreams_hifi",
];

const EXTENSIONS: [&str; 6] = ["j2k", "j2c", "jpc", "jp2", "jph", "jhc"];

pub(crate) fn run(args: &[&str], root: &Path) -> Result<(), String> {
    let mut data = std::env::var_os("PNJ2K_CONFORMANCE").map_or_else(
        || root.join("target").join("test-data").join("openjpeg-data"),
        PathBuf::from,
    );
    let mut htj2k = std::env::var_os("PNJ2K_HTJ2K_CONFORMANCE").map_or_else(
        || {
            root.join("target")
                .join("test-data")
                .join("htj2k-codestreams")
        },
        PathBuf::from,
    );
    let mut out = root.join("fuzz").join("corpus");
    let mut max_bytes = 1u64 << 20;
    let mut it = args.iter();
    while let Some(&arg) = it.next() {
        let mut value = || it.next().copied().ok_or(format!("{arg} needs a value"));
        match arg {
            "--data" => data = PathBuf::from(value()?),
            "--htj2k-data" => htj2k = PathBuf::from(value()?),
            "--out" => out = PathBuf::from(value()?),
            "--max-bytes" => {
                max_bytes = value()?.parse().map_err(|e| format!("--max-bytes: {e}"))?;
            }
            _ => return Err(format!("seed: unknown argument {arg}")),
        }
    }
    let mut files = Vec::new();
    let sources = SOURCES.iter().map(|s| (&data, s));
    for (data, source) in sources.chain(HTJ2K_SOURCES.iter().map(|s| (&htj2k, s))) {
        let dir = data.join(source);
        if !dir.is_dir() {
            return Err(format!(
                "{} is missing: run `cargo xtask testdata`",
                dir.display()
            ));
        }
        let prefix = source.rsplit('/').next().unwrap_or(source);
        collect(&dir, prefix, &mut files)?;
    }
    files.sort();
    for (target, _) in TARGETS {
        let dir = out.join(target);
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let (mut seeded, mut skipped) = (0usize, 0usize);
    for (name, path) in &files {
        let len = fs::metadata(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .len();
        if len > max_bytes {
            skipped += 1;
            continue;
        }
        let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        for (target, params) in TARGETS {
            let seed = out.join(target).join(name);
            let mut input = params.to_vec();
            input.extend_from_slice(&bytes);
            fs::write(&seed, input).map_err(|e| format!("{}: {e}", seed.display()))?;
        }
        seeded += 1;
    }
    println!(
        "seeded {} with {seeded} files, skipped {skipped} over {max_bytes} bytes",
        out.display()
    );
    Ok(())
}

/// Every JPEG 2000 file under `dir`, with the seed name it takes: its path
/// below `dir`, each directory joined by `-`, after `prefix`.
fn collect(dir: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            collect(&path, &format!("{prefix}-{name}"), files)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        {
            files.push((format!("{prefix}-{name}"), path));
        }
    }
    Ok(())
}
