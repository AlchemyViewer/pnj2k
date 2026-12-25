//! `pnj2k bench`: decode and encode throughput over a folder of
//! codestreams, by image size, and of prefixes of them, with what the
//! machine was doing.
//!
//! Every measurement is a file's least time over its runs, after one run
//! that is not timed, and is guarded: a fixed piece of arithmetic is timed
//! before and after it, and a measurement taken while that reads more
//! than 5% over the least of its last 512 readings is taken again, up to
//! three times, and flagged where it stays disturbed. A busy SMT sibling
//! of the core the tool runs on slows it by 10 to 25% for seconds at a
//! time, which the guard sees where a figure alone does not; a core held
//! busy for minutes settles a few per cent below the clock it starts at,
//! which the recent least follows.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use clap::Args;
use pnj2k::decode::{ImageMut, PixelFormat};
use pnj2k::{
    Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Limits, Mode,
};

use crate::failure::{self, Failure};
use crate::json::Value;

/// The files the bench reads.
const EXTENSIONS: [&str; 7] = ["j2c", "j2k", "jpc", "jp2", "jph", "jhc", "texture"];

/// The largest side of each size class.
const CLASSES: [u32; 8] = [32, 64, 128, 256, 512, 1024, 2048, u32::MAX];

#[derive(Args)]
pub(crate) struct BenchArgs {
    /// Codestreams, JP2 or JPH files, or folders of them, searched
    /// throughout, but for links: .j2c, .j2k, .jpc, .jp2, .jph, .jhc and
    /// .texture.
    #[arg(value_name = "PATH", required = true)]
    paths: Vec<PathBuf>,
    /// Time decodes into pixels. With neither --decode nor --encode, both
    /// are timed.
    #[arg(long)]
    decode: bool,
    /// Time encodes of each decoded image with Second Life's preset,
    /// lossless where the file is.
    #[arg(long)]
    encode: bool,
    /// Discard N resolution levels in every decode.
    #[arg(long, value_name = "N", default_value_t = 0)]
    reduce: u8,
    /// Decode prefixes of each file too: percentages of its bytes
    /// (25%), byte counts (600), or `layers`, the end of each quality
    /// layer. Comma-separated.
    #[arg(long, value_name = "LIST", value_delimiter = ',')]
    prefixes: Vec<String>,
    /// Pin the tool to logical CPU N, or to several (0,2,4), or `none`.
    /// The default is the last CPU the tool may run on.
    #[arg(long, value_name = "CPU")]
    cpu: Option<String>,
    /// Decode and encode threads.
    #[arg(long, value_name = "N", default_value_t = 1)]
    threads: usize,
    /// Timed runs of each file, after one that is not timed.
    #[arg(long, value_name = "N", default_value_t = 5)]
    runs: u32,
    /// Write a JSON report: the machine, every file, and every table.
    #[arg(long)]
    json: bool,
    /// Report each stage's share of the decodes (the tool built with its
    /// `timing` feature).
    #[arg(long)]
    stages: bool,
}

/// A prefix to decode: a share of a file's bytes, a byte count, or the
/// end of a quality layer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Prefix {
    Bytes(usize),
    Percent(u32),
    Layer(u16),
}

impl Prefix {
    fn name(&self) -> String {
        match self {
            Prefix::Percent(p) => format!("{p}%"),
            Prefix::Bytes(n) => format!("{n} B"),
            Prefix::Layer(0) => "layers".into(),
            Prefix::Layer(l) => format!("layer {l}"),
        }
    }
}

/// What one file gave.
#[derive(Debug, Default)]
struct Row {
    path: String,
    width: u32,
    height: u32,
    /// The channels decoded; the codestream's components where it was not.
    channels: u16,
    reversible: bool,
    bytes: usize,
    /// The least time of each measurement, and whether it stayed
    /// disturbed.
    decode: Option<(Duration, bool)>,
    encode: Option<(Duration, bool)>,
    prefixes: Vec<(Prefix, usize, Duration, bool)>,
    /// The stages of the least decode, as fractions of its time.
    stages: Option<[f64; 5]>,
    /// Why it could not be read or timed, where it could not.
    error: Option<Failure>,
}

impl Row {
    fn megapixels(&self) -> f64 {
        f64::from(self.width) * f64::from(self.height) / 1e6
    }

    fn class(&self) -> u32 {
        let side = self.width.max(self.height);
        CLASSES.into_iter().find(|&c| side <= c).unwrap_or(u32::MAX)
    }
}

pub(crate) fn run(args: &BenchArgs) -> Result<(), Failure> {
    if args.runs == 0 {
        return Err(Failure::usage("--runs takes at least 1"));
    }
    let all = !(args.decode || args.encode);
    let (decode, encode) = (all || args.decode, all || args.encode);
    if args.stages && !cfg!(feature = "timing") {
        return Err(Failure::usage(
            "--stages needs the tool built with its `timing` feature",
        ));
    }
    let prefixes = parse_prefixes(&args.prefixes)?;
    let files = collect(&args.paths)?;
    if files.is_empty() {
        return Err(Failure::usage("no codestream found in the paths given"));
    }
    let mut machine = Machine::before(args.cpu.as_deref())?;
    let threads = (args.threads > 1).then(|| pnj2k::decode::ScopedThreads::new(args.threads));
    let mut guard = Guard::new();
    let mut rows = Vec::with_capacity(files.len());
    let mut decoder = Decoder::new();
    let mut pixels = Vec::new();
    for (i, path) in files.iter().enumerate() {
        if !args.json {
            eprint!("\r[{}/{}] {}", i + 1, files.len(), path.display());
        }
        let mut row = Row {
            path: path.display().to_string(),
            ..Row::default()
        };
        let mut req = DecodeRequest::new().reduce(args.reduce);
        if let Some(t) = &threads {
            req = req.parallel_in(t);
        }
        let opts = Opts {
            runs: args.runs,
            decode,
            encode,
            stages: args.stages,
        };
        let executor = threads.as_ref().map(|t| t as &dyn pnj2k::decode::Executor);
        let timed = failure::read_file(path).and_then(|data| {
            row.bytes = data.len();
            measure(
                &data,
                &req,
                executor,
                &opts,
                &prefixes,
                &mut decoder,
                &mut pixels,
                &mut guard,
                &mut row,
            )
            .map_err(|e| Failure::codec(path, "cannot time", &e))
        });
        row.error = timed.err();
        rows.push(row);
    }
    if !args.json {
        eprintln!();
    }
    machine.after();
    machine.disturbed = guard.disturbed;
    machine.guard = guard.least;
    machine.settled = guard.baseline();
    let outcome = Failure::of_files(rows.iter().filter_map(|r| r.error.as_ref()));
    let report = if args.json {
        json(&machine, &rows, &prefixes).to_pretty()
    } else {
        text(&machine, &rows, &prefixes, args)
    };
    failure::print(report)?;
    outcome
}

/// The options each file's measurement takes.
struct Opts {
    runs: u32,
    decode: bool,
    encode: bool,
    stages: bool,
}

fn parse_prefixes(list: &[String]) -> Result<Vec<Prefix>, Failure> {
    let mut out = Vec::new();
    for item in list {
        let item = item.trim();
        if item == "layers" {
            out.push(Prefix::Layer(0));
        } else if let Some(p) = item.strip_suffix('%') {
            match p.parse::<u32>() {
                Ok(p) if (1..100).contains(&p) => out.push(Prefix::Percent(p)),
                _ => return Err(Failure::usage(format!("a prefix of {item}: 1% to 99%"))),
            }
        } else {
            match item.parse::<usize>() {
                Ok(n) if n > 0 => out.push(Prefix::Bytes(n)),
                _ => {
                    return Err(Failure::usage(format!(
                        "a prefix of {item}: a percentage, a byte count or `layers`"
                    )));
                }
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Every codestream in `paths`, folders searched throughout, in order.
fn collect(paths: &[PathBuf]) -> Result<Vec<PathBuf>, Failure> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            walk(p, &mut out)?;
        } else {
            out.push(p.clone());
        }
    }
    Ok(out)
}

/// The codestreams in folder `dir` and the folders in it. A link there is
/// not followed, to a folder or to a file: one that leads back up would
/// give each file again for every time round, and another could lead
/// anywhere.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Failure> {
    let entries = std::fs::read_dir(dir).map_err(|e| Failure::failed(dir, "cannot read", e))?;
    let mut found: Vec<(PathBuf, bool)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            // The entry's own type, not that of what it links to.
            let kind = entry.file_type().ok()?;
            (!kind.is_symlink()).then(|| (entry.path(), kind.is_dir()))
        })
        .collect();
    found.sort();
    for (p, folder) in found {
        if folder {
            walk(&p, out)?;
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        {
            out.push(p);
        }
    }
    Ok(())
}

/// The probe readings a guard compares a new one with.
const WINDOW: usize = 512;

/// A fixed piece of arithmetic, under half a millisecond, whose time tells
/// whether the core runs as it did: the guard of every measurement.
struct Guard {
    /// The least reading, and the last [`WINDOW`].
    least: Duration,
    recent: VecDeque<Duration>,
    /// Measurements that stayed disturbed through their retries.
    disturbed: u32,
}

impl Guard {
    /// A guard whose core has run the arithmetic for a second, so that
    /// its readings start from the clock the core keeps.
    fn new() -> Self {
        let mut g = Self {
            least: Duration::MAX,
            recent: VecDeque::with_capacity(WINDOW + 1),
            disturbed: 0,
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            g.probe();
        }
        g
    }

    /// Times the arithmetic, keeping the reading.
    fn probe(&mut self) -> Duration {
        let start = Instant::now();
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..400_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
        }
        std::hint::black_box(x);
        let t = start.elapsed();
        self.least = self.least.min(t);
        self.recent.push_back(t);
        if self.recent.len() > WINDOW {
            self.recent.pop_front();
        }
        t
    }

    /// The least of the last readings.
    fn baseline(&self) -> Duration {
        self.recent.iter().copied().min().unwrap_or(self.least)
    }

    /// Whether a reading now is within 5% of the recent least.
    fn quiet(&mut self) -> bool {
        let base = self.baseline();
        let t = self.probe();
        t.as_nanos() * 100 <= base.as_nanos() * 105
    }

    /// The least time of `runs` runs of `f`, after one that is not timed,
    /// each between two quiet probes where it can be, and whether one of
    /// them stayed disturbed through three tries; and what the run of that
    /// least time gave.
    fn time<T, E>(
        &mut self,
        runs: u32,
        mut f: impl FnMut() -> Result<T, E>,
    ) -> Result<((Duration, bool), T), E> {
        let mut gave = f()?;
        let (mut least, mut disturbed) = (Duration::MAX, false);
        for _ in 0..runs {
            let mut tries = 0;
            loop {
                let before = self.quiet();
                let start = Instant::now();
                let given = f()?;
                let t = start.elapsed();
                let after = self.quiet();
                tries += 1;
                let quiet = before && after;
                if quiet || tries == 3 {
                    if t < least {
                        (least, gave) = (t, given);
                    }
                    if !quiet {
                        disturbed = true;
                        self.disturbed += 1;
                    }
                    break;
                }
            }
        }
        Ok(((least, disturbed), gave))
    }
}

/// Times what `opts` asks of one file.
#[expect(
    clippy::too_many_arguments,
    reason = "a file's measurement and what it reuses"
)]
fn measure(
    data: &[u8],
    req: &DecodeRequest<'_>,
    threads: Option<&dyn pnj2k::decode::Executor>,
    opts: &Opts,
    prefixes: &[Prefix],
    decoder: &mut Decoder,
    pixels: &mut Vec<u8>,
    guard: &mut Guard,
    row: &mut Row,
) -> Result<(), Error> {
    let cs = Codestream::parse(data, Mode::Lenient)?;
    let info = cs.info();
    row.channels = info.components;
    row.reversible = info.reversible;
    // Pixels of 8 bits; the first four components of an image of more.
    let req = if info.components > 4 {
        req.clone().components(0..4)
    } else {
        req.clone()
    };
    let shape = cs.decoded_shape(&req.clone().format(eight_bits(&cs, &req)?))?;
    let req = req.format(shape.format);
    (row.width, row.height) = (shape.width, shape.height);
    row.channels = shape.format.channels() as u16;
    let row_bytes = u64::from(shape.width) * shape.format.channels() as u64;
    let bytes = row_bytes.saturating_mul(u64::from(shape.height));
    let len = hold(pixels, bytes, cs.limits())?;
    let stride = row_bytes as usize;
    let decode_into = |data: &[u8], decoder: &mut Decoder, pixels: &mut Vec<u8>| {
        let cs = Codestream::parse(data, Mode::Lenient)?;
        let (w, h) = (shape.width, shape.height);
        let out = ImageMut::new(&mut pixels[..len], w, h, stride);
        decoder.decode_into(&cs, data, &req, out)?;
        Ok::<_, Error>(stages(decoder))
    };
    if opts.decode {
        let (time, stages) = guard.time(opts.runs, || decode_into(data, decoder, pixels))?;
        row.decode = Some(time);
        // The shares of the decode whose time that is.
        row.stages = opts.stages.then(|| {
            let total: f64 = stages.iter().map(Duration::as_secs_f64).sum();
            stages.map(|d| d.as_secs_f64() / total.max(f64::MIN_POSITIVE))
        });
    }
    for p in prefixes {
        let ends: Vec<(Prefix, usize)> = match *p {
            Prefix::Percent(q) => vec![(p.clone(), data.len() * q as usize / 100)],
            Prefix::Bytes(n) => vec![(p.clone(), n)],
            Prefix::Layer(_) => (1..=info.layers)
                .map(|l| (Prefix::Layer(l), layer_end(data, l)))
                .collect(),
        };
        for (p, n) in ends {
            if n == 0 || n >= data.len() {
                continue;
            }
            let prefix = &data[..n];
            // A prefix that ends inside the main header is truncated, by
            // design, and has nothing to time.
            if Codestream::parse(prefix, Mode::Lenient).is_err() {
                continue;
            }
            let ((t, d), _) = guard.time(opts.runs, || decode_into(prefix, decoder, pixels))?;
            row.prefixes.push((p, n, t, d));
        }
    }
    if opts.encode {
        decode_into(data, decoder, pixels)?;
        let channels = shape.format.channels() as u8;
        let params = EncodeParams::second_life()
            .into_builder()
            .reversible(info.reversible)
            .build()
            .expect("the preset's parameters are in range");
        let mut encoder = Encoder::new(params);
        let image = ImageRef::new(&pixels[..len], shape.width, shape.height, stride, channels);
        let (time, ()) = match threads {
            Some(t) => guard.time(opts.runs, || {
                encoder.parallel_in(t).encode(&image).map(drop)
            })?,
            None => guard.time(opts.runs, || encoder.encode(&image).map(drop))?,
        };
        row.encode = Some(time);
    }
    Ok(())
}

/// What `decoder`'s last decode spent in each stage, by [`STAGE_NAMES`]:
/// nothing where the tool is not built to time them, which refuses
/// `--stages`.
fn stages(decoder: &Decoder) -> [Duration; 5] {
    #[cfg(feature = "timing")]
    {
        let t = decoder.timings();
        [t.parse, t.tier1, t.wavelet, t.pack, t.other]
    }
    #[cfg(not(feature = "timing"))]
    {
        let _ = decoder;
        [Duration::ZERO; 5]
    }
}

/// Makes `pixels` hold `bytes` bytes, and gives how many that is. A decode
/// within `limits` refuses an output of more than they allow, but only
/// once it is handed the buffer: one that large is refused here, before it
/// is allocated.
fn hold(pixels: &mut Vec<u8>, bytes: u64, limits: &Limits) -> Result<usize, Error> {
    let limit = limits.max_decoded_bytes;
    if bytes > limit {
        return Err(Error::LimitExceeded {
            what: "decoded bytes",
            value: bytes,
            limit,
        });
    }
    let len = usize::try_from(bytes).map_err(|_| Error::OutOfMemory)?;
    pixels.try_reserve_exact(len.saturating_sub(pixels.len()))?;
    pixels.resize(len, 0);
    Ok(len)
}

/// The 8-bit format of the channels `req` gives of `cs`.
fn eight_bits(cs: &Codestream, req: &DecodeRequest<'_>) -> Result<PixelFormat, Error> {
    let shape = cs.decoded_shape(req)?;
    Ok(PixelFormat::from_channels(shape.format.channels(), 8).unwrap_or(shape.format))
}

/// The shortest prefix of `data` that holds `layer` layers whole at full
/// size.
fn layer_end(data: &[u8], layer: u16) -> usize {
    let holds = |n: usize| {
        Codestream::parse(&data[..n], Mode::Lenient)
            .and_then(|cs| cs.reach(&data[..n]))
            .is_ok_and(|r| r.layers(0).is_some_and(|l| l >= layer))
    };
    let (mut lo, mut hi) = (0, data.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if holds(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

/// What the machine was and was doing.
#[derive(Debug, Default)]
struct Machine {
    cpu: String,
    logical: usize,
    os: String,
    simd: &'static str,
    /// The CPUs pinned to, and whether pinning took.
    pinned: Vec<usize>,
    pin: String,
    power: String,
    load_before: String,
    load_after: String,
    guard: Duration,
    /// The guard's recent least at the end.
    settled: Duration,
    disturbed: u32,
}

impl Machine {
    fn before(cpu: Option<&str>) -> Result<Self, Failure> {
        let logical = std::thread::available_parallelism().map_or(1, usize::from);
        let allowed = allowed().unwrap_or_else(|| format!("0-{}", logical - 1));
        let pinned = chosen(cpu, &allowed)?;
        let mut m = Self {
            cpu: cpu_name(),
            logical,
            os: os_name(),
            simd: simd(),
            power: power(&pinned),
            load_before: load(&pinned),
            ..Self::default()
        };
        m.pin = if pinned.is_empty() {
            "not pinned".into()
        } else {
            pin(&pinned)
        };
        m.pinned = pinned;
        Ok(m)
    }

    fn after(&mut self) {
        self.load_after = load(&self.pinned);
    }
}

/// The CPUs `cpu` asks for of those `allowed` lists: the last of them where
/// it asks for none by name, and no CPU where it is `none`.
fn chosen(cpu: Option<&str>, allowed: &str) -> Result<Vec<usize>, Failure> {
    let cpus = cpu_list(allowed);
    match cpu {
        Some("none") => Ok(Vec::new()),
        None => Ok(cpus.last().copied().into_iter().collect()),
        Some(list) => list
            .split(',')
            .map(|c| {
                let c = c.trim().parse().ok().filter(|c| cpus.contains(c));
                c.ok_or_else(|| Failure::usage(format!("--cpu {list}: of CPUs {allowed}")))
            })
            .collect(),
    }
}

/// The CPUs the tool may run on, as Linux lists them (`0-5,8`): of the
/// affinity it was started with, whose CPUs have any numbers. `None`
/// elsewhere.
fn allowed() -> Option<String> {
    let status = read("/proc/self/status")?;
    let list = status
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))?;
    Some(list.trim().to_string())
}

/// The CPUs of a list as Linux writes one: `0-5,8`.
fn cpu_list(list: &str) -> Vec<usize> {
    list.split(',')
        .filter_map(|r| {
            let (first, last) = r.split_once('-').unwrap_or((r, r));
            let (first, last): (usize, usize) =
                (first.trim().parse().ok()?, last.trim().parse().ok()?);
            Some(first..=last)
        })
        .flatten()
        .collect()
}

/// A command's standard output, trimmed, where it runs and succeeds.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

fn cpu_name() -> String {
    let name = if cfg!(windows) {
        output(
            "reg",
            &[
                "query",
                r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
                "/v",
                "ProcessorNameString",
            ],
        )
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.split("REG_SZ").nth(1).map(|v| v.trim().to_string()))
        })
    } else if cfg!(target_os = "macos") {
        output("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        read("/proc/cpuinfo").and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|v| v.trim().to_string())
        })
    };
    name.unwrap_or_else(|| "unknown".into())
}

fn os_name() -> String {
    let version = if cfg!(windows) {
        output("cmd", &["/c", "ver"])
    } else if cfg!(target_os = "macos") {
        output("sw_vers", &["-productVersion"]).map(|v| format!("macOS {v}"))
    } else {
        read("/etc/os-release").and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
    };
    version.unwrap_or_else(|| std::env::consts::OS.into())
}

/// The widest vector instructions the decoder can use here.
fn simd() -> &'static str {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("avx512bw") {
            return "AVX-512";
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            return "AVX2";
        }
        if std::is_x86_feature_detected!("sse4.2") {
            return "SSE4.2";
        }
        "SSE2"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "NEON"
    }
    #[cfg(target_arch = "wasm32")]
    {
        "simd128"
    }
    #[cfg(not(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "wasm32"
    )))]
    {
        "scalar"
    }
}

/// The power plan, or the pinned CPUs' governor and energy preference.
fn power(cpus: &[usize]) -> String {
    if cfg!(windows) {
        return output("powercfg", &["/getactivescheme"])
            .and_then(|s| {
                let (_, name) = s.split_once('(')?;
                Some(name.trim_end_matches(')').to_string())
            })
            .map_or_else(|| "unknown".into(), |n| format!("power plan {n}"));
    }
    if cfg!(target_os = "macos") {
        return output("pmset", &["-g"])
            .and_then(|s| {
                s.lines()
                    .find(|l| l.trim_start().starts_with("lowpowermode"))
                    .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            })
            .unwrap_or_else(|| "unknown".into());
    }
    let cpu = cpus.first().copied().unwrap_or(0);
    let at = |f: &str| read(&format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/{f}"));
    let mut parts = Vec::new();
    if let Some(g) = at("scaling_governor") {
        parts.push(format!("governor {g}"));
    }
    if let Some(e) = at("energy_performance_preference") {
        parts.push(format!("energy preference {e}"));
    }
    if let Some(p) = read("/sys/firmware/acpi/platform_profile") {
        parts.push(format!("platform profile {p}"));
    }
    if parts.is_empty() {
        "unknown".into()
    } else {
        parts.join(", ")
    }
}

/// The CPUs that share a core with `cpu`: its SMT siblings.
fn siblings(cpu: usize, logical: usize) -> Vec<usize> {
    if let Some(list) = read(&format!(
        "/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list"
    )) {
        return cpu_list(&list).into_iter().filter(|&c| c != cpu).collect();
    }
    // Windows numbers a core's two threads one after the other.
    if cfg!(windows) && (cpu ^ 1) < logical {
        return vec![cpu ^ 1];
    }
    Vec::new()
}

/// The system's load, and how busy the pinned CPUs and their siblings
/// were over a second.
fn load(cpus: &[usize]) -> String {
    let logical = std::thread::available_parallelism().map_or(1, usize::from);
    let mut watched: Vec<usize> = cpus.to_vec();
    for &c in cpus {
        watched.extend(siblings(c, logical));
    }
    watched.sort_unstable();
    watched.dedup();
    let mut parts = Vec::new();
    if cfg!(windows) {
        let mut counters = vec![r"\Processor(_Total)\% Processor Time".to_string()];
        counters.extend(
            watched
                .iter()
                .map(|c| format!(r"\Processor({c})\% Processor Time")),
        );
        let mut args: Vec<&str> = counters.iter().map(String::as_str).collect();
        args.extend(["-si", "1", "-sc", "1"]);
        if let Some(out) = output("typeperf", &args) {
            // The header line names the counters, the next holds a sample.
            let lines: Vec<&str> = out.lines().filter(|l| l.starts_with('"')).collect();
            if let Some(sample) = lines.get(1) {
                let values: Vec<String> = sample
                    .split(',')
                    .skip(1)
                    .map(|v| {
                        v.trim_matches('"')
                            .parse::<f64>()
                            .map_or("?".into(), |v| format!("{v:.0}%"))
                    })
                    .collect();
                if let Some((total, each)) = values.split_first() {
                    parts.push(format!("all CPUs {total} busy"));
                    for (c, v) in watched.iter().zip(each) {
                        parts.push(format!("CPU {c} {v}"));
                    }
                }
            }
        }
    } else {
        let avg = if cfg!(target_os = "macos") {
            output("sysctl", &["-n", "vm.loadavg"])
                .map(|s| s.trim_matches(|c| c == '{' || c == '}').trim().to_string())
        } else {
            read("/proc/loadavg")
                .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        };
        if let Some(a) = avg {
            parts.push(format!("load average {a}"));
        }
        if let (Some(a), true) = (read("/proc/stat"), !watched.is_empty()) {
            std::thread::sleep(Duration::from_secs(1));
            if let Some(b) = read("/proc/stat") {
                for &c in &watched {
                    if let Some(busy) = busy_share(&a, &b, c) {
                        parts.push(format!("CPU {c} {busy:.0}%"));
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        "unknown".into()
    } else {
        parts.join(", ")
    }
}

/// CPU `cpu`'s busy share between two readings of /proc/stat, in per cent.
fn busy_share(a: &str, b: &str, cpu: usize) -> Option<f64> {
    let times = |s: &str| -> Option<(u64, u64)> {
        let line = s.lines().find(|l| l.starts_with(&format!("cpu{cpu} ")))?;
        let v: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|x| x.parse().ok())
            .collect();
        let idle = v.get(3)? + v.get(4).copied().unwrap_or(0);
        Some((v.iter().sum(), idle))
    };
    let ((ta, ia), (tb, ib)) = (times(a)?, times(b)?);
    let total = tb.checked_sub(ta)?.max(1);
    Some(100.0 * (total - ib.saturating_sub(ia)) as f64 / total as f64)
}

/// Pins the tool's process to `cpus` with the system's own tool, and says
/// whether it took.
fn pin(cpus: &[usize]) -> String {
    let pid = std::process::id().to_string();
    let list: Vec<String> = cpus.iter().map(usize::to_string).collect();
    let list = list.join(",");
    if cfg!(windows) {
        if cpus.iter().any(|&c| c >= 64) {
            return format!("not pinned: CPUs past 63 are in another processor group ({list})");
        }
        let mask: u64 = cpus.iter().fold(0, |m, &c| m | 1 << c);
        let script = format!(
            "$p = Get-Process -Id {pid}; $p.ProcessorAffinity = [IntPtr]{mask}; $p.Refresh(); [int64]$p.ProcessorAffinity"
        );
        let shells = ["pwsh", "powershell"];
        for shell in shells {
            if let Some(out) = output(
                shell,
                &["-NoProfile", "-NonInteractive", "-Command", &script],
            ) {
                return if out.trim().parse::<u64>() == Ok(mask) {
                    format!("pinned to CPU {list}")
                } else {
                    format!("not pinned: the affinity reads {out}")
                };
            }
        }
        return "not pinned: PowerShell did not run".into();
    }
    if cfg!(target_os = "macos") {
        return "not pinned: macOS has no CPU affinity".into();
    }
    let taskset = Command::new("taskset")
        .args(["-a", "-p", "-c", &list, &pid])
        .output();
    match taskset {
        Ok(out) if out.status.success() => {
            format!("pinned to CPU {}", allowed().unwrap_or(list))
        }
        Ok(out) => {
            let why = String::from_utf8_lossy(&out.stderr);
            format!("not pinned: taskset failed: {}", why.trim())
        }
        Err(e) => format!("not pinned: taskset did not run: {e}"),
    }
}

const STAGE_NAMES: [&str; 5] = ["parse", "tier1", "wavelet", "pack", "other"];

/// Megapixels a second of the rows each measurement of `get` gives, from
/// each file's least time.
fn rate(rows: &[&Row], get: impl Fn(&Row) -> Option<Duration>) -> Option<f64> {
    let (mut mp, mut secs) = (0.0, 0.0);
    for r in rows {
        if let Some(t) = get(r) {
            mp += r.megapixels();
            secs += t.as_secs_f64();
        }
    }
    (secs > 0.0).then_some(mp / secs)
}

fn class_name(c: u32) -> String {
    if c == u32::MAX {
        "over 2048".into()
    } else {
        format!("<= {c}")
    }
}

/// The rows by size class and channels.
fn groups(rows: &[Row]) -> BTreeMap<(u32, u16), Vec<&Row>> {
    let mut g: BTreeMap<(u32, u16), Vec<&Row>> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.error.is_none()) {
        g.entry((r.class(), r.channels)).or_default().push(r);
    }
    g
}

fn mps(v: Option<f64>) -> String {
    v.map_or_else(|| "-".into(), |v| format!("{v:.1}"))
}

fn text(m: &Machine, rows: &[Row], prefixes: &[Prefix], args: &BenchArgs) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "pnj2k {} bench", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        s,
        "CPU        {} ({} logical), {}",
        m.cpu, m.logical, m.simd
    );
    let _ = writeln!(s, "System     {}", m.os);
    let _ = writeln!(s, "Pinning    {}", m.pin);
    let _ = writeln!(s, "Power      {}", m.power);
    let _ = writeln!(s, "Load       before: {}", m.load_before);
    let _ = writeln!(s, "           after:  {}", m.load_after);
    let _ = writeln!(
        s,
        "Runs       least of {} after one, {} thread(s), reduce {}; guard {:.0} us at least, {:.0} at the end; {} measurement(s) stayed disturbed",
        args.runs,
        args.threads,
        args.reduce,
        m.guard.as_secs_f64() * 1e6,
        m.settled.as_secs_f64() * 1e6,
        m.disturbed
    );
    let failed: Vec<&Failure> = rows.iter().filter_map(|r| r.error.as_ref()).collect();
    let _ = writeln!(s, "Files      {} read, {} failed", rows.len(), failed.len());
    for message in failed.iter().filter_map(|f| f.message()) {
        let _ = writeln!(s, "  {message}");
    }
    let _ = writeln!(s, "\nMegapixels a second, by largest side and channels:");
    let _ = writeln!(
        s,
        "{:<10} {:>3} {:>6} {:>9} {:>9} {:>9}",
        "side", "ch", "files", "MP", "decode", "encode"
    );
    let g = groups(rows);
    for ((class, ch), rs) in &g {
        let mp: f64 = rs.iter().map(|r| r.megapixels()).sum();
        let _ = writeln!(
            s,
            "{:<10} {:>3} {:>6} {:>9.2} {:>9} {:>9}",
            class_name(*class),
            ch,
            rs.len(),
            mp,
            mps(rate(rs, |r| r.decode.map(|d| d.0))),
            mps(rate(rs, |r| r.encode.map(|d| d.0))),
        );
    }
    let all: Vec<&Row> = rows.iter().filter(|r| r.error.is_none()).collect();
    let _ = writeln!(
        s,
        "{:<10} {:>3} {:>6} {:>9.2} {:>9} {:>9}",
        "all",
        "",
        all.len(),
        all.iter().map(|r| r.megapixels()).sum::<f64>(),
        mps(rate(&all, |r| r.decode.map(|d| d.0))),
        mps(rate(&all, |r| r.encode.map(|d| d.0))),
    );
    if !prefixes.is_empty() {
        let names = prefix_names(rows);
        let _ = writeln!(
            s,
            "\nPrefixes: mean milliseconds a decode (megapixels a second), by largest side:"
        );
        let _ = write!(s, "{:<10}", "side");
        for n in &names {
            let _ = write!(s, " {n:>16}");
        }
        let _ = writeln!(s, " {:>16}", "whole");
        let mut by_class: BTreeMap<u32, Vec<&Row>> = BTreeMap::new();
        for r in &all {
            by_class.entry(r.class()).or_default().push(r);
        }
        for (class, rs) in &by_class {
            let _ = write!(s, "{:<10}", class_name(*class));
            for n in &names {
                let cell = prefix_cell(rs, |r| {
                    r.prefixes.iter().find(|p| &p.0.name() == n).map(|p| p.2)
                });
                let _ = write!(s, " {cell:>16}");
            }
            let _ = writeln!(s, " {:>16}", prefix_cell(rs, |r| r.decode.map(|d| d.0)));
        }
    }
    if rows.iter().any(|r| r.stages.is_some()) {
        let _ = writeln!(
            s,
            "\nStages, share of the least decode's time, by largest side:"
        );
        let _ = write!(s, "{:<10}", "side");
        for n in STAGE_NAMES {
            let _ = write!(s, " {n:>8}");
        }
        s.push('\n');
        let mut by_class: BTreeMap<u32, Vec<[f64; 5]>> = BTreeMap::new();
        for r in &all {
            if let Some(st) = r.stages {
                by_class.entry(r.class()).or_default().push(st);
            }
        }
        for (class, v) in &by_class {
            let _ = write!(s, "{:<10}", class_name(*class));
            for k in 0..5 {
                let mean = v.iter().map(|st| st[k]).sum::<f64>() / v.len() as f64;
                let _ = write!(s, " {:>7.1}%", mean * 100.0);
            }
            s.push('\n');
        }
    }
    s
}

/// Every prefix's name the rows hold, in order.
fn prefix_names(rows: &[Row]) -> Vec<String> {
    let mut all: Vec<&Prefix> = rows
        .iter()
        .flat_map(|r| r.prefixes.iter().map(|p| &p.0))
        .collect();
    all.sort();
    all.dedup();
    all.into_iter().map(Prefix::name).collect()
}

/// The mean time of the rows `get` gives a time for, and their megapixels
/// a second.
fn prefix_cell(rows: &[&Row], get: impl Fn(&Row) -> Option<Duration>) -> String {
    let times: Vec<(f64, f64)> = rows
        .iter()
        .filter_map(|r| get(r).map(|t| (t.as_secs_f64(), r.megapixels())))
        .collect();
    if times.is_empty() {
        return "-".into();
    }
    let secs: f64 = times.iter().map(|t| t.0).sum();
    let mp: f64 = times.iter().map(|t| t.1).sum();
    format!("{:.2} ({:.0})", secs * 1e3 / times.len() as f64, mp / secs)
}

fn json(m: &Machine, rows: &[Row], prefixes: &[Prefix]) -> Value {
    let ms = |d: Option<(Duration, bool)>| {
        d.map_or(Value::Null, |d| Value::Real(d.0.as_secs_f64() * 1e3))
    };
    let files = rows
        .iter()
        .map(|r| {
            let mut fields = vec![
                ("path", Value::String(r.path.clone())),
                ("width", r.width.into()),
                ("height", r.height.into()),
                ("channels", r.channels.into()),
                ("reversible", r.reversible.into()),
                ("bytes", Value::Number(r.bytes as u64)),
                ("decode_ms", ms(r.decode)),
                ("encode_ms", ms(r.encode)),
                (
                    "disturbed",
                    [r.decode, r.encode].iter().flatten().any(|d| d.1).into(),
                ),
                (
                    "prefixes",
                    Value::Array(
                        r.prefixes
                            .iter()
                            .map(|(p, n, t, d)| {
                                Value::Object(vec![
                                    ("prefix", Value::String(p.name())),
                                    ("bytes", Value::Number(*n as u64)),
                                    ("decode_ms", Value::Real(t.as_secs_f64() * 1e3)),
                                    ("disturbed", (*d).into()),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ];
            if let Some(st) = r.stages {
                fields.push((
                    "stages",
                    Value::Object(
                        STAGE_NAMES
                            .iter()
                            .zip(st)
                            .map(|(&n, v)| (n, Value::Real(v)))
                            .collect(),
                    ),
                ));
            }
            if let Some(message) = r.error.as_ref().and_then(Failure::message) {
                fields.push(("error", Value::String(message.into())));
            }
            Value::Object(fields)
        })
        .collect();
    let classes = groups(rows)
        .iter()
        .map(|((class, ch), rs)| {
            Value::Object(vec![
                (
                    "largest_side",
                    if *class == u32::MAX {
                        Value::Null
                    } else {
                        (*class).into()
                    },
                ),
                ("channels", (*ch).into()),
                ("files", Value::Number(rs.len() as u64)),
                (
                    "megapixels",
                    Value::Real(rs.iter().map(|r| r.megapixels()).sum()),
                ),
                (
                    "decode_mp_s",
                    rate(rs, |r| r.decode.map(|d| d.0)).map_or(Value::Null, Value::Real),
                ),
                (
                    "encode_mp_s",
                    rate(rs, |r| r.encode.map(|d| d.0)).map_or(Value::Null, Value::Real),
                ),
            ])
        })
        .collect();
    Value::Object(vec![
        ("pnj2k", Value::String(env!("CARGO_PKG_VERSION").into())),
        (
            "machine",
            Value::Object(vec![
                ("cpu", Value::String(m.cpu.clone())),
                ("logical_cpus", Value::Number(m.logical as u64)),
                ("simd", Value::String(m.simd.into())),
                ("os", Value::String(m.os.clone())),
                (
                    "pinned",
                    Value::Array(m.pinned.iter().map(|&c| Value::Number(c as u64)).collect()),
                ),
                ("pinning", Value::String(m.pin.clone())),
                ("power", Value::String(m.power.clone())),
                ("load_before", Value::String(m.load_before.clone())),
                ("load_after", Value::String(m.load_after.clone())),
                ("guard_us", Value::Real(m.guard.as_secs_f64() * 1e6)),
                (
                    "guard_settled_us",
                    Value::Real(m.settled.as_secs_f64() * 1e6),
                ),
                ("disturbed", m.disturbed.into()),
            ]),
        ),
        (
            "prefixes",
            Value::Array(prefixes.iter().map(|p| Value::String(p.name())).collect()),
        ),
        ("classes", Value::Array(classes)),
        ("files", Value::Array(files)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An output past the decode's limit is refused with nothing allocated
    /// for it, as one of the largest image a parse takes is.
    #[test]
    fn a_buffer_past_the_limit_is_not_allocated() {
        let limits = Limits::new();
        let mut pixels = Vec::new();
        assert_eq!(hold(&mut pixels, 64, &limits).unwrap(), 64);
        let held = pixels.capacity();
        let largest = 65_535 * 65_535 * 4;
        for bytes in [limits.max_decoded_bytes + 1, largest, u64::MAX] {
            assert!(matches!(
                hold(&mut pixels, bytes, &limits),
                Err(Error::LimitExceeded { value, .. }) if value == bytes
            ));
            assert_eq!((pixels.len(), pixels.capacity()), (64, held));
        }
        assert_eq!(hold(&mut pixels, 16, &limits).unwrap(), 16);
        assert_eq!(pixels.len(), 16);
    }

    /// CPUs are chosen of those the tool may run on, by their own numbers,
    /// which need not start at 0.
    #[test]
    fn cpus_are_of_those_the_tool_may_use() {
        assert_eq!(cpu_list("0-2,8, 10-11"), [0, 1, 2, 8, 10, 11]);
        assert_eq!(cpu_list("7"), [7]);
        assert_eq!(cpu_list(""), Vec::<usize>::new());
        assert_eq!(chosen(None, "12-13").unwrap(), [13]);
        assert_eq!(chosen(Some("12"), "12-13").unwrap(), [12]);
        assert_eq!(chosen(Some("3, 12"), "0-3,12").unwrap(), [3, 12]);
        assert_eq!(chosen(Some("none"), "12-13").unwrap(), Vec::<usize>::new());
        for asked in ["1", "14", "12,1", "x", ""] {
            assert!(
                matches!(chosen(Some(asked), "12-13"), Err(Failure::Usage(m)) if m.contains("12-13")),
                "--cpu {asked}"
            );
        }
    }

    /// What a measurement gives beside its time is of the run whose time it
    /// is: here the time each run took of itself, which the least holds
    /// whole, and which no slower run's is under.
    #[test]
    fn a_measurement_gives_what_its_least_run_gave() {
        let mut guard = Guard {
            least: Duration::MAX,
            recent: VecDeque::new(),
            disturbed: 0,
        };
        let mut runs = 0;
        let ((least, _), own) = guard
            .time(4, || {
                let start = Instant::now();
                runs += 1;
                // The third the fastest, and the one not timed first.
                std::thread::sleep(Duration::from_millis([20, 15, 1, 25][(runs - 1) % 4]));
                Ok::<_, Error>(start.elapsed())
            })
            .unwrap();
        assert!(own <= least, "a run of {own:?} for a least of {least:?}");
        assert!(runs >= 5, "{runs} runs");
    }
}
