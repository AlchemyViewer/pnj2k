//! OpenJPEG's nonregression files: codestreams and JP2 files from its bug
//! reports and fuzzing, many of them truncated, damaged or hostile, and
//! some that need Part 2 or HTJ2K.
//!
//! Every file is probed, parsed in lenient and strict mode, decoded at
//! full and reduced resolution into pixels and into planes, reached, and
//! extended over prefixes. No call may panic, hold more memory than the
//! default `Limits` allow, or fail with an error that cannot arise from
//! the data, and a file's calls together may not take long. What one call
//! says must agree with what another does: the probe with the parse, a
//! decode's reach and shape with `reach` and `decoded_shape`, and a
//! codestream extended over prefixes with one parsed afresh from each.
//! What the files decode to is pinned: a file decodes in lenient mode at
//! full resolution unless [`EXPECTED`] says why it does not, so a file
//! that stops decoding, or starts to, is caught.
//!
//! A second test reads every file's headers against the dumps OpenJPEG's
//! own tests keep of them; others pin what strict mode refuses of two
//! JP2 files and three codestreams, and take one file's packet header
//! with a 1 where a 0 bit is stuffed for damage.
//!
//! The files and the dumps are fetched by `cargo xtask testdata`;
//! `PNJ2K_CONFORMANCE` names the directory. Run the tests in release: the
//! time each file is allowed assumes an optimised decoder.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use pnj2k::{Codestream, DecodeRequest, Decoder, Error, Limits, Mode, Warning};

struct Counting;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

fn grow(n: usize) {
    let _ = LIVE.try_with(|live| {
        let now = live.get() + n as isize;
        live.set(now);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(now)));
    });
}

fn shrink(n: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get() - n as isize));
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        shrink(layout.size());
        grow(new_size);
        // SAFETY: as for alloc.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrink(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `f` on this thread, giving its result and the most bytes this
/// thread held during it beyond those it held before.
fn peak<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let base = LIVE.with(Cell::get);
    PEAK.with(|p| p.set(base));
    let r = f();
    (r, (PEAK.with(Cell::get) - base).max(0) as u64)
}

/// The files that do not decode in lenient mode at full resolution, in
/// groups: what they fail with ([`kind`]), why, and the files. Every other
/// file decodes.
const EXPECTED: &[(&str, &str, &[&str])] = &[
    (
        "unsupported",
        "Part 2: other wavelet kernels and coding style options",
        &["edf_c2_20.jp2", "issue400.jp2", "issue495.jp2"],
    ),
    (
        "over a limit",
        "an image wider or taller than the default limits' 65535",
        &[
            "broken.jpc",
            "edf_c2_1000290.jp2",
            "edf_c2_1000671.jp2",
            "gdal_fuzzer_check_number_of_tiles.jp2",
            "issue1438.j2k",
            "issue1472-bigloop.j2k",
            "issue432.jp2",
            "issue823.jp2",
        ],
    ),
    (
        "truncated",
        "the data ends before the main header does; in issue820.jp2, after \
         Part 2 marker segments its SIZ flags no capability for, which are \
         skipped",
        &[
            "edf_c2_1673169.jp2",
            "edf_c2_1674177.jp2",
            "issue362-2866.jp2",
            "issue362-2894.jp2",
            "issue820.jp2",
        ],
    ),
    (
        "invalid",
        "SIZ values T.800 A.5.1 does not allow: image and tile geometry, \
         precision, subsampling",
        &[
            "0290cb77c5df21828fa74cf2ab2c84d8.SIGFPE.d25.31.jp2",
            "2539.pdf.SIGFPE.706.1712.jp2",
            "26ccf3651020967f7778238ef5af08af.SIGFPE.d25.527.jp2",
            "27ac957758a35d00d6765a0c86350d9c.SIGFPE.d25.537.jpc",
            "3672da2f1f67bbecad27d7181b4e9d7c.SIGFPE.d25.805.jpc",
            "4035.pdf.SIGSEGV.d8b.3375.jp2",
            "edf_c2_1000234.jp2",
            "edf_c2_10025.jp2",
            "edf_c2_1002767.jp2",
            "edf_c2_101463.jp2",
            "edf_c2_1015644.jp2",
            "edf_c2_225881.jp2",
            "gdal_fuzzer_check_comp_dx_dy.jp2",
            "gdal_fuzzer_unchecked_numresolutions.jp2",
            "issue418.jp2",
            "issue427-illegal-tile-offset.jp2",
            "issue427-null-image-size.jp2",
        ],
    ),
    (
        "invalid",
        "a main header without COD, or with coding style, quantisation, \
         region or progression values T.800 A.6 does not allow",
        &[
            "1888.pdf.asan.35.988.jp2",
            "2977.pdf.asan.67.2198.jp2",
            "3635.pdf.asan.77.2930.jp2",
            "edf_c2_1178956.jp2",
            "gdal_fuzzer_assert_in_opj_j2k_read_SQcd_SQcc.patch.jp2",
            "issue408.jp2",
            "issue413.jp2",
            "issue420.jp2",
            "issue475.jp2",
            "issue476.jp2",
            "oss-fuzz2785.jp2",
        ],
    ),
    (
        "invalid",
        "quantisation with fewer step sizes than subbands (T.800 A.6.4), \
         for 31 or 32 decomposition levels",
        &[
            "4241ac039aba57e6a9c948d519d94216_asan_heap-oob_14650f2_7469_602.jp2",
            "dwt_interleave_h.gsr105.jp2",
            "issue775.j2k",
            "issue775-2.j2k",
            "v4dwt_interleave_h.gsr105.j2k",
        ],
    ),
    (
        "invalid",
        "JP2 boxes that do not fit, or a palette T.800 I.5.3.4 does not allow",
        &[
            "1851.pdf.SIGSEGV.ce9.948.jp2",
            "broken1.jp2",
            "broken3.jp2",
            "edf_c2_1377017.jp2",
            "issue364-38.jp2",
            "issue429.jp2",
            "mem-b2ace68c-1381.jp2",
        ],
    ),
    (
        "invalid",
        "a codestream box that is whole and ends inside the main header: \
         the box's own length cuts SIZ short, not the end of the data, so \
         no longer prefix of the file brings the header more",
        &["issue826.jp2"],
    ),
];

/// The group of [`EXPECTED`] that lists `name`: what it fails with.
fn expected(name: &str) -> Option<&'static str> {
    EXPECTED
        .iter()
        .find(|(_, _, files)| files.contains(&name))
        .map(|&(kind, ..)| kind)
}

/// The longest any file's calls may take together, in a release build; a
/// debug build is allowed twenty times as long.
const TIME_PER_FILE: Duration = Duration::from_secs(60);

fn data_dir() -> PathBuf {
    std::env::var_os("PNJ2K_CONFORMANCE")
        .map(PathBuf::from)
        .expect("set PNJ2K_CONFORMANCE to the directory `cargo xtask testdata` fetches into")
}

/// Every JPEG 2000 file under `dir`, by its path below it.
fn files(dir: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        let entries = fs::read_dir(dir).unwrap_or_else(|e| {
            panic!(
                "{}: {e}: fetch it with `cargo xtask testdata`",
                dir.display()
            )
        });
        for entry in entries {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let path = entry.path();
            if path.is_dir() {
                walk(&path, &format!("{name}/"), out);
            } else if ["j2k", "j2c", "jpc", "jp2", "jph", "jhc"]
                .iter()
                .any(|ext| name.to_ascii_lowercase().ends_with(&format!(".{ext}")))
            {
                out.push(name);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out);
    out.sort();
    out
}

/// What an error says a file is, for [`EXPECTED`] and the counts.
fn kind(e: &Error) -> &'static str {
    match e {
        Error::NotJpeg2000 => "not JPEG 2000",
        Error::Truncated => "truncated",
        Error::Invalid { .. } => "invalid",
        Error::Unsupported(_) => "unsupported",
        Error::LimitExceeded { .. } => "over a limit",
        Error::InvalidRequest(_) => "invalid request",
        Error::OutOfMemory => "out of memory",
        Error::DataMismatch => "data mismatch",
        Error::Strict(_) => "strict",
        Error::Cancelled => "cancelled",
        _ => "another error",
    }
}

/// Errors that no call here may give: the data is always the data parsed,
/// nothing cancels, and the limits keep every allocation small enough for
/// the system to grant.
fn unclean(e: &Error) -> bool {
    matches!(
        e,
        Error::OutOfMemory | Error::DataMismatch | Error::Cancelled
    )
}

/// What one file did: how its lenient decode at full resolution ended,
/// and what went wrong along the way.
struct Report {
    outcome: Result<(), Error>,
    failures: Vec<String>,
}

/// The checks every call on a file passes.
struct Checks {
    /// The most bytes a call may hold.
    allowed: u64,
    failures: Vec<String>,
}

impl Checks {
    /// Checks a call named `what`, which ended with `result` and held
    /// `held` bytes at most.
    fn call(&mut self, what: &str, result: Result<(), &Error>, held: u64) {
        if held > self.allowed {
            let allowed = self.allowed;
            self.fail(format!("{what}: held {held} bytes, allowed {allowed}"));
        }
        if let Err(e) = result
            && unclean(e)
        {
            self.fail(format!("{what}: {e}"));
        }
    }

    fn fail(&mut self, failure: String) {
        self.failures.push(failure);
    }
}

/// Every call on one file, checking the memory each holds against the
/// default limits.
fn exercise(data: &[u8]) -> Report {
    let limits = Limits::default();
    // A decode holds its samples and one tile's layout; a parse, and the
    // codestream a parse keeps, grow with the data.
    let mut checks = Checks {
        allowed: limits.max_decoded_bytes
            + limits.max_layout_bytes
            + 16 * data.len() as u64
            + (1 << 20),
        failures: Vec::new(),
    };

    let (probed, held) = peak(|| pnj2k::probe(data));
    checks.call("probe", probed.as_ref().map(drop), held);

    let mut decoder = Decoder::new();
    let mut outcome = Ok(());
    for mode in [Mode::Lenient, Mode::Strict] {
        let (parsed, held) = peak(|| Codestream::parse(data, mode));
        checks.call(&format!("{mode:?} parse"), parsed.as_ref().map(drop), held);
        let cs = match parsed {
            Ok(cs) => cs,
            Err(e) => {
                if mode == Mode::Lenient {
                    outcome = Err(e);
                }
                continue;
            }
        };
        if mode == Mode::Lenient {
            match &probed {
                Ok(info) if *info == cs.info() => {}
                Ok(info) => checks.fail(format!("probe {info:?}, parse {:?}", cs.info())),
                Err(e) => checks.fail(format!("probe: {e}, but the parse succeeds")),
            }
        }
        let (reach, held) = peak(|| cs.reach(data));
        checks.call(&format!("{mode:?} reach"), reach.as_ref().map(drop), held);

        let levels = cs.min_levels();
        let mut reduces = vec![0, 1, levels, levels.saturating_add(1)];
        reduces.sort_unstable();
        reduces.dedup();
        for reduce in reduces {
            let at = format!("{mode:?} reduce {reduce}");
            let req = DecodeRequest::new().fixed_point(false).reduce(reduce);
            let (planes, held) = peak(|| decoder.decode_planes(&cs, data, &req));
            checks.call(&format!("{at} planes"), planes.as_ref().map(drop), held);
            if reduce == 0 {
                if mode == Mode::Lenient {
                    outcome = planes.as_ref().map(drop).map_err(Clone::clone);
                }
                if let (Ok(planes), Ok(reach)) = (&planes, &reach)
                    && planes.reach() != reach
                {
                    checks.fail(format!("{at}: the decode's reach is not reach's"));
                }
            }
            let (pixels, held) = peak(|| decoder.decode(&cs, data, &req));
            checks.call(&format!("{at} pixels"), pixels.as_ref().map(drop), held);
            match (cs.decoded_shape(&req), &pixels) {
                (Ok(shape), Ok(image)) => {
                    let got = (image.format(), image.width(), image.height());
                    if (shape.format, shape.width, shape.height) != got {
                        checks.fail(format!("{at}: shape {shape:?}, pixels {got:?}"));
                    }
                }
                (Err(e), Ok(_)) => checks.fail(format!("{at}: shape refused ({e})")),
                (_, Err(_)) => {}
            }
        }
    }

    // A codestream extended over growing prefixes decodes each as one
    // parsed afresh from it does, with the same reach.
    let cuts = [
        data.len() / 4,
        data.len() / 2,
        data.len() * 3 / 4,
        data.len(),
    ];
    let first = cuts
        .iter()
        .position(|&cut| Codestream::parse(&data[..cut], Mode::Lenient).is_ok());
    if let Some(first) = first {
        let mut extended = Codestream::parse(&data[..cuts[first]], Mode::Lenient).unwrap();
        for &cut in &cuts[first..] {
            let prefix = &data[..cut];
            let at = format!("extended to {cut} of {} bytes", data.len());
            let (grown, held) = peak(|| extended.extend(prefix));
            checks.call(&at, grown.as_ref().map(drop), held);
            if grown.is_err() {
                break;
            }
            let Ok(fresh) = Codestream::parse(prefix, Mode::Lenient) else {
                checks.fail(format!("{at}: extends, but does not parse"));
                break;
            };
            let req = DecodeRequest::new().fixed_point(false);
            let (a, held) = peak(|| decoder.decode_planes(&extended, prefix, &req));
            checks.call(&format!("{at}, decoded"), a.as_ref().map(drop), held);
            let b = decoder.decode_planes(&fresh, prefix, &req);
            match (&a, &b) {
                (Ok(a), Ok(b)) if a != b => {
                    checks.fail(format!("{at}: decodes otherwise than parsed afresh"));
                }
                (Ok(_), Err(e)) | (Err(e), Ok(_)) => {
                    checks.fail(format!("{at}: one of it and a fresh parse fails ({e})"));
                }
                _ => {}
            }
            let (reach, held) = peak(|| extended.reach(prefix));
            checks.call(&format!("{at}, reached"), reach.as_ref().map(drop), held);
            if let (Ok(r), Ok(f)) = (&reach, fresh.reach(prefix))
                && *r != f
            {
                checks.fail(format!("{at}: reach differs from a fresh parse's"));
            }
        }
    }
    Report {
        outcome,
        failures: checks.failures,
    }
}

/// Runs [`exercise`] on its own thread, so that a panic is caught and a
/// call that does not end is reported rather than waited for.
fn exercise_in_time(data: Vec<u8>, allowed: Duration) -> Result<Report, String> {
    let (send, receive) = mpsc::channel();
    let start = Instant::now();
    thread::spawn(move || {
        let report = panic::catch_unwind(AssertUnwindSafe(|| exercise(&data)));
        let _ = send.send(report);
    });
    match receive.recv_timeout(allowed) {
        Ok(Ok(report)) if start.elapsed() <= allowed => Ok(report),
        Ok(Ok(_)) => Err(format!("took {:?}", start.elapsed())),
        Ok(Err(payload)) => {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            Err(format!("panicked: {message}"))
        }
        Err(_) => Err(format!("still running after {allowed:?}")),
    }
}

#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn every_file_decodes_or_fails_cleanly() {
    let dir = data_dir().join("input").join("nonregression");
    let names = files(&dir);
    assert!(names.len() > 100, "{} files", names.len());
    let allowed = if cfg!(debug_assertions) {
        TIME_PER_FILE * 20
    } else {
        TIME_PER_FILE
    };
    let mut failures = Vec::new();
    let (mut decoded, mut unsupported, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    for name in &names {
        let data = fs::read(dir.join(name)).unwrap();
        let report = match exercise_in_time(data, allowed) {
            Ok(report) => report,
            Err(e) => {
                failures.push(format!("{name}: {e}"));
                continue;
            }
        };
        failures.extend(report.failures.iter().map(|f| format!("{name}: {f}")));
        match (&report.outcome, expected(name)) {
            (Ok(()), None) => {}
            (Ok(()), Some(_)) => {
                failures.push(format!("{name}: decodes now; take it out of EXPECTED"));
            }
            (Err(e), Some(want)) if kind(e) == want => {}
            (Err(e), _) => failures.push(format!("{name}: {e} ({})", kind(e))),
        }
        match &report.outcome {
            Ok(()) => decoded.push(name.as_str()),
            Err(e @ Error::Unsupported(_)) => unsupported.push(format!("{name}: {e}")),
            Err(e) => refused.push(format!("{name}: {e}")),
        }
    }
    eprintln!(
        "{} files: {} decoded, {} unsupported, {} refused",
        names.len(),
        decoded.len(),
        unsupported.len(),
        refused.len()
    );
    for line in unsupported.iter().chain(&refused) {
        eprintln!("  {line}");
    }
    for name in EXPECTED.iter().flat_map(|(_, _, files)| files.iter()) {
        if !names.iter().any(|n| n == name) {
            failures.push(format!("{name}: in EXPECTED, but not in the data"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `kodak_2layers_lrcp.j2c` (also `issue135.j2k`) has a packet header in
/// its second layer with 0xFF followed by 0x83, a 1 where T.800 B.10.1
/// stuffs a 0 bit, after a code-block given more passes than its
/// bit-planes; read past, as seven bits or eight, the headers after it
/// give more such code-blocks. Lenient mode takes the header for damage
/// and decodes the first layer at full resolution, with what the second
/// gave before it; strict mode refuses the file, at the first of its
/// code-blocks given more passes than their bit-planes.
#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn a_stuffed_1_bit_is_damage_in_kodak_2layers_lrcp() {
    let path = data_dir()
        .join("input")
        .join("nonregression")
        .join("kodak_2layers_lrcp.j2c");
    let data = fs::read(path).unwrap();
    let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
    let planes = Decoder::new()
        .decode_planes(&cs, &data, &DecodeRequest::new().fixed_point(false))
        .unwrap();
    assert_eq!(planes.reach().layers(0), Some(1));
    let warnings = planes.warnings();
    assert!(
        warnings.contains(&Warning::BadPacketHeader { tile: 0 }),
        "{warnings:?}"
    );
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let strict = Decoder::new().decode_planes(&cs, &data, &DecodeRequest::new().fixed_point(false));
    assert_eq!(
        strict.err(),
        Some(Error::Strict(Warning::TooManyPasses { tile: 0 }))
    );
}

/// JP2 files whose boxes depart from T.800 Annex I parse in lenient
/// mode, warning, and fail in strict mode: `issue364-903.jp2`'s header
/// box holds an `ihdi` box where its image header box should be, and
/// `issue733.jp2`'s image header box says 32 columns over SIZ's 12.
#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn jp2_box_departures_fail_strict_mode() {
    let dir = data_dir().join("input").join("nonregression");
    let cases = [
        ("issue364-903.jp2", Warning::MissingBox { kind: *b"ihdr" }),
        (
            "issue733.jp2",
            Warning::InvalidBox {
                kind: *b"ihdr",
                offset: 40,
            },
        ),
    ];
    for (name, warning) in cases {
        let data = fs::read(dir.join(name)).unwrap();
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        assert!(
            cs.warnings().contains(&warning),
            "{name}: {:?}",
            cs.warnings()
        );
        assert_eq!(
            Codestream::parse(&data, Mode::Strict).err(),
            Some(Error::Strict(warning)),
            "{name}"
        );
    }
}

/// Codestreams OpenJPEG 1.x wrote give code-blocks bytes in a packet that
/// end with 0xFF, which T.800 B.10.7 says they must not: a lenient decode,
/// which does not look, decodes them with no warning, and a strict decode
/// refuses them. The JP2 files `orb-blue10-lin-jp2.jp2` and
/// `orb-blue10-win-jp2.jp2`, which hold the same codestreams, fail a
/// strict parse before that, on their colour specification boxes.
#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn contributions_ending_with_ff_fail_strict_mode() {
    let dir = data_dir().join("input").join("nonregression");
    let mut decoder = Decoder::new();
    for name in [
        "j2k32.j2k",
        "orb-blue10-lin-j2k.j2k",
        "orb-blue10-win-j2k.j2k",
    ] {
        let data = fs::read(dir.join(name)).unwrap();
        let req = DecodeRequest::new();
        let cs = Codestream::parse(&data, Mode::Lenient).unwrap();
        let planes = decoder.decode_planes(&cs, &data, &req).unwrap();
        assert_eq!(planes.warnings(), [], "{name}");
        let cs = Codestream::parse(&data, Mode::Strict).unwrap();
        assert_eq!(
            decoder.decode_planes(&cs, &data, &req).err(),
            Some(Error::Strict(Warning::BadTermination { tile: 0 })),
            "{name}"
        );
    }
}

/// The `key=value` fields of an `opj_dump` header dump, in order.
fn dump_fields(text: &str) -> Vec<(&str, &str)> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|word| word.split_once('='))
        .collect()
}

/// What a header dump says, read field by field in the order `opj_dump`
/// writes them: the image, then the main header's tiling and coding style.
#[derive(Debug, PartialEq, Eq)]
struct Dumped {
    /// x0, y0, x1, y1.
    area: [u64; 4],
    /// Each component's dx, dy, precision and signedness.
    comps: Vec<[u64; 4]>,
    /// Tile width, tile height and the number of tiles.
    tiles: [u64; 3],
    /// Progression order, layers and the colour transform.
    coding: [u64; 3],
}

fn read_dump(text: &str) -> Option<Dumped> {
    let fields = dump_fields(text);
    let mut at = 0;
    let mut next = |key: &str| -> Option<u64> {
        let i = at + fields[at..].iter().position(|(k, _)| *k == key)?;
        at = i + 1;
        fields[i].1.parse().ok()
    };
    let area = [next("x0")?, next("y0")?, next("x1")?, next("y1")?];
    let n = next("numcomps")?;
    let comps = (0..n.min(16384))
        .map(|_| Some([next("dx")?, next("dy")?, next("prec")?, next("sgnd")?]))
        .collect::<Option<Vec<_>>>()?;
    let (tdx, tdy) = (next("tdx")?, next("tdy")?);
    let tiles = [tdx, tdy, next("tw")? * next("th")?];
    let coding = [next("prg")?, next("numlayers")?, next("mct")?];
    Some(Dumped {
        area,
        comps,
        tiles,
        coding,
    })
}

/// What pnj2k reads from the same headers, in a dump's terms.
fn as_dumped(cs: &Codestream) -> Dumped {
    let info = cs.info();
    let (x0, y0) = (u64::from(info.x_offset), u64::from(info.y_offset));
    let progression = [
        pnj2k::Progression::Lrcp,
        pnj2k::Progression::Rlcp,
        pnj2k::Progression::Rpcl,
        pnj2k::Progression::Pcrl,
        pnj2k::Progression::Cprl,
    ]
    .iter()
    .position(|&p| p == info.progression)
    .map_or(u64::MAX, |p| p as u64);
    Dumped {
        area: [
            x0,
            y0,
            x0 + u64::from(info.width),
            y0 + u64::from(info.height),
        ],
        comps: cs
            .components()
            .iter()
            .map(|c| {
                [
                    u64::from(c.dx),
                    u64::from(c.dy),
                    u64::from(c.precision),
                    u64::from(c.signed),
                ]
            })
            .collect(),
        tiles: [
            u64::from(info.tile_width),
            u64::from(info.tile_height),
            u64::from(info.tiles),
        ],
        coding: [
            progression,
            u64::from(info.layers),
            u64::from(info.colour_transform),
        ],
    }
}

/// Every nonregression file that both pnj2k and OpenJPEG's `opj_dump` read
/// the headers of (its dump in `baseline/nonregression/opj_v2_*.txt`): the
/// image's area, each component's subsampling, precision and signedness,
/// the tiling, and the main header's progression order, layers and colour
/// transform are the same.
#[test]
#[ignore = "needs the test data: set PNJ2K_CONFORMANCE (cargo xtask testdata)"]
fn headers_read_as_openjpeg_dumps_them() {
    let dir = data_dir();
    let inputs = dir.join("input").join("nonregression");
    let dumps = dir.join("baseline").join("nonregression");
    let mut failures = Vec::new();
    let mut compared = 0;
    for name in files(&inputs) {
        let stem = name.rsplit('/').next().unwrap_or(&name);
        let stem = stem.rsplit_once('.').map_or(stem, |(s, _)| s);
        let Ok(text) = fs::read_to_string(dumps.join(format!("opj_v2_{stem}.txt"))) else {
            continue;
        };
        let Some(theirs) = read_dump(&text) else {
            continue;
        };
        let data = fs::read(inputs.join(&name)).unwrap();
        let Ok(cs) = Codestream::parse(&data, Mode::Lenient) else {
            continue;
        };
        compared += 1;
        let ours = as_dumped(&cs);
        if ours != theirs {
            failures.push(format!("{name}: pnj2k {ours:?}, opj_dump {theirs:?}"));
        }
    }
    eprintln!("{compared} headers compared");
    assert!(compared > 50, "{compared} headers compared");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
