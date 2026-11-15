//! Times pnj2k and reference decoders, on one thread or over several.
//! Reports throughput, median decode time and 99th-percentile time by image
//! size class, component count, discard level and thread count. Also
//! reports sample differences and refused files, comparing with the
//! resilience reference or OpenJPEG if absent.
//!
//! ```text
//! baseline <sample dir> [--discards 0,1,2] [--threads 1,2,4,8] [--min-ms 30]
//!                       [--runs 3] [--pin <core,...>] [--raw <file.tsv>]
//!                       [--only <name,...>]
//! ```
//!
//! `--threads` times each decoder that can spread a decode over threads at
//! each count named: pnj2k on a rayon pool it keeps, OpenJPEG on a pool of
//! its own for each decode, and `PNJ2K_REF_TIME`'s tool where its template
//! has `{threads}`. The others are timed on one thread alone. Each decode,
//! over however many threads, is compared with the first decode of the
//! resilience reference or of OpenJPEG. `--pin` holds the process to the
//! cores named, at least as many as the most threads asked for.
//!
//! pnj2k is timed as a program that keeps its decoder and its buffers
//! between decodes uses it. `--only` can also name `pnj2k-fresh`, which
//! makes a decoder and its buffers anew for each decode, as a program that
//! keeps neither does: what the allocator costs shows there. Built with
//! the `mimalloc` feature (`cargo xtask baseline --mimalloc`), the harness
//! gives Rust code mimalloc in place of the system's allocator, and counts
//! what is asked of it as before; OpenJPEG keeps the C heap.
//!
//! `PNJ2K_REF_DECODE` supplies the resilience reference's command template.
//! See `pnj2k_oracle::command`. That command supplies comparison samples,
//! but its process and file overhead exclude it from timing. A decoder
//! that reports its own elapsed time can use `PNJ2K_REF_TIME`, with `{in}`,
//! `{reduce}` and `{threads}` placeholders. `PNJ2K_REF_TIME_PATTERN`
//! identifies the text before the seconds. `--only <name,...>` selects
//! reference decoders.
//!
//! Heap use comes from the second decode. A global allocator counts Rust
//! allocations; `pnj2k_oracle::openjpeg::heap_use` counts OpenJPEG C heap calls.

use std::alloc::{GlobalAlloc, Layout};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pnj2k_oracle::command::{Command, Timer};
use pnj2k_oracle::openjpeg::{self, OpenJpeg};
use pnj2k_oracle::{Decoder, Difference, Error, HeapUse, Pixels, facts, pnj2k_codec};

const COMMAND: &str = "PNJ2K_REF_DECODE";
const TIMER: &str = "PNJ2K_REF_TIME";
const TIMER_PATTERN: &str = "PNJ2K_REF_TIME_PATTERN";

/// The allocator Rust code is given: mimalloc with the `mimalloc` feature,
/// the system's without.
#[cfg(feature = "mimalloc")]
static INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(not(feature = "mimalloc"))]
static INNER: std::alloc::System = std::alloc::System;

/// The allocator, counting what Rust code asks of it.
struct Counting;

static RUST_CALLS: AtomicU64 = AtomicU64::new(0);
static RUST_BYTES: AtomicU64 = AtomicU64::new(0);
static RUST_ZEROED: AtomicU64 = AtomicU64::new(0);

fn count(bytes: usize, zeroed: usize) {
    RUST_CALLS.fetch_add(1, Ordering::Relaxed);
    RUST_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    RUST_ZEROED.fetch_add(zeroed as u64, Ordering::Relaxed);
}

// SAFETY: every call is passed to the allocator beneath unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size(), 0);
        // SAFETY: the caller's contract is the allocator's beneath.
        unsafe { INNER.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size(), layout.size());
        // SAFETY: as for alloc.
        unsafe { INNER.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size, 0);
        // SAFETY: as for alloc.
        unsafe { INNER.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as for alloc.
        unsafe { INNER.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Rust's and OpenJPEG's heap use since the process began.
fn heap_now() -> HeapUse {
    let rust = HeapUse {
        calls: RUST_CALLS.load(Ordering::Relaxed),
        bytes: RUST_BYTES.load(Ordering::Relaxed),
        zeroed: RUST_ZEROED.load(Ordering::Relaxed),
    };
    rust + openjpeg::heap_use().unwrap_or_default()
}

struct Options {
    dir: PathBuf,
    discards: Vec<u8>,
    /// The thread counts decodes are timed over, ascending.
    threads: Vec<usize>,
    min: Duration,
    runs: usize,
    /// The cores the process is held to.
    pin: Option<Vec<usize>>,
    raw: Option<PathBuf>,
    only: Option<Vec<String>>,
}

impl Options {
    /// Whether any decode is timed over more than one thread.
    fn threaded(&self) -> bool {
        self.threads != [1]
    }
}

/// One decoder's result on one file at one discard level and thread count.
struct Run {
    file: String,
    /// The longest side rounded up to a power of two, all of 128 and under
    /// counted as 128.
    class: u32,
    components: u16,
    discard: u8,
    /// The threads the decode was spread over.
    threads: usize,
    decoder: usize,
    seconds: Option<f64>,
    /// The heap use of one decode after the first.
    heap: Option<HeapUse>,
    pixels: u64,
    /// How far its decode lies from the decode compared with.
    against: Option<Difference>,
    shape_differs: bool,
    error: Option<String>,
}

/// What timing one decoder on one file gives.
struct Measured {
    pixels: Pixels,
    seconds: Option<f64>,
    heap: Option<HeapUse>,
}

fn main() -> ExitCode {
    match options().and_then(|options| run(&options)) {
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
        threads: vec![1],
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
            "--threads" => {
                options.threads = value()?
                    .split(',')
                    .map(|t| match t.parse() {
                        Ok(0) => Err("--threads: a decode runs on one thread at least".to_owned()),
                        Ok(t) => Ok(t),
                        Err(e) => Err(format!("--threads: {e}")),
                    })
                    .collect::<Result<_, _>>()?;
                options.threads.sort_unstable();
                options.threads.dedup();
            }
            "--min-ms" => {
                let ms = value()?.parse().map_err(|e| format!("--min-ms: {e}"))?;
                options.min = Duration::from_millis(ms);
            }
            "--runs" => options.runs = value()?.parse().map_err(|e| format!("--runs: {e}"))?,
            "--pin" => {
                let cores = value()?
                    .split(',')
                    .map(|c| c.parse().map_err(|e| format!("--pin: {e}")))
                    .collect::<Result<_, _>>()?;
                options.pin = Some(cores);
            }
            "--raw" => options.raw = Some(PathBuf::from(value()?)),
            "--only" => options.only = Some(value()?.split(',').map(str::to_owned).collect()),
            a if !a.starts_with("--") && dir.is_none() => dir = Some(PathBuf::from(a)),
            a => return Err(format!("unknown argument {a}")),
        }
    }
    options.dir = dir.ok_or("usage: baseline <sample dir> [options]")?;
    let most = options.threads.last().copied().unwrap_or(1);
    if let Some(cores) = &options.pin
        && cores.len() < most
    {
        return Err(format!(
            "--pin: fewer cores than the {most} threads --threads asks for"
        ));
    }
    Ok(options)
}

/// Every decoder built in, and `pnj2k-fresh` where `only` names it.
fn decoders(only: Option<&[String]>) -> Result<Vec<Box<dyn Decoder>>, String> {
    let mut list: Vec<Box<dyn Decoder>> = vec![
        Box::<OpenJpeg>::default(),
        Box::<pnj2k_codec::Pnj2k>::default(),
        Box::new(pnj2k_codec::Pnj2k::floating()),
    ];
    if only.is_some_and(|names| names.iter().any(|n| n == "pnj2k-fresh")) {
        list.push(Box::new(pnj2k_codec::Pnj2k::fresh()));
    }
    #[cfg(feature = "hayro")]
    list.push(Box::new(pnj2k_oracle::hayro::Hayro));
    #[cfg(feature = "j2k")]
    list.push(Box::<pnj2k_oracle::j2k_codec::J2k>::default());
    if let Some(command) = Command::from_env(COMMAND) {
        list.push(Box::new(command.map_err(|e| e.to_string())?));
    }
    Ok(list)
}

fn run(options: &Options) -> Result<(), String> {
    if let Some(cores) = &options.pin {
        pin(cores)?;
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
    let mut decoders = decoders(options.only.as_deref())?;
    decoders.retain(|d| wanted(d.name()));
    let timer = match Timer::from_env(TIMER, TIMER_PATTERN) {
        Some(t) => Some(t.map_err(|e| e.to_string())?).filter(|t| wanted(t.name())),
        None => None,
    };
    let mut names: Vec<String> = decoders.iter().map(|d| d.name().to_owned()).collect();
    names.extend(timer.as_ref().map(|t| t.name().to_owned()));
    // The decode the others are compared with: the resilience reference's,
    // else OpenJPEG's.
    let base = names
        .iter()
        .position(|n| n == COMMAND)
        .or_else(|| names.iter().position(|n| n == "OpenJPEG"));
    // That decoder first, so that its decode is there for the others.
    let order: Vec<usize> = base
        .into_iter()
        .chain((0..decoders.len()).filter(|&d| Some(d) != base))
        .collect();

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
            let blank = |decoder: usize, threads: usize| Run {
                file: file.clone(),
                class,
                components: facts.components,
                discard,
                threads,
                decoder,
                seconds: None,
                heap: None,
                pixels: 0,
                against: None,
                shape_differs: false,
                error: None,
            };
            // The first decode of the decoder the others are compared with,
            // which every decode after it is compared with.
            let mut compared: Option<Pixels> = None;
            for (i, &threads) in options.threads.iter().enumerate() {
                for &d in &order {
                    let decoder = decoders[d].as_mut();
                    let measured = if names[d] == COMMAND {
                        // The reference command's process overhead keeps it
                        // out of timing; it supplies samples only, once.
                        if i > 0 {
                            continue;
                        }
                        decoder.decode(&data, discard).map(|pixels| Measured {
                            pixels,
                            seconds: None,
                            heap: None,
                        })
                    } else if decoder.set_threads(threads) {
                        time(decoder, &data, discard, options)
                    } else {
                        continue;
                    };
                    let mut run = blank(d, threads);
                    match measured {
                        Ok(Measured {
                            pixels,
                            seconds,
                            heap,
                        }) => {
                            run.seconds = seconds;
                            run.heap = heap;
                            run.pixels = u64::from(pixels.width) * u64::from(pixels.height);
                            match &compared {
                                Some(first) => {
                                    run.against = pixels.difference(first);
                                    run.shape_differs = run.against.is_none();
                                }
                                None if Some(d) == base => compared = Some(pixels),
                                None => {}
                            }
                        }
                        Err(e) => run.error = Some(e.to_string()),
                    }
                    runs.push(run);
                }
                if let (Some(t), Some(input)) = (&timer, &timer_input)
                    && (threads == 1 || t.threaded())
                {
                    let den = 1u32 << discard;
                    // The timer's name is the last of `names`.
                    let mut run = blank(names.len() - 1, threads);
                    run.pixels = u64::from(facts.width.div_ceil(den))
                        * u64::from(facts.height.div_ceil(den));
                    let mut times = Vec::new();
                    for _ in 0..options.runs.max(3) {
                        match t.time(input, discard, threads) {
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
        }
        eprint!("\r{}/{} files", n + 1, files.len());
    }
    eprintln!();

    print!("{}", report(options, &names, base, &runs));
    if let Some(raw) = &options.raw {
        fs::write(raw, raw_rows(&names, &runs)).map_err(|e| format!("{}: {e}", raw.display()))?;
    }
    Ok(())
}

/// Decodes once to warm up and keep the output, then until both the run
/// count and the minimum time are reached, and gives the median time and the
/// heap use of the second decode.
fn time(
    decoder: &mut dyn Decoder,
    data: &[u8],
    discard: u8,
    options: &Options,
) -> Result<Measured, Error> {
    let pixels = decoder.decode(data, discard)?;
    let mut times = Vec::new();
    let mut heap = None;
    let started = Instant::now();
    // Once at least, whatever is asked: the median below is of some run.
    let runs = options.runs.max(1);
    while times.len() < runs || (started.elapsed() < options.min && times.len() < 1000) {
        let before = heap_now();
        let t = Instant::now();
        decoder.decode_quietly(black_box(data), discard)?;
        let elapsed = t.elapsed().as_secs_f64();
        let after = heap_now();
        times.push(elapsed);
        heap.get_or_insert(after - before);
    }
    times.sort_by(f64::total_cmp);
    Ok(Measured {
        pixels,
        seconds: Some(times[times.len() / 2]),
        heap,
    })
}

/// Megapixels per second over the runs, and their median and 99th-percentile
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

/// The medians of allocation calls, megabytes asked for and megabytes asked
/// for zeroed.
fn heap_medians(heaps: &[HeapUse]) -> [String; 3] {
    if heaps.is_empty() {
        return ["-".into(), "-".into(), "-".into()];
    }
    let median = |f: fn(&HeapUse) -> u64| {
        let mut values: Vec<u64> = heaps.iter().map(f).collect();
        values.sort_unstable();
        values[values.len() / 2]
    };
    [
        median(|h| h.calls).to_string(),
        format!("{:.2}", median(|h| h.bytes) as f64 / 1e6),
        format!("{:.2}", median(|h| h.zeroed) as f64 / 1e6),
    ]
}

fn size_label(class: u32) -> String {
    if class == 128 {
        "≤128".to_owned()
    } else {
        class.to_string()
    }
}

fn report(options: &Options, names: &[String], base: Option<usize>, runs: &[Run]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "OpenJPEG {}", openjpeg::version());
    if let Ok(cpu) = std::env::var("PROCESSOR_IDENTIFIER") {
        let _ = writeln!(out, "CPU: {cpu}");
    }
    let list = |counts: &[usize]| {
        let counts: Vec<String> = counts.iter().map(usize::to_string).collect();
        counts.join(",")
    };
    let pinned = options.pin.as_deref().map_or("no".to_owned(), list);
    let files: BTreeSet<&str> = runs.iter().map(|r| r.file.as_str()).collect();
    let _ = writeln!(out, "pinned to core: {pinned}; files: {}", files.len());
    if cfg!(feature = "mimalloc") {
        let _ = writeln!(out, "Rust's allocator: mimalloc");
    }
    // A column for the thread count, where decodes ran over threads.
    let threaded = options.threaded();
    if threaded {
        let _ = writeln!(
            out,
            "threads: {}; pnj2k's on {}",
            list(&options.threads),
            pnj2k_codec::EXECUTOR
        );
    }
    let (lead, lead_rule) = if threaded {
        ("| Size | C | Images | Threads |", "|---|---|---|---|")
    } else {
        ("| Size | C | Images |", "|---|---|---|")
    };
    let lead_cells = |group: &[&Run], class: u32, components: u16, threads: usize| {
        let images: BTreeSet<&str> = group.iter().map(|r| r.file.as_str()).collect();
        let size = size_label(class);
        let mut cells = format!("| {size} | {components} | {} |", images.len());
        if threaded {
            let _ = write!(cells, " {threads} |");
        }
        cells
    };
    let timed: Vec<usize> = (0..names.len()).filter(|&d| names[d] != COMMAND).collect();

    let mut by_class: BTreeMap<(u8, u32, u16, usize), Vec<&Run>> = BTreeMap::new();
    for r in runs.iter().filter(|r| r.error.is_none()) {
        by_class
            .entry((r.discard, r.class, r.components, r.threads))
            .or_default()
            .push(r);
    }
    let mut discard = None;
    for ((d, class, components, threads), group) in &by_class {
        if discard != Some(*d) {
            discard = Some(*d);
            let _ = writeln!(out, "\n### Discard {d}: MP/s, p50 ms, p99 ms\n");
            let mut head = String::from(lead);
            let mut rule = String::from(lead_rule);
            for &t in &timed {
                let _ = write!(head, " {} MP/s | p50 | p99 |", names[t]);
                rule.push_str("---|---|---|");
            }
            let _ = writeln!(out, "{head}\n{rule}");
        }
        out.push_str(&lead_cells(group, *class, *components, *threads));
        for &t in &timed {
            let of: Vec<&Run> = group.iter().copied().filter(|r| r.decoder == t).collect();
            let [mps, p50, p99] = speed(&of);
            let _ = write!(out, " {mps} | {p50} | {p99} |");
        }
        out.push('\n');
    }

    let counted: Vec<usize> = (0..names.len())
        .filter(|&d| runs.iter().any(|r| r.decoder == d && r.heap.is_some()))
        .collect();
    let mut discard = None;
    for ((d, class, components, threads), group) in by_class.iter().filter(|_| !counted.is_empty())
    {
        if discard != Some(*d) {
            discard = Some(*d);
            let _ = writeln!(
                out,
                "\n### Discard {d}: heap per decode, medians: allocations, MB, MB zeroed\n"
            );
            let mut head = String::from(lead);
            let mut rule = String::from(lead_rule);
            for &t in &counted {
                let _ = write!(head, " {} allocs | MB | zeroed |", names[t]);
                rule.push_str("---|---|---|");
            }
            let _ = writeln!(out, "{head}\n{rule}");
        }
        out.push_str(&lead_cells(group, *class, *components, *threads));
        for &t in &counted {
            let heaps: Vec<HeapUse> = group
                .iter()
                .filter(|r| r.decoder == t)
                .filter_map(|r| r.heap)
                .collect();
            let [calls, bytes, zeroed] = heap_medians(&heaps);
            let _ = write!(out, " {calls} | {bytes} | {zeroed} |");
        }
        out.push('\n');
    }

    let against = match base {
        Some(b) if names[b] == COMMAND => format!("the resilience reference (`{COMMAND}`)"),
        Some(b) => names[b].clone(),
        None => "nothing".to_owned(),
    };
    let _ = writeln!(out, "\n### Against {against}\n");
    let (count, count_rule) = if threaded {
        (" Threads |", "---|")
    } else {
        ("", "")
    };
    let _ = writeln!(
        out,
        "| Decoder |{count} Discard | Decoded | Failed | Max diff | Min PSNR dB | Shape differs |"
    );
    let _ = writeln!(out, "|---|{count_rule}---|---|---|---|---|---|");
    let mut by_decoder: BTreeMap<(usize, usize, u8), Vec<&Run>> = BTreeMap::new();
    for r in runs {
        by_decoder
            .entry((r.decoder, r.threads, r.discard))
            .or_default()
            .push(r);
    }
    for ((decoder, threads, d), group) in &by_decoder {
        let decoded = group.iter().filter(|r| r.error.is_none()).count();
        let diffs: Vec<Difference> = group.iter().filter_map(|r| r.against).collect();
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
        let count = if threaded {
            format!(" {threads} |")
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "| {} |{count} {d} | {decoded} | {} | {max} | {psnr} | {shapes} |",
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
        "file\tclass\tcomponents\tdiscard\tthreads\tdecoder\tms\tallocs\tbytes\tzeroed\t\
         pixels\tmax_diff\tpsnr\terror\n",
    );
    for r in runs {
        let heap =
            |f: fn(&HeapUse) -> u64| r.heap.as_ref().map_or(String::new(), |h| f(h).to_string());
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.file,
            r.class,
            r.components,
            r.discard,
            r.threads,
            names[r.decoder],
            r.seconds
                .map_or(String::new(), |s| format!("{:.4}", s * 1e3)),
            heap(|h| h.calls),
            heap(|h| h.bytes),
            heap(|h| h.zeroed),
            r.pixels,
            r.against.map_or(String::new(), |d| d.max.to_string()),
            r.against
                .map_or(String::new(), |d| format!("{:.2}", d.psnr)),
            r.error.as_deref().unwrap_or(""),
        );
    }
    out
}

/// Holds the process, and every thread and tool it starts, to `cores`.
#[cfg(windows)]
fn pin(cores: &[usize]) -> Result<(), String> {
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessAffinityMask(process: isize, mask: usize) -> i32;
    }
    let mut mask = 0usize;
    for &core in cores {
        mask |= u32::try_from(core)
            .ok()
            .and_then(|c| 1usize.checked_shl(c))
            .ok_or(format!("--pin: no core {core}"))?;
    }
    // SAFETY: GetCurrentProcess gives a pseudo-handle for this process, which
    // SetProcessAffinityMask accepts with any mask, failing with 0. Threads
    // and tools the harness starts inherit the mask.
    let pinned = unsafe { SetProcessAffinityMask(GetCurrentProcess(), mask) };
    if pinned == 0 {
        Err(format!("--pin: cores {cores:?} refused"))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn pin(_cores: &[usize]) -> Result<(), String> {
    Err("--pin works on Windows only; run under taskset elsewhere".into())
}
