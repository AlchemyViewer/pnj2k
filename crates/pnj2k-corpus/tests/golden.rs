//! Golden outputs, against `tests/golden/digests.tsv`: the digests of the
//! small corpus's pixels and of its codestreams as the encoder makes them,
//! and of what the decoder makes of the codestreams frozen in
//! `tests/golden/frozen`, whole and cut short. The decoder's digests are
//! of frozen bytes, so that they never move with the encoder.
//!
//! A digest that changes fails the test, which lists each change, the
//! encoder's apart from the decoder's. Where a change is intended, run the
//! test again with `PNJ2K_BLESS=1` (and `--features rows`, so that the
//! digests of `decode_rows` are taken too), and commit the file with the
//! change: its diff says which outputs moved. The frozen codestreams are
//! the small corpus as `cargo xtask corpus --scale small --out
//! crates/pnj2k-corpus/tests/golden/frozen` wrote it; they are not written
//! again when the encoder changes.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use pnj2k::decode::{Image, PixelFormat, Pixels, Planes, Reach, Samples};
use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Mode};
use pnj2k_corpus::sha256::{Sha256, hex};
use pnj2k_corpus::{Entry, Scale, entries, pixels};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/digests.tsv");
const FROZEN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/frozen");

const HEADER: &str = "\
# Golden outputs of pnj2k-corpus's small corpus: texture, case, SHA-256, note.
# Regenerate with: PNJ2K_BLESS=1 cargo test -p pnj2k-corpus --features rows --test golden
";

/// A case's digest and a note a reader can follow: the image's format,
/// size and reach, or the error.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Outcome {
    digest: String,
    note: String,
}

/// Which feature a case needs, so that a run without it neither checks nor
/// drops its lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Core,
    Rows,
}

impl Family {
    fn of(case: &str) -> Self {
        if case.starts_with("rows") {
            Self::Rows
        } else {
            Self::Core
        }
    }

    fn enabled(self) -> bool {
        match self {
            Self::Core => true,
            Self::Rows => cfg!(feature = "rows"),
        }
    }
}

fn digest(bytes: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(bytes);
    hex(&s.finish())
}

/// The layers each number of discarded levels holds whole, and whether
/// every packet was.
fn reach_note(reach: &Reach, levels: u8) -> String {
    if reach.is_complete() {
        return "complete".into();
    }
    let layers: Vec<String> = (0..=levels)
        .map(|r| reach.layers(r).map_or("-".into(), |l| l.to_string()))
        .collect();
    format!("layers {}", layers.join("/"))
}

fn image_outcome(image: &Image, levels: u8) -> Outcome {
    let mut s = Sha256::new();
    match image.pixels() {
        Pixels::U8(v) => s.update(v),
        Pixels::U16(v) => v.iter().for_each(|x| s.update(&x.to_le_bytes())),
        other => panic!("pixels of another width: {other:?}"),
    }
    let warnings: Vec<String> = image.warnings().iter().map(|w| format!("{w:?}")).collect();
    let mut note = format!(
        "{:?} {}x{} {}",
        image.format(),
        image.width(),
        image.height(),
        reach_note(image.reach(), levels)
    );
    if !warnings.is_empty() {
        let _ = write!(note, " warnings {}", warnings.join(","));
    }
    Outcome {
        digest: hex(&s.finish()),
        note,
    }
}

fn planes_outcome(planes: &Planes, levels: u8) -> Outcome {
    let mut s = Sha256::new();
    let mut shapes = Vec::new();
    for p in planes.planes() {
        shapes.push(format!("{}x{}", p.width(), p.height()));
        match p.samples() {
            Samples::I32(v) => v.iter().for_each(|x| s.update(&x.to_le_bytes())),
            Samples::I64(v) => v.iter().for_each(|x| s.update(&x.to_le_bytes())),
            Samples::F32(v) => v.iter().for_each(|x| s.update(&x.to_bits().to_le_bytes())),
            Samples::F64(v) => v.iter().for_each(|x| s.update(&x.to_bits().to_le_bytes())),
            other => panic!("samples of another kind: {other:?}"),
        }
    }
    Outcome {
        digest: hex(&s.finish()),
        note: format!(
            "planes {} {}",
            shapes.join(","),
            reach_note(planes.reach(), levels)
        ),
    }
}

fn error_outcome(e: &Error) -> Outcome {
    Outcome {
        digest: "error".into(),
        note: format!("{e:?}"),
    }
}

/// Decodes `data`, parsed in `mode`, as `req` asks.
fn decoded(data: &[u8], mode: Mode, req: &DecodeRequest<'_>, levels: u8) -> Outcome {
    let run = || -> Result<Image, Error> {
        let cs = Codestream::parse(data, mode)?;
        Decoder::new().decode(&cs, data, req)
    };
    match run() {
        Ok(image) => image_outcome(&image, levels),
        Err(e) => error_outcome(&e),
    }
}

/// The prefixes a viewer holds of a texture: its first fetch of 600
/// bytes, 2,000 bytes, and a quarter and a half of it, each where it is
/// shorter than the whole.
fn prefixes(len: usize) -> Vec<(String, usize)> {
    [
        ("600".to_string(), 600),
        ("2000".to_string(), 2000),
        ("25%".to_string(), len / 4),
        ("50%".to_string(), len / 2),
    ]
    .into_iter()
    .filter(|&(_, n)| n < len)
    .collect()
}

/// What a frozen codestream's main header says of it.
struct Texture {
    width: u32,
    height: u32,
    channels: u16,
    reversible: bool,
}

impl Texture {
    fn of(bytes: &[u8]) -> Self {
        let info = pnj2k::probe(bytes).expect("a frozen codestream's header");
        Self {
            width: info.width,
            height: info.height,
            channels: info.components,
            reversible: info.reversible,
        }
    }
}

/// The request every pixel case starts from: the first four components
/// of a texture of five, which pixels of no format hold.
fn base(t: &Texture) -> DecodeRequest<'static> {
    let req = DecodeRequest::new();
    if t.channels > 4 {
        req.components(0..4)
    } else {
        req
    }
}

/// The encoder's cases of `entry`: its pixels, and the codestream `bytes`
/// it encodes to.
fn encoder_cases(entry: &Entry, px: &[u8], bytes: &[u8]) -> Vec<(String, Outcome)> {
    vec![
        (
            "source".to_string(),
            Outcome {
                digest: digest(px),
                note: format!("{}x{}x{}", entry.width, entry.height, entry.channels),
            },
        ),
        (
            "encode".to_string(),
            Outcome {
                digest: digest(bytes),
                note: format!("{} bytes", bytes.len()),
            },
        ),
    ]
}

/// The decoder's cases of the frozen codestream `bytes`.
fn decoder_cases(bytes: &[u8]) -> Vec<(String, Outcome)> {
    let texture = Texture::of(bytes);
    let entry = &texture;
    let levels = pnj2k::probe(bytes).map_or(0, |info| info.levels);
    let mut out = Vec::new();
    let lenient = |req: &DecodeRequest<'_>| decoded(bytes, Mode::Lenient, req, levels);
    let new = || base(entry);
    out.push(("full".into(), lenient(&new())));
    out.push(("flip".into(), lenient(&new().flip_rows(true))));
    for r in [1, 3, 5] {
        if r <= levels {
            out.push((format!("reduce{r}"), lenient(&new().reduce(r))));
        }
    }
    out.push(("layers1".into(), lenient(&new().layers(1))));
    if entry.width >= 4 && entry.height >= 4 {
        let (w, h) = (entry.width, entry.height);
        let req = new().region(w / 4, h / 4, w / 2, h / 2);
        out.push(("region".into(), lenient(&req)));
    }
    if !entry.reversible {
        out.push(("float".into(), lenient(&new().fixed_point(false))));
    }
    if entry.channels < 4 {
        let rgba = || new().format(PixelFormat::Rgba8);
        out.push(("rgba8".into(), lenient(&rgba())));
        out.push(("rgba8-reduce1".into(), lenient(&rgba().reduce(1))));
        let half = &bytes[..bytes.len() / 2];
        let outcome = decoded(half, Mode::Lenient, &rgba(), levels);
        out.push(("rgba8-prefix50%".into(), outcome));
    }
    let planes = Codestream::parse(bytes, Mode::Lenient)
        .and_then(|cs| Decoder::new().decode_planes(&cs, bytes, &DecodeRequest::new()));
    let outcome = match planes {
        Ok(p) => planes_outcome(&p, levels),
        Err(e) => error_outcome(&e),
    };
    out.push(("planes".into(), outcome));
    for (name, n) in prefixes(bytes.len()) {
        let prefix = &bytes[..n];
        let outcome = decoded(prefix, Mode::Lenient, &base(entry), levels);
        out.push((format!("prefix{name}"), outcome));
    }
    let half = &bytes[..bytes.len() / 2];
    out.push((
        "strict50%".into(),
        decoded(half, Mode::Strict, &base(entry), levels),
    ));
    #[cfg(feature = "rows")]
    rows::cases(entry, bytes, levels, &mut out);
    out
}

#[cfg(feature = "rows")]
mod rows {
    use pnj2k::decode::{Mips, RowSink, Rows};
    use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Mode};
    use pnj2k_corpus::sha256::{Sha256, hex};

    use super::{Outcome, error_outcome, prefixes, reach_note};

    /// The mip levels of a decode of `cs`: down to a pixel.
    fn mip_count(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<u8, Error> {
        let (w, h) = cs.mip_size(req, 0)?;
        Ok((32 - w.max(h).leading_zeros()) as u8)
    }

    /// Takes every band's level, place, size, format and pixels.
    struct Digest(Sha256, u32);

    impl RowSink for Digest {
        fn rows(&mut self, rows: Rows<'_>) -> Result<(), Error> {
            let head = format!(
                "{} {} {}x{} {:?}\n",
                rows.level(),
                rows.top(),
                rows.width(),
                rows.height(),
                rows.format()
            );
            self.0.update(head.as_bytes());
            for k in 0..rows.height() {
                self.0.update(rows.row(k));
            }
            self.1 += 1;
            Ok(())
        }
    }

    fn rows_outcome(data: &[u8], req: &DecodeRequest<'_>, levels: u8) -> Outcome {
        let run = || -> Result<Outcome, Error> {
            let cs = Codestream::parse(data, Mode::Lenient)?;
            let req = req.clone();
            let mips = mip_count(&cs, &req)?;
            let mut sink = Digest(Sha256::new(), 0);
            let decoded =
                Decoder::new().decode_rows(&cs, data, &req, mips, &Mips::new(), &mut sink)?;
            Ok(Outcome {
                digest: hex(&sink.0.finish()),
                note: format!(
                    "{} bands of {mips} levels {}",
                    sink.1,
                    reach_note(decoded.reach(), levels)
                ),
            })
        };
        run().unwrap_or_else(|e| error_outcome(&e))
    }

    pub(super) fn cases(
        entry: &super::Texture,
        bytes: &[u8],
        levels: u8,
        out: &mut Vec<(String, Outcome)>,
    ) {
        let req = super::base(entry);
        out.push(("rows".into(), rows_outcome(bytes, &req, levels)));
        for (name, n) in prefixes(bytes.len()) {
            out.push((
                format!("rows-prefix{name}"),
                rows_outcome(&bytes[..n], &req, levels),
            ));
        }
    }
}

type Lines = BTreeMap<(String, String), Outcome>;

fn read_golden(path: &Path) -> Lines {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Lines::new();
    };
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|l| {
            let f: Vec<&str> = l.splitn(4, '\t').collect();
            assert_eq!(f.len(), 4, "a golden line of four fields: {l}");
            (
                (f[0].to_string(), f[1].to_string()),
                Outcome {
                    digest: f[2].to_string(),
                    note: f[3].to_string(),
                },
            )
        })
        .collect()
}

fn write_golden(path: &Path, lines: &Lines) {
    let mut s = HEADER.to_string();
    for ((entry, case), o) in lines {
        let _ = writeln!(s, "{entry}\t{case}\t{}\t{}", o.digest, o.note);
    }
    std::fs::create_dir_all(path.parent().expect("the file's directory")).expect("the directory");
    std::fs::write(path, s).expect("the golden file written");
}

#[test]
fn outputs_match_their_golden_digests() {
    let path = Path::new(FILE);
    let golden = read_golden(path);
    let mut computed = Lines::new();
    for entry in entries(Scale::Small) {
        let px = pixels(&entry);
        let bytes = entry.encode_pixels(&px).expect("the corpus encodes");
        for (case, outcome) in encoder_cases(&entry, &px, &bytes) {
            computed.insert((entry.name.clone(), case), outcome);
        }
    }
    let mut frozen: Vec<_> = std::fs::read_dir(FROZEN)
        .expect("the frozen codestreams")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "j2c"))
        .collect();
    frozen.sort();
    assert!(frozen.len() >= 30, "{} frozen codestreams", frozen.len());
    for path in frozen {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let bytes = std::fs::read(&path).unwrap();
        for (case, outcome) in decoder_cases(&bytes) {
            assert!(
                computed
                    .insert((name.clone(), case.clone()), outcome)
                    .is_none(),
                "{name} {case} twice"
            );
        }
    }
    // The lines of the cases this run takes: those of the features it has.
    let checked = |key: &(String, String)| Family::of(&key.1).enabled();
    let mut encoder = Vec::new();
    let mut decoder = Vec::new();
    let mut added = Vec::new();
    let mut gone = Vec::new();
    for (key, now) in &computed {
        match golden.get(key) {
            Some(was) if was == now => {}
            Some(was) => {
                let line = format!(
                    "{} {}: {} ({}) -> {} ({})",
                    key.0, key.1, was.digest, was.note, now.digest, now.note
                );
                if key.1 == "encode" || key.1 == "source" {
                    encoder.push(line);
                } else {
                    decoder.push(line);
                }
            }
            None => added.push(format!("{} {}", key.0, key.1)),
        }
    }
    for key in golden.keys().filter(|k| checked(k)) {
        if !computed.contains_key(key) {
            gone.push(format!("{} {}", key.0, key.1));
        }
    }
    if std::env::var_os("PNJ2K_BLESS").is_some() {
        let mut merged: Lines = golden.into_iter().filter(|(k, _)| !checked(k)).collect();
        merged.extend(computed);
        write_golden(path, &merged);
        return;
    }
    let mut report = String::new();
    for (title, list) in [
        (
            "decoder output changed, on the frozen codestreams",
            &decoder,
        ),
        ("encoder output changed", &encoder),
        ("cases with no golden digest", &added),
        ("golden digests no case gives", &gone),
    ] {
        if !list.is_empty() {
            let _ = writeln!(report, "{title} ({}):", list.len());
            for l in list {
                let _ = writeln!(report, "  {l}");
            }
        }
    }
    assert!(
        report.is_empty(),
        "{report}\nWhere the change is intended, run again with PNJ2K_BLESS=1 \
         (and --features rows) and commit tests/golden/digests.tsv with it."
    );
}
