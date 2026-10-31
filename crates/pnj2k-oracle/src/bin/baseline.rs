//! Times the reference decoders on a sample of codestreams, on one thread,
//! and reports for each size class, component count and discard level:
//! megapixels decoded a second and the median and 99th-percentile time an
//! image; then how far each decode lies from OpenJPEG's, and what each
//! reference refused.
//!
//! ```text
//! baseline <sample dir> [--discards 0,1,2] [--min-ms 30] [--runs 3]
//!                       [--pin <core>] [--raw <file.tsv>]
//! ```
//!
//! A command-line reference in `PNJ2K_REF_DECODE` (see
//! `pnj2k_oracle::command`) is compared with OpenJPEG but not timed: its time
//! would be the process's and the files'. One that times itself is timed
//! from `PNJ2K_REF_TIME`, a template with `{in}` and `{reduce}`, and
//! `PNJ2K_REF_TIME_PATTERN`, the text its report puts before the seconds.
//! `--only <name,...>` keeps the references named.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use pnj2k_oracle::command::{Command, Timer};
use pnj2k_oracle::openjpeg::{self, OpenJpeg};
use pnj2k_oracle::{Decoder, Difference, Error, Pixels, facts};

const COMMAND: &str = "PNJ2K_REF_DECODE";
const TIMER: &str = "PNJ2K_REF_TIME";
const TIMER_PATTERN: &str = "PNJ2K_REF_TIME_PATTERN";

struct Options {
    dir: PathBuf,
    discards: Vec<u8>,
    min: Duration,
    runs: usize,
    pin: Option<usize>,
    raw: Option<PathBuf>,
    only: Option<Vec<String>>,
}

/// One decoder's result on one file at one discard level.
struct Run {
    file: String,
    /// The longest side rounded up to a power of two, all of 128 and under
    /// counted as 128.
    class: u32,
    components: u16,
    discard: u8,
    decoder: usize,
    seconds: Option<f64>,
    pixels: u64,
    against_openjpeg: Option<Difference>,
    shape_differs: bool,
    error: Option<String>,
}

fn main() -> ExitCode {
    match options().and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn options() -> Result<Options, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut it = args.iter();
    let mut options = Options {
        dir: PathBuf::new(),
        discards: vec![0, 1, 2],
        min: Duration::from_millis(30),
        runs: 3,
        pin: None,
        raw: None,
        only: None,
    };
    let mut dir = None;
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--discards" => {
                options.discards = value()?
                    .split(',')
                    .map(|d| d.parse().map_err(|e| format!("--discards: {e}")))
                    .collect::<Result<_, _>>()?;
            }
            "--min-ms" => {
                let ms = value()?.parse().map_err(|e| format!("--min-ms: {e}"))?;
                options.min = Duration::from_millis(ms);
            }
            "--runs" => options.runs = value()?.parse().map_err(|e| format!("--runs: {e}"))?,
            "--pin" => options.pin = Some(value()?.parse().map_err(|e| format!("--pin: {e}"))?),
            "--raw" => options.raw = Some(PathBuf::from(value()?)),
            "--only" => options.only = Some(value()?.split(',').map(str::to_owned).collect()),
            a if !a.starts_with("--") && dir.is_none() => dir = Some(PathBuf::from(a)),
            a => return Err(format!("unknown argument {a}")),
        }
    }
    options.dir = dir.ok_or("usage: baseline <sample dir> [options]")?;
    Ok(options)
}

fn decoders() -> Result<Vec<Box<dyn Decoder>>, String> {
    let mut list: Vec<Box<dyn Decoder>> = vec![Box::new(OpenJpeg)];
    #[cfg(feature = "hayro")]
    list.push(Box::new(pnj2k_oracle::hayro::Hayro));
    #[cfg(feature = "j2k")]
    list.push(Box::<pnj2k_oracle::j2k_codec::J2k>::default());
    if let Some(command) = Command::from_env(COMMAND) {
        list.push(Box::new(command.map_err(|e| e.to_string())?));
    }
    Ok(list)
}

fn run(options: Options) -> Result<(), String> {
    if let Some(core) = options.pin {
        pin(core)?;
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&options.dir)
        .map_err(|e| format!("{}: {e}", options.dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension()
                .is_some_and(|x| x == "j2c" || x == "j2k" || x == "jp2")
        })
        .collect();
    files.sort();
    let wanted = |name: &str| {
        options
            .only
            .as_ref()
            .is_none_or(|o| o.iter().any(|n| n == name))
    };
    let mut decoders = decoders()?;
    decoders.retain(|d| wanted(d.name()));
    let timer = match Timer::from_env(TIMER, TIMER_PATTERN) {
        Some(t) => Some(t.map_err(|e| e.to_string())?).filter(|t| wanted(t.name())),
        None => None,
    };
    let mut names: Vec<String> = decoders.iter().map(|d| d.name().to_owned()).collect();
    names.extend(timer.as_ref().map(|t| t.name().to_owned()));
    let compare = names.first().is_some_and(|n| n == "OpenJPEG");

    let mut runs = Vec::new();
    for (n, path) in files.iter().enumerate() {
        let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let Some(facts) = facts::read(&data) else {
            continue;
        };
        let file = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let class = facts.longest_side().next_power_of_two().max(128);
        let timer_input = match &timer {
            Some(t) => Some(t.prepare(&data).map_err(|e| e.to_string())?),
            None => None,
        };
        for &discard in &options.discards {
            if discard > facts.min_levels {
                continue;
            }
            let mut reference: Option<Pixels> = None;
            for (d, decoder) in decoders.iter_mut().enumerate() {
                let measured = if names[d] == COMMAND {
                    decoder.decode(&data, discard).map(|p| (p, None))
                } else {
                    time(decoder.as_mut(), &data, discard, &options)
                };
                let mut run = Run {
                    file: file.clone(),
                    class,
                    components: facts.components,
                    discard,
                    decoder: d,
                    seconds: None,
                    pixels: 0,
                    against_openjpeg: None,
                    shape_differs: false,
                    error: None,
                };
                match measured {
                    Ok((pixels, seconds)) => {
                        run.seconds = seconds;
                        run.pixels = u64::from(pixels.width) * u64::from(pixels.height);
                        if let Some(r) = &reference {
                            run.against_openjpeg = pixels.difference(r);
                            run.shape_differs = run.against_openjpeg.is_none();
                        }
                        if d == 0 && compare {
                            reference = Some(pixels);
                        }
                    }
                    Err(e) => run.error = Some(e.to_string()),
                }
                runs.push(run);
            }
            if let (Some(t), Some(input)) = (&timer, &timer_input) {
                let den = 1u32 << discard;
                let pixels =
                    u64::from(facts.width.div_ceil(den)) * u64::from(facts.height.div_ceil(den));
                let mut run = Run {
                    file: file.clone(),
                    class,
                    components: facts.components,
                    discard,
                    decoder: names.len() - 1,
                    seconds: None,
                    pixels,
                    against_openjpeg: None,
                    shape_differs: false,
                    error: None,
                };
                let mut times = Vec::new();
                for _ in 0..options.runs.max(3) {
                    match t.time(input, discard) {
                        Ok(s) => times.push(s),
                        Err(e) => {
                            run.error = Some(e.to_string());
                            break;
                        }
                    }
                }
                if run.error.is_none() {
                    times.sort_by(f64::total_cmp);
                    run.seconds = Some(times[times.len() / 2]);
                }
                runs.push(run);
            }
        }
        eprint!("\r{}/{} files", n + 1, files.len());
    }
    eprintln!();

    print!("{}", report(&options, &names, &runs));
    if let Some(raw) = &options.raw {
        fs::write(raw, raw_rows(&names, &runs)).map_err(|e| format!("{}: {e}", raw.display()))?;
    }
    Ok(())
}

/// Decodes once to warm up and keep the output, then until both the run
/// count and the minimum time are reached, and gives the median time.
fn time(
    decoder: &mut dyn Decoder,
    data: &[u8],
    discard: u8,
    options: &Options,
) -> Result<(Pixels, Option<f64>), Error> {
    let pixels = decoder.decode(data, discard)?;
    let mut times = Vec::new();
    let started = Instant::now();
    while times.len() < options.runs || (started.elapsed() < options.min && times.len() < 1000) {
        let t = Instant::now();
        black_box(decoder.decode(black_box(data), discard)?);
        times.push(t.elapsed().as_secs_f64());
    }
    times.sort_by(f64::total_cmp);
    Ok((pixels, Some(times[times.len() / 2])))
}

/// Megapixels a second over the runs, and their median and 99th-percentile
/// times in milliseconds.
fn speed(runs: &[&Run]) -> [String; 3] {
    let mut times: Vec<f64> = runs.iter().filter_map(|r| r.seconds).collect();
    if times.is_empty() {
        return ["-".into(), "-".into(), "-".into()];
    }
    times.sort_by(f64::total_cmp);
    let seconds: f64 = times.iter().sum();
    let pixels: u64 = runs
        .iter()
        .filter(|r| r.seconds.is_some())
        .map(|r| r.pixels)
        .sum();
    let pct = |p: f64| {
        let i = ((p * times.len() as f64).ceil() as usize).clamp(1, times.len()) - 1;
        format!("{:.2}", times[i] * 1e3)
    };
    [
        format!("{:.1}", pixels as f64 / seconds / 1e6),
        pct(0.5),
        pct(0.99),
    ]
}

fn report(options: &Options, names: &[String], runs: &[Run]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "OpenJPEG {}", openjpeg::version());
    if let Ok(cpu) = std::env::var("PROCESSOR_IDENTIFIER") {
        let _ = writeln!(out, "CPU: {cpu}");
    }
    let pinned = options.pin.map_or("no".to_owned(), |c| c.to_string());
    let files: BTreeSet<&str> = runs.iter().map(|r| r.file.as_str()).collect();
    let _ = writeln!(out, "pinned to core: {pinned}; files: {}", files.len());
    let timed: Vec<usize> = (0..names.len()).filter(|&d| names[d] != COMMAND).collect();

    let mut by_class: BTreeMap<(u8, u32, u16), Vec<&Run>> = BTreeMap::new();
    for r in runs.iter().filter(|r| r.error.is_none()) {
        by_class
            .entry((r.discard, r.class, r.components))
            .or_default()
            .push(r);
    }
    let mut discard = None;
    for ((d, class, components), group) in &by_class {
        if discard != Some(*d) {
            discard = Some(*d);
            let _ = writeln!(out, "\n### Discard {d}: MP/s, p50 ms, p99 ms\n");
            let mut head = String::from("| Size | C | Images |");
            let mut rule = String::from("|---|---|---|");
            for &t in &timed {
                let _ = write!(head, " {} MP/s | p50 | p99 |", names[t]);
                rule.push_str("---|---|---|");
            }
            let _ = writeln!(out, "{head}\n{rule}");
        }
        let size = if *class == 128 {
            "≤128".to_owned()
        } else {
            class.to_string()
        };
        let images: BTreeSet<&str> = group.iter().map(|r| r.file.as_str()).collect();
        let _ = write!(out, "| {size} | {components} | {} |", images.len());
        for &t in &timed {
            let of: Vec<&Run> = group.iter().copied().filter(|r| r.decoder == t).collect();
            let [mps, p50, p99] = speed(&of);
            let _ = write!(out, " {mps} | {p50} | {p99} |");
        }
        out.push('\n');
    }

    let _ = writeln!(out, "\n### Against OpenJPEG\n");
    let _ = writeln!(
        out,
        "| Decoder | Discard | Decoded | Failed | Max diff | Min PSNR dB | Shape differs |"
    );
    let _ = writeln!(out, "|---|---|---|---|---|---|---|");
    let mut by_decoder: BTreeMap<(usize, u8), Vec<&Run>> = BTreeMap::new();
    for r in runs {
        by_decoder
            .entry((r.decoder, r.discard))
            .or_default()
            .push(r);
    }
    for ((decoder, d), group) in &by_decoder {
        let decoded = group.iter().filter(|r| r.error.is_none()).count();
        let diffs: Vec<Difference> = group.iter().filter_map(|r| r.against_openjpeg).collect();
        let max = diffs
            .iter()
            .map(|d| d.max)
            .max()
            .map_or("-".into(), |m| m.to_string());
        let psnr = diffs
            .iter()
            .map(|d| d.psnr)
            .min_by(f64::total_cmp)
            .map_or("-".into(), |p| {
                if p.is_infinite() {
                    "exact".into()
                } else {
                    format!("{p:.1}")
                }
            });
        let shapes = group.iter().filter(|r| r.shape_differs).count();
        let _ = writeln!(
            out,
            "| {} | {d} | {decoded} | {} | {max} | {psnr} | {shapes} |",
            names[*decoder],
            group.len() - decoded,
        );
    }

    let mut errors: BTreeMap<(usize, String), BTreeSet<&str>> = BTreeMap::new();
    for r in runs {
        if let Some(e) = &r.error {
            let first: String = e.chars().take(120).collect();
            errors
                .entry((r.decoder, first))
                .or_default()
                .insert(&r.file);
        }
    }
    if !errors.is_empty() {
        let _ = writeln!(out, "\n### Refused (files)\n");
        for ((decoder, e), files) in errors {
            let _ = writeln!(out, "- {} x{}: {e}", names[decoder], files.len());
        }
    }
    out
}

fn raw_rows(names: &[String], runs: &[Run]) -> String {
    let mut out = String::from(
        "file\tclass\tcomponents\tdiscard\tdecoder\tms\tpixels\tmax_diff\tpsnr\terror\n",
    );
    for r in runs {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.file,
            r.class,
            r.components,
            r.discard,
            names[r.decoder],
            r.seconds
                .map_or(String::new(), |s| format!("{:.4}", s * 1e3)),
            r.pixels,
            r.against_openjpeg
                .map_or(String::new(), |d| d.max.to_string()),
            r.against_openjpeg
                .map_or(String::new(), |d| format!("{:.2}", d.psnr)),
            r.error.as_deref().unwrap_or(""),
        );
    }
    out
}

#[cfg(windows)]
fn pin(core: usize) -> Result<(), String> {
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessAffinityMask(process: isize, mask: usize) -> i32;
    }
    let mask = 1usize
        .checked_shl(core as u32)
        .ok_or("--pin: no such core")?;
    // SAFETY: GetCurrentProcess gives a pseudo-handle for this process, which
    // SetProcessAffinityMask accepts with any mask, failing with 0. Tools the
    // harness starts inherit the mask.
    let pinned = unsafe { SetProcessAffinityMask(GetCurrentProcess(), mask) };
    if pinned == 0 {
        Err(format!("--pin: core {core} refused"))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn pin(_core: usize) -> Result<(), String> {
    Err("--pin works on Windows only; run under taskset elsewhere".into())
}
