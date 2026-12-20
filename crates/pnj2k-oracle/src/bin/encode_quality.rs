//! Compares encoders on a corpus of textures decoded at full quality: each
//! image encoded in Second Life's upload profile by pnj2k (in several
//! configurations), OpenJPEG as an OpenJPEG-based viewer uploads, and the
//! resilience reference's encoder in `PNJ2K_REF_ENCODE`; each codestream
//! cut at every quality layer's byte target and decoded at full size and
//! with levels discarded; each decode scored with PSNR, SSIM and
//! SSIMULACRA 2 against the original (reduced exactly for a discard,
//! `pnj2k_oracle::quality::reduced`). A cut at a target is what a fetch of
//! that many bytes gets: pnj2k ends each layer at or under its target, but
//! OpenJPEG's rate allocation lands either side of it, and where its layer
//! ends past the target the cut drops the tail of that layer's packets. So
//! each codestream is scored a second time, in PSNR, to where its own
//! layer ends whole (`PSNRend`, `bytesend`, `dPSNRend`), and both readings
//! are printed. `--check` also decodes every pnj2k codestream in pnj2k's
//! strict mode, in OpenJPEG and with the resilience reference's decoder in
//! `PNJ2K_REF_DECODE`, and compares the decodes: within 2 code values, and
//! exactly for a lossless (reversible) encode.
//!
//! ```text
//! encode_quality <corpus dir> [--encoders pnj2k,openjpeg-w,...] [--threads 16]
//!                [--every 1] [--limit 0] [--discards 0,1,2,3] [--raw out.tsv]
//!                [--no-ssimulacra2] [--check] [--time] [--sizes out.tsv]
//! ```
//!
//! Encoders: `pnj2k` (the defaults), `pnj2k-off`, `pnj2k-chroma`,
//! `pnj2k-d<pixels per degree>`, `pnj2k-plt` (packet lengths), `pnj2k-nocap`
//! (no quality cap, which the preset has not had since 3af681e, so the
//! preset itself), `pnj2k-cw<w1>/<w2>/...` (chroma weights by level, the
//! last repeated), and any of those joined with `+plt`, `+nocap`,
//! `+noskip` (every pass coded), `+bypass` (selective arithmetic coding
//! bypass), `+ht` (HT code-blocks, one HT set each), `+htsets` (with it,
//! several), `+strength<s>` (the weighting's strength), `+alpha<w>`
//! (alpha's weight), `+lossless`, `+data` or `+normal` (the content);
//! `openjpeg` (no weights), `openjpeg-w` (the viewer's component weights);
//! `ref`. `--sizes` writes each pnj2k encode's header and packet length
//! bytes and each layer's end.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use pnj2k::{
    Codestream, DecodeRequest, EncodeParams, ImageRef, Mode,
    decode::PixelFormat,
    encode::{Content, Markers, Weighting},
};
use pnj2k_oracle::command::{Command, EncodeCommand};
use pnj2k_oracle::quality::{self, Image};
use pnj2k_oracle::{Decoder, openjpeg};

struct Args {
    dir: PathBuf,
    encoders: Vec<String>,
    threads: usize,
    every: usize,
    limit: usize,
    discards: Vec<u8>,
    raw: Option<PathBuf>,
    ssimulacra2: bool,
    check: bool,
    time: bool,
    sizes: Option<PathBuf>,
}

fn args() -> Result<Args, String> {
    let mut it = std::env::args().skip(1);
    let mut a = Args {
        dir: PathBuf::new(),
        encoders: vec!["pnj2k".into(), "openjpeg-w".into()],
        threads: 16,
        every: 1,
        limit: 0,
        discards: vec![0, 1, 2, 3],
        raw: None,
        ssimulacra2: true,
        check: false,
        time: false,
        sizes: None,
    };
    let mut dir = None;
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--encoders" => a.encoders = value()?.split(',').map(str::to_owned).collect(),
            "--threads" => a.threads = value()?.parse().map_err(|e| format!("{e}"))?,
            "--every" => a.every = value()?.parse().map_err(|e| format!("{e}"))?,
            "--limit" => a.limit = value()?.parse().map_err(|e| format!("{e}"))?,
            "--discards" => {
                a.discards = value()?
                    .split(',')
                    .map(|d| d.parse().map_err(|e| format!("{e}")))
                    .collect::<Result<_, _>>()?;
            }
            "--raw" => a.raw = Some(value()?.into()),
            "--no-ssimulacra2" => a.ssimulacra2 = false,
            "--check" => a.check = true,
            "--time" => a.time = true,
            "--sizes" => a.sizes = Some(value()?.into()),
            _ if dir.is_none() => dir = Some(PathBuf::from(&arg)),
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    a.dir = dir.ok_or("a corpus directory")?;
    Ok(a)
}

/// One texture of the manifest.
struct Texture {
    file: String,
}

/// One score: an encoder's codestream cut at a layer's target, decoded at a
/// discard.
#[derive(Clone, Debug)]
struct Row {
    file: String,
    width: u32,
    height: u32,
    channels: u8,
    encoder: String,
    layer: usize,
    target: u32,
    last: bool,
    /// The bytes of the cut: the target, or the whole codestream where it
    /// is shorter.
    bytes: usize,
    /// Where the encoder's own layer ends whole, which may lie past the
    /// target: OpenJPEG's rate allocation lands either side of it.
    end_bytes: usize,
    discard: u8,
    psnr: f64,
    /// The PSNR of the decode of the layer whole, to its end.
    end_psnr: f64,
    ssim: f64,
    ssimulacra2: f64,
    encode_ms: f64,
}

/// pnj2k's parameters for an encoder name, or `None` for another encoder.
fn pnj2k_params(name: &str) -> Option<EncodeParams> {
    // Options join with '+'; chroma weights by level with '/'.
    let mut parts = name.split('+');
    let base = parts.next()?;
    let mut p = EncodeParams::second_life().into_builder();
    match base {
        "pnj2k" => {}
        "pnj2k-off" => p = p.weighting(Weighting::Off),
        "pnj2k-chroma" => p = p.weighting(Weighting::Chroma),
        "pnj2k-plt" => p = p.markers(Markers::PLT),
        "pnj2k-nocap" => p = p.quality_cap(None),
        d if d.starts_with("pnj2k-cw") => {
            let w: Vec<f64> = d["pnj2k-cw".len()..]
                .split('/')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .ok()?;
            let mut all = [1.0; 5];
            for (i, a) in all.iter_mut().enumerate() {
                *a = *w.get(i).or(w.last())?;
            }
            p = p.chroma_weights(Some(all));
        }
        d if d.starts_with("pnj2k-d") => {
            let ppd: f32 = d["pnj2k-d".len()..].parse().ok()?;
            p = p.weighting(Weighting::Distance(ppd));
        }
        _ => return None,
    }
    for extra in parts {
        match extra {
            "plt" => p = p.markers(Markers::PLT),
            "nocap" => p = p.quality_cap(None),
            "noskip" => p = p.pass_skipping(false),
            "bypass" => p = p.bypass(true),
            "ht" => p = p.block_style(pnj2k::encode::BlockStyle::HT),
            "htsets" => p = p.ht_sets(pnj2k::encode::HtSets::Multiple),
            "off" => p = p.weighting(Weighting::Off),
            s if s.starts_with("strength") => {
                p = p.weighting_strength(s["strength".len()..].parse().ok()?);
            }
            a if a.starts_with("alpha") => {
                p = p.alpha_weight(a["alpha".len()..].parse().ok()?);
            }
            "lossless" => p = p.reversible(true),
            "data" => p = p.content(Content::Data),
            "normal" => p = p.content(Content::Normal),
            _ => return None,
        }
    }
    p.build().ok()
}

/// Each layer's byte target, as the viewer's upload sets them for an image
/// of these dimensions: 600, 2000, four times more up to an eighth of the
/// raw image, and the eighth.
fn targets(width: u32, height: u32, channels: u8) -> Vec<u32> {
    let raw = u64::from(width) * u64::from(height) * u64::from(channels);
    let max = raw / 8;
    let mut t = vec![600u64];
    let mut b = 2000u64;
    while b < max {
        t.push(b);
        b *= 4;
    }
    if *t.last().unwrap() < max {
        t.push(max);
    }
    t.into_iter().map(|v| v as u32).collect()
}

/// Where each quality layer of `bytes` ends whole, as pnj2k reads its
/// packets; empty where it does not parse.
fn layer_ends(bytes: &[u8]) -> Vec<u64> {
    Codestream::parse(bytes, Mode::Lenient)
        .and_then(|cs| cs.layer_ends(bytes))
        .unwrap_or_default()
}

/// The two places a codestream of `bytes`, whose layers end at `ends`, is
/// scored at for layer `layer` of byte target `target`: cut at the target,
/// as a fetch of that many bytes cuts it, which drops the tail of a layer
/// an encoder ended past it; and where the layer ends whole, which may lie
/// before the target or past it. Each is at most the codestream's length.
fn cuts(bytes: &[u8], ends: &[u64], target: u32, layer: usize) -> (usize, usize) {
    let len = bytes.len();
    let cut = len.min(target as usize);
    let end = ends.get(layer).map_or(len, |&e| len.min(e as usize));
    (cut, end)
}

fn decode_pnj2k(
    dec: &mut pnj2k::Decoder,
    bytes: &[u8],
    reduce: u8,
    mode: Mode,
) -> Result<Image, String> {
    let cs = Codestream::parse(bytes, mode).map_err(|e| e.to_string())?;
    let n = cs.components().len().min(4) as u16;
    let req = DecodeRequest::new()
        .fixed_point(false)
        .reduce(reduce.min(cs.max_reduce()))
        .components(0..n)
        .format(PixelFormat::from_channels(usize::from(n), 8).unwrap());
    let img = dec.decode(&cs, bytes, &req).map_err(|e| e.to_string())?;
    Ok(Image {
        width: img.width(),
        height: img.height(),
        channels: n as u8,
        samples: img.as_u8().unwrap().to_vec(),
    })
}

/// The largest difference between two decodes, or `None` where their
/// shapes differ.
fn largest_difference(a: &Image, b: &Image) -> Option<u8> {
    if (a.width, a.height) != (b.width, b.height) {
        return None;
    }
    let n = a.channels.min(b.channels);
    let (a, b) = (a.with_channels(n), b.with_channels(n));
    Some(
        a.samples
            .iter()
            .zip(&b.samples)
            .map(|(&x, &y)| x.abs_diff(y))
            .max()
            .unwrap_or(0),
    )
}

struct Worker {
    decoder: pnj2k::Decoder,
    reference: Option<EncodeCommand>,
    ref_decode: Option<Command>,
}

fn texture(
    a: &Args,
    w: &mut Worker,
    t: &Texture,
    rows: &mut Vec<Row>,
    sizes: &mut Vec<String>,
    problems: &mut Vec<String>,
) {
    let path = a.dir.join(&t.file);
    let Ok(data) = fs::read(&path) else {
        problems.push(format!("{}: unreadable", t.file));
        return;
    };
    let original = match decode_pnj2k(&mut w.decoder, &data, 0, Mode::Lenient) {
        Ok(img) => img,
        Err(e) => {
            problems.push(format!("{}: {e}", t.file));
            return;
        }
    };
    let (width, height, n) = (original.width, original.height, original.channels);
    let targets = targets(width, height, n);
    let mut refs: BTreeMap<u8, Image> = BTreeMap::new();
    for name in &a.encoders {
        let start = Instant::now();
        let encoded = if let Some(params) = pnj2k_params(name) {
            let image = ImageRef::new(
                &original.samples,
                width,
                height,
                (width * u32::from(n)) as usize,
                n,
            );
            let mut encoder = pnj2k::Encoder::new(params);
            let bytes = encoder.encode(&image).map_err(|e| e.to_string());
            let r = encoder.report();
            let ends: Vec<String> = r.ends.iter().map(u64::to_string).collect();
            sizes.push(format!(
                "{}\t{width}\t{height}\t{n}\t{name}\t{}\t{}\t{}\t{}",
                t.file,
                r.components,
                r.header_bytes,
                r.plt_bytes,
                ends.join(",")
            ));
            bytes
        } else {
            match name.as_str() {
                "openjpeg" | "openjpeg-w" => openjpeg::encode(
                    &original.samples,
                    width,
                    height,
                    n,
                    false,
                    &targets,
                    name == "openjpeg-w",
                )
                .map_err(|e| e.to_string()),
                "ref" => match &mut w.reference {
                    Some(r) => r
                        .encode(&original.samples, width, height, n, &targets)
                        .map_err(|e| e.to_string()),
                    None => Err("PNJ2K_REF_ENCODE is not set".into()),
                },
                _ => Err(format!("unknown encoder {name}")),
            }
        };
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let bytes = match encoded {
            Ok(b) => b,
            Err(e) => {
                problems.push(format!("{} {name}: {e}", t.file));
                continue;
            }
        };
        if a.check && name.starts_with("pnj2k") {
            check(w, t, name, &bytes, problems);
        }
        let ends = layer_ends(&bytes);
        for (l, &target) in targets.iter().enumerate() {
            let last = l + 1 == targets.len();
            let (cut, end) = cuts(&bytes, &ends, target, l);
            let (cut, end) = (&bytes[..cut], &bytes[..end]);
            for &d in &a.discards {
                if (width >> d) == 0 || (height >> d) == 0 {
                    continue;
                }
                let reference = refs
                    .entry(d)
                    .or_insert_with(|| quality::reduced(&original, d));
                let decoded = match decode_pnj2k(&mut w.decoder, cut, d, Mode::Lenient) {
                    Ok(img) => img.with_channels(n),
                    Err(e) => {
                        problems.push(format!("{} {name} layer {l} discard {d}: {e}", t.file));
                        continue;
                    }
                };
                if (decoded.width, decoded.height) != (reference.width, reference.height) {
                    problems.push(format!("{} {name} discard {d}: size differs", t.file));
                    continue;
                }
                let psnr = quality::psnr(reference, &decoded);
                // The layer whole, where the encoder ended it past the cut.
                let end_psnr = if end.len() == cut.len() {
                    psnr
                } else {
                    match decode_pnj2k(&mut w.decoder, end, d, Mode::Lenient) {
                        Ok(img) => quality::psnr(reference, &img.with_channels(n)),
                        Err(e) => {
                            problems.push(format!(
                                "{} {name} layer {l} discard {d} at its end: {e}",
                                t.file
                            ));
                            f64::NAN
                        }
                    }
                };
                let ssim = quality::ssim(reference, &decoded).unwrap_or(f64::NAN);
                let s2 = if a.ssimulacra2 {
                    quality::ssimulacra2(reference, &decoded).unwrap_or(f64::NAN)
                } else {
                    f64::NAN
                };
                rows.push(Row {
                    file: t.file.clone(),
                    width,
                    height,
                    channels: n,
                    encoder: name.clone(),
                    layer: l,
                    target,
                    last,
                    bytes: cut.len(),
                    end_bytes: end.len(),
                    discard: d,
                    psnr,
                    end_psnr,
                    ssim,
                    ssimulacra2: s2,
                    encode_ms: ms,
                });
            }
        }
    }
}

/// Decodes a pnj2k codestream everywhere: pnj2k strict, OpenJPEG, the
/// resilience reference; every layer's prefix in OpenJPEG too.
///
/// The decodes agree within 2 code values, as decodes of the 9/7 do, and
/// exactly for a reversible codestream, whose last layer holds every pass
/// (the encoder's lossless encodes).
fn check(w: &mut Worker, t: &Texture, name: &str, bytes: &[u8], problems: &mut Vec<String>) {
    let ours = match decode_pnj2k(&mut w.decoder, bytes, 0, Mode::Strict) {
        Ok(img) => img,
        Err(e) => {
            problems.push(format!("{} {name}: pnj2k strict: {e}", t.file));
            return;
        }
    };
    let lossless = Codestream::parse(bytes, Mode::Strict).is_ok_and(|cs| cs.info().reversible);
    let allowed = if lossless { 0 } else { 2 };
    match openjpeg::OpenJpeg::default().decode(bytes, 0) {
        Ok(px) => {
            let img = to_image(px, ours.width, ours.height);
            match img.as_ref().and_then(|i| largest_difference(&ours, i)) {
                Some(d) if d <= allowed => {}
                other => problems.push(format!("{} {name}: OpenJPEG differs by {other:?}", t.file)),
            }
        }
        Err(e) => problems.push(format!("{} {name}: OpenJPEG: {e}", t.file)),
    }
    if let Some(r) = &mut w.ref_decode {
        match r.decode(bytes, 0) {
            Ok(px) => {
                let img = to_image(px, ours.width, ours.height);
                match img.as_ref().and_then(|i| largest_difference(&ours, i)) {
                    Some(d) if d <= allowed => {}
                    other => {
                        problems.push(format!("{} {name}: reference differs by {other:?}", t.file));
                    }
                }
            }
            Err(e) => problems.push(format!("{} {name}: reference: {e}", t.file)),
        }
    }
    // Every layer's prefix, as the viewer's fetcher cuts it, through
    // OpenJPEG.
    if let Ok(cs) = Codestream::parse(bytes, Mode::Strict) {
        let info = cs.info();
        for l in targets(info.width, info.height, info.components as u8) {
            let cut = &bytes[..bytes.len().min(l as usize)];
            if let Err(e) = openjpeg::decode_lenient(cut, 0) {
                problems.push(format!("{} {name}: OpenJPEG at {l} bytes: {e}", t.file));
            }
        }
    }
}

fn to_image(px: pnj2k_oracle::Pixels, width: u32, height: u32) -> Option<Image> {
    if px.width != width || px.height != height || px.channels == 0 || px.channels > 16 {
        return None;
    }
    Some(Image {
        width,
        height,
        channels: px.channels as u8,
        samples: px.data,
    })
}

fn mean(v: &[f64]) -> f64 {
    let v: Vec<f64> = v.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        f64::NAN
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

/// The table of means and paired differences against each other encoder.
fn summary(rows: &[Row], encoders: &[String]) -> String {
    let mut out = String::new();
    // Group by target (the last lossy layer as "cap") and discard.
    let key = |r: &Row| -> (u32, u8) { (if r.last { u32::MAX } else { r.target }, r.discard) };
    let mut groups: BTreeMap<(u32, u8), BTreeMap<String, Vec<&Row>>> = BTreeMap::new();
    for r in rows {
        groups
            .entry(key(r))
            .or_default()
            .entry(r.encoder.clone())
            .or_default()
            .push(r);
    }
    // Each codestream is scored cut at the target, and, as PSNRend, to
    // where its layer ends whole, which for an encoder that ends a layer
    // past the target holds more than the cut.
    let _ = writeln!(
        out,
        "target\tdiscard\tencoder\tn\tPSNR\tSSIM\tSSIMU2\tbytes\tPSNRend\tbytesend"
    );
    for ((target, discard), by) in &groups {
        for e in encoders {
            let Some(rs) = by.get(e) else { continue };
            let t = if *target == u32::MAX {
                "cap".into()
            } else {
                target.to_string()
            };
            let _ = writeln!(
                out,
                "{t}\t{discard}\t{e}\t{}\t{:.3}\t{:.4}\t{:.2}\t{:.0}\t{:.3}\t{:.0}",
                rs.len(),
                mean(&rs.iter().map(|r| r.psnr).collect::<Vec<_>>()),
                mean(&rs.iter().map(|r| r.ssim).collect::<Vec<_>>()),
                mean(&rs.iter().map(|r| r.ssimulacra2).collect::<Vec<_>>()),
                mean(&rs.iter().map(|r| r.bytes as f64).collect::<Vec<_>>()),
                mean(&rs.iter().map(|r| r.end_psnr).collect::<Vec<_>>()),
                mean(&rs.iter().map(|r| r.end_bytes as f64).collect::<Vec<_>>()),
            );
        }
    }
    // Paired: the first encoder against each other, same texture, target and
    // discard.
    let first = &encoders[0];
    let _ = writeln!(
        out,
        "\npaired: {first} minus each other encoder (mean, share of textures where {first} is better)"
    );
    let _ = writeln!(
        out,
        "target\tdiscard\tagainst\tn\tdPSNR\twin\tdSSIM\twin\tdSSIMU2\twin\tdPSNRend\twin"
    );
    for ((target, discard), by) in &groups {
        let Some(mine) = by.get(first) else { continue };
        let mine: BTreeMap<&str, &Row> = mine.iter().map(|r| (r.file.as_str(), *r)).collect();
        for e in encoders.iter().skip(1) {
            let Some(theirs) = by.get(e) else { continue };
            let mut d = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
            for r in theirs {
                let Some(m) = mine.get(r.file.as_str()) else {
                    continue;
                };
                d[0].push(m.psnr - r.psnr);
                d[1].push(m.ssim - r.ssim);
                d[2].push(m.ssimulacra2 - r.ssimulacra2);
                d[3].push(m.end_psnr - r.end_psnr);
            }
            let win = |v: &[f64]| {
                let v: Vec<&f64> = v.iter().filter(|x| x.is_finite()).collect();
                if v.is_empty() {
                    f64::NAN
                } else {
                    v.iter().filter(|&&&x| x > 0.0).count() as f64 / v.len() as f64
                }
            };
            let t = if *target == u32::MAX {
                "cap".into()
            } else {
                target.to_string()
            };
            let _ = writeln!(
                out,
                "{t}\t{discard}\t{e}\t{}\t{:+.3}\t{:.2}\t{:+.4}\t{:.2}\t{:+.2}\t{:.2}\t{:+.3}\t{:.2}",
                d[0].len(),
                mean(&d[0]),
                win(&d[0]),
                mean(&d[1]),
                win(&d[1]),
                mean(&d[2]),
                win(&d[2]),
                mean(&d[3]),
                win(&d[3]),
            );
        }
    }
    out
}

fn main() -> ExitCode {
    let a = match args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("encode_quality: {e}");
            return ExitCode::FAILURE;
        }
    };
    let manifest = match fs::read_to_string(a.dir.join("manifest.tsv")) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("encode_quality: manifest.tsv: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut textures: Vec<Texture> = manifest
        .lines()
        .skip(1)
        .filter_map(|l| l.split('\t').next())
        .map(|f| Texture { file: f.to_owned() })
        .step_by(a.every.max(1))
        .collect();
    if a.limit > 0 {
        textures.truncate(a.limit);
    }
    let next = AtomicUsize::new(0);
    let rows = Mutex::new(Vec::new());
    let sizes = Mutex::new(Vec::new());
    let problems = Mutex::new(Vec::new());
    let done = AtomicUsize::new(0);
    let threads = if a.time { 1 } else { a.threads.max(1) };
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut w = Worker {
                    decoder: pnj2k::Decoder::new(),
                    reference: EncodeCommand::from_env("PNJ2K_REF_ENCODE").and_then(Result::ok),
                    ref_decode: Command::from_env("PNJ2K_REF_DECODE").and_then(Result::ok),
                };
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(t) = textures.get(i) else { break };
                    let (mut r, mut z, mut p) = (Vec::new(), Vec::new(), Vec::new());
                    texture(&a, &mut w, t, &mut r, &mut z, &mut p);
                    rows.lock().unwrap().extend(r);
                    sizes.lock().unwrap().extend(z);
                    problems.lock().unwrap().extend(p);
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_multiple_of(25) {
                        eprintln!("{n} of {} textures", textures.len());
                    }
                }
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by(|a, b| {
        (&a.file, &a.encoder, a.layer, a.discard).cmp(&(&b.file, &b.encoder, b.layer, b.discard))
    });
    if let Some(raw) = &a.raw {
        let mut tsv = String::from(
            "file\twidth\theight\tchannels\tencoder\tlayer\ttarget\tlast\tbytes\tdiscard\tpsnr\tssim\tssimulacra2\tencode_ms\tend_bytes\tend_psnr\n",
        );
        for r in &rows {
            let _ = writeln!(
                tsv,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.4}\t{:.6}\t{:.4}\t{:.2}\t{}\t{:.4}",
                r.file,
                r.width,
                r.height,
                r.channels,
                r.encoder,
                r.layer,
                r.target,
                r.last,
                r.bytes,
                r.discard,
                r.psnr,
                r.ssim,
                r.ssimulacra2,
                r.encode_ms,
                r.end_bytes,
                r.end_psnr
            );
        }
        if let Err(e) = fs::write(raw, tsv) {
            eprintln!("encode_quality: {}: {e}", raw.display());
        }
    }
    if let Some(path) = &a.sizes {
        let mut sizes = sizes.into_inner().unwrap();
        sizes.sort();
        let mut tsv =
            String::from("file\twidth\theight\tchannels\tencoder\tcoded\theader\tplt\tends\n");
        for line in sizes {
            tsv.push_str(&line);
            tsv.push('\n');
        }
        if let Err(e) = fs::write(path, tsv) {
            eprintln!("encode_quality: {}: {e}", path.display());
        }
    }
    print!("{}", summary(&rows, &a.encoders));
    let problems = problems.into_inner().unwrap();
    if !problems.is_empty() {
        println!("\n{} problems:", problems.len());
        for p in problems.iter().take(200) {
            println!("  {p}");
        }
    }
    if a.time {
        let mut by: BTreeMap<&str, Vec<(f64, f64)>> = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        for r in &rows {
            if seen.insert((&r.file, &r.encoder)) {
                let mp = f64::from(r.width) * f64::from(r.height) / 1e6;
                by.entry(&r.encoder).or_default().push((mp, r.encode_ms));
            }
        }
        println!("\nencode time, one thread:");
        for (e, v) in by {
            let mp: f64 = v.iter().map(|x| x.0).sum();
            let ms: f64 = v.iter().map(|x| x.1).sum();
            println!(
                "  {e}: {:.1} s for {:.1} megapixels, {:.2} MP/s",
                ms / 1000.0,
                mp,
                mp / (ms / 1000.0)
            );
        }
    }
    if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pnj2k::encode::Layer;

    /// A layer whose encoder ended it past its byte target is scored cut
    /// at the target and again to its end, which holds it whole; a layer
    /// that ends before its target is cut there as it ends.
    #[test]
    fn a_layer_past_its_target_is_scored_to_its_end_too() {
        let pixels: Vec<u8> = (0..64 * 64).map(|i| (i * 7 % 251) as u8).collect();
        let params = EncodeParams::builder()
            .layers(&[Layer::Bytes(20), Layer::All])
            .build()
            .unwrap();
        let bytes = pnj2k::Encoder::new(params)
            .encode(&ImageRef::new(&pixels, 64, 64, 64, 1))
            .unwrap();
        let ends = layer_ends(&bytes);
        assert_eq!(ends.len(), 2);
        // The main header alone passes 20 bytes, so the first layer ends
        // past its target.
        let (cut, end) = cuts(&bytes, &ends, 20, 0);
        assert_eq!(cut, 20);
        assert_eq!(end as u64, ends[0]);
        assert!(end > cut);
        let (cut, end) = cuts(&bytes, &ends, u32::MAX, 1);
        assert_eq!((cut, end), (bytes.len(), bytes.len().min(ends[1] as usize)));
    }
}
