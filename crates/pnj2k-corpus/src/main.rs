//! `pnj2k-corpus`: writes a corpus of generated textures as codestreams,
//! with a manifest of each one's kind, size, coding and digests
//! (`cargo xtask corpus`).

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use pnj2k::{Codestream, Mode};
use pnj2k_corpus::{Entry, Scale, entries, pixels, sha256};

const USAGE: &str = "\
usage: pnj2k-corpus [--scale small|full] [--out <dir>]

Writes each texture of the corpus as <dir>/<name>.j2c, and manifest.tsv
and manifest.json beside them (default: --scale full, --out corpus).
<dir> may hold no codestream but the corpus's own.";

/// The extensions of the codestreams the repository's tools read.
const EXTENSIONS: [&str; 6] = ["j2c", "j2k", "jpc", "jp2", "jph", "jhc"];

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pnj2k-corpus: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut scale = Scale::Full;
    let mut out = PathBuf::from("corpus");
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--scale" => {
                scale = match args.next().as_deref() {
                    Some("small") => Scale::Small,
                    Some("full") => Scale::Full,
                    _ => return Err(format!("--scale takes small or full\n{USAGE}")),
                };
            }
            "--out" => out = args.next().ok_or(USAGE)?.into(),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let all = entries(scale);
    let tsv = out.join("manifest.tsv");
    let json = out.join("manifest.json");
    holds_no_other(&out, &all)?;
    // The manifests are written last, so a run cut short leaves none.
    for manifest in [&tsv, &json] {
        remove(manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    }
    let mut rows = Vec::with_capacity(all.len());
    for (i, e) in all.iter().enumerate() {
        let px = pixels(e);
        let bytes = e
            .encode_pixels(&px)
            .map_err(|err| format!("{}: {err}", e.name))?;
        let file = format!("{}.j2c", e.name);
        let path = out.join(&file);
        fs::write(&path, &bytes).map_err(|err| format!("{}: {err}", path.display()))?;
        let row = Row::of(e, file, &px, &bytes)?;
        eprintln!(
            "[{}/{}] {} {} bytes, {} layers",
            i + 1,
            all.len(),
            e.name,
            bytes.len(),
            row.layers
        );
        rows.push(row);
    }
    let scale = match scale {
        Scale::Small => "small",
        Scale::Full => "full",
    };
    fs::write(&tsv, tsv_of(&all, &rows)).map_err(|e| format!("{}: {e}", tsv.display()))?;
    fs::write(&json, json_of(scale, &all, &rows))
        .map_err(|e| format!("{}: {e}", json.display()))?;
    eprintln!(
        "{} textures, {} bytes, in {}",
        rows.len(),
        rows.iter().map(|r| r.bytes).sum::<usize>(),
        out.display()
    );
    Ok(())
}

/// Fails if `dir` holds a codestream that is none of `all`'s. Some tools
/// read every codestream of a corpus's directory, whatever its manifest
/// lists.
fn holds_no_other(dir: &Path, all: &[Entry]) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", dir.display());
    for file in fs::read_dir(dir).map_err(failed)? {
        let path = file.map_err(failed)?.path();
        let codestream = path
            .extension()
            .is_some_and(|x| EXTENSIONS.iter().any(|e| x.eq_ignore_ascii_case(e)));
        let own = path.extension().is_some_and(|x| x == "j2c")
            && path
                .file_stem()
                .is_some_and(|s| all.iter().any(|e| s == e.name.as_str()));
        if codestream && !own {
            return Err(format!(
                "{} is not of this corpus: name an empty directory",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Removes the file at `path`, if there is one.
fn remove(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// What the manifest says of a texture besides its entry's fields.
struct Row {
    file: String,
    bytes: usize,
    layers: u16,
    levels: u8,
    /// The bytes from the codestream's start that hold each layer whole at
    /// full resolution.
    layer_ends: Vec<usize>,
    source: String,
    digest: String,
}

impl Row {
    fn of(e: &Entry, file: String, px: &[u8], bytes: &[u8]) -> Result<Self, String> {
        let info = pnj2k::probe(bytes).map_err(|err| format!("{}: {err}", e.name))?;
        let layer_ends = (1..=info.layers)
            .map(|layer| layer_end(bytes, layer))
            .collect();
        Ok(Self {
            file,
            bytes: bytes.len(),
            layers: info.layers,
            levels: info.levels,
            layer_ends,
            source: sha256::hex(&sha256::digest(px)),
            digest: sha256::hex(&sha256::digest(bytes)),
        })
    }
}

/// Whether the first `n` bytes of `bytes` hold `layer` layers whole at
/// full resolution.
fn holds(bytes: &[u8], n: usize, layer: u16) -> bool {
    let prefix = &bytes[..n];
    Codestream::parse(prefix, Mode::Lenient)
        .and_then(|cs| cs.reach(prefix))
        .is_ok_and(|reach| reach.layers(0).is_some_and(|l| l >= layer))
}

/// The shortest prefix of `bytes` that holds `layer` layers whole: a
/// longer prefix never holds fewer.
fn layer_end(bytes: &[u8], layer: u16) -> usize {
    let (mut lo, mut hi) = (0, bytes.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if holds(bytes, mid, layer) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// The manifest as the repository's corpus tools read one
/// (CONTRIBUTING.md, Measuring): a header row, then a row a texture, the
/// file first; `wavelet` as COD has it, 1 for the 5/3 and 0 for the 9/7;
/// `oddities` empty.
fn tsv_of(all: &[Entry], rows: &[Row]) -> String {
    let mut s = String::from(
        "file\tname\tkind\twidth\theight\tchannels\twavelet\tcoding\tclass\tlayers\tlevels\tbytes\tlayer_ends\tweight\toddities\tsource_sha256\tsha256\n",
    );
    for (e, r) in all.iter().zip(rows) {
        let ends: Vec<String> = r.layer_ends.iter().map(usize::to_string).collect();
        let _ = writeln!(
            s,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.8}\t\t{}\t{}",
            r.file,
            e.name,
            e.kind.name(),
            e.width,
            e.height,
            e.channels,
            u8::from(e.reversible),
            e.coding.name(),
            e.class(),
            r.layers,
            r.levels,
            r.bytes,
            ends.join(","),
            e.weight,
            r.source,
            r.digest
        );
    }
    s
}

fn json_of(scale: &str, all: &[Entry], rows: &[Row]) -> String {
    let mut s = format!(
        "{{\n  \"generator\": \"pnj2k-corpus\",\n  \"scale\": \"{scale}\",\n  \"pnj2k\": \"{}\",\n  \"textures\": [\n",
        env!("CARGO_PKG_VERSION")
    );
    for (i, (e, r)) in all.iter().zip(rows).enumerate() {
        let ends: Vec<String> = r.layer_ends.iter().map(usize::to_string).collect();
        let _ = write!(
            s,
            "    {{\"name\": \"{}\", \"file\": \"{}\", \"kind\": \"{}\", \"width\": {}, \"height\": {}, \
             \"channels\": {}, \"reversible\": {}, \"coding\": \"{}\", \"class\": {}, \"layers\": {}, \
             \"levels\": {}, \"bytes\": {}, \"layer_ends\": [{}], \"weight\": {:.8}, \
             \"source_sha256\": \"{}\", \"sha256\": \"{}\"}}",
            e.name,
            r.file,
            e.kind.name(),
            e.width,
            e.height,
            e.channels,
            e.reversible,
            e.coding.name(),
            e.class(),
            r.layers,
            r.levels,
            r.bytes,
            ends.join(", "),
            e.weight,
            r.source,
            r.digest
        );
        s.push_str(if i + 1 < rows.len() { ",\n" } else { "\n" });
    }
    s.push_str("  ]\n}\n");
    s
}
