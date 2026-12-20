//! Memory a transcode takes for what it writes, that the system refuses,
//! fails it with an error and leaves the transcoder to transcode again.
//! So does memory a transcode of an HTJ2K prefix takes, which it copies, and
//! nothing of it is written. Each case runs in a child process, so that an
//! infallible allocation that aborts becomes a test failure rather than
//! ending the test suite.

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pnj2k::encode::{BlockStyle, Layer, ScopedThreads, Tiles};
use pnj2k::transcode::{Layers, Repairs, TranscodeParams, Transcoder};
use pnj2k::{Codestream, DecodeRequest, Decoder, EncodeParams, Encoder, Error, ImageRef, Mode};

struct Failing;

/// While set, every allocation of at least this many bytes is refused, but
/// for the first [`GRANTED`].
static FAIL_FROM: AtomicUsize = AtomicUsize::new(0);
/// How many allocations of that size are granted first.
static GRANTED: AtomicUsize = AtomicUsize::new(0);
/// How many have been asked for.
static ASKED: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);

fn refuse(size: usize) -> bool {
    let from = FAIL_FROM.load(Ordering::Relaxed);
    let refused = from != 0
        && size >= from
        && ASKED.fetch_add(1, Ordering::Relaxed) >= GRANTED.load(Ordering::Relaxed);
    if refused {
        FAILED.store(true, Ordering::Relaxed);
    }
    refused
}

// SAFETY: successful requests and every deallocation go unchanged to System.
// An injected allocation failure returns null and leaves an old realloc
// allocation untouched, as GlobalAlloc requires.
unsafe impl GlobalAlloc for Failing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if refuse(layout.size()) {
            std::ptr::null_mut()
        } else {
            // SAFETY: the caller supplies System's required layout.
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if refuse(layout.size()) {
            std::ptr::null_mut()
        } else {
            // SAFETY: the caller supplies System's required layout.
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if refuse(new_size) {
            std::ptr::null_mut()
        } else {
            // SAFETY: ptr came from System and the caller supplies its layout.
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: every non-null allocation returned here came from System.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Failing = Failing;

const CASE_ENV: &str = "PNJ2K_TEST_TRANSCODE_OOM_CASE";

/// Allocations of this many bytes and more are refused: past any one
/// code-block's working memory, and below what a transcode writes.
const FROM: usize = 128 << 10;

/// Each case: its name, the side of the tiles of its 512 by 512 image, and
/// the threads it transcodes on.
///
/// - `blocks`: one tile, whose code-blocks' HT bytes pass the size.
/// - `blocks_on_threads`: the same, spread over four threads.
/// - `output`: tiles of 128 samples, each of whose HT bytes and tile-part
///   lie below the size, and the output past it.
const CASES: [(&str, u32, usize); 3] = [
    ("blocks", 512, 1),
    ("blocks_on_threads", 512, 4),
    ("output", 128, 1),
];

/// Runs the ignored test `child` for `case` in a process of its own.
fn run_child(child: &str, case: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", child, "--ignored", "--nocapture"])
        .env(CASE_ENV, case)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{case}: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn transcode_allocation_failures_are_recoverable() {
    for (case, ..) in CASES {
        run_child("transcode_allocation_failure_child", case);
    }
}

#[test]
fn a_prefix_not_copied_for_want_of_memory_writes_nothing() {
    run_child("copied_prefix_allocation_failure_child", "copied");
}

#[test]
#[ignore = "run in a subprocess by transcode_allocation_failures_are_recoverable"]
fn transcode_allocation_failure_child() {
    let Ok(name) = std::env::var(CASE_ENV) else {
        return;
    };
    let &(_, tile, threads) = CASES.iter().find(|c| c.0 == name).unwrap();
    let (w, h) = (512u32, 512u32);
    let pixels: Vec<u8> = (0..(w * h * 3) as usize)
        .map(|i| (i * 31 % 251 + i / 1536 % 7) as u8)
        .collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .layers(&[Layer::Bytes(60_000), Layer::All])
        .tiles(Tiles::new(tile, tile))
        .build()
        .unwrap();
    let data = Encoder::new(params)
        .encode(&ImageRef::new(&pixels, w, h, w as usize * 3, 3))
        .unwrap();
    let cs = Codestream::parse(&data, Mode::Strict).unwrap();
    let params = TranscodeParams::new().layers(Layers::Exact);
    let expected = Transcoder::new(params).transcode(&cs, &data).unwrap();
    assert!(expected.len() > 2 * FROM, "{name}: {}", expected.len());
    let executor = ScopedThreads::new(threads);
    let mut transcoder = Transcoder::new(params);
    let mut transcode = || {
        if threads > 1 {
            transcoder.on(&executor).transcode(&cs, &data)
        } else {
            transcoder.transcode(&cs, &data)
        }
    };
    FAILED.store(false, Ordering::Relaxed);
    FAIL_FROM.store(FROM, Ordering::Relaxed);
    let result = transcode();
    FAIL_FROM.store(0, Ordering::Relaxed);
    assert!(FAILED.load(Ordering::Relaxed), "{name}: nothing refused");
    assert_eq!(result, Err(Error::OutOfMemory), "{name}");
    assert!(
        transcode().unwrap() == expected,
        "{name}: after the failure"
    );
}

/// Allocations of this many bytes and more are refused in turn for a copied
/// prefix: below the layout its tile is counted in.
const COPIED_FROM: usize = 16 << 10;

/// How many allocations of [`COPIED_FROM`] bytes or more `f` makes before
/// it succeeds with them all granted, each of them refused in turn to a
/// call of its own, with those after it.
fn each_refused(mut f: impl FnMut() -> Result<(), Error>) -> usize {
    for granted in 0.. {
        FAILED.store(false, Ordering::Relaxed);
        GRANTED.store(granted, Ordering::Relaxed);
        ASKED.store(0, Ordering::Relaxed);
        FAIL_FROM.store(COPIED_FROM, Ordering::Relaxed);
        let result = f();
        FAIL_FROM.store(0, Ordering::Relaxed);
        if !FAILED.load(Ordering::Relaxed) {
            assert_eq!(result, Ok(()));
            return granted;
        }
        assert_eq!(result, Err(Error::OutOfMemory), "{granted} granted");
    }
    unreachable!()
}

/// A copied prefix is decoded, and the layers it holds counted, before any
/// of it is written: whichever allocation is refused, `out` stays as it was.
#[test]
#[ignore = "run in a subprocess by a_prefix_not_copied_for_want_of_memory_writes_nothing"]
fn copied_prefix_allocation_failure_child() {
    if std::env::var(CASE_ENV).is_err() {
        return;
    }
    let (w, h) = (512u32, 512u32);
    let pixels: Vec<u8> = (0..(w * h * 3) as usize)
        .map(|i| (i * 31 % 251 + i / 1536 % 7) as u8)
        .collect();
    let params = EncodeParams::builder()
        .reversible(true)
        .block_style(BlockStyle::HT)
        .code_blocks(16, 16)
        .layers(&[Layer::Bytes(60_000), Layer::All])
        .build()
        .unwrap();
    let whole = Encoder::new(params)
        .encode(&ImageRef::new(&pixels, w, h, w as usize * 3, 3))
        .unwrap();
    let cs = Codestream::parse(&whole, Mode::Lenient).unwrap();
    let cut = cs.layer_ends(&whole).unwrap()[0] as usize;
    let data = &whole[..cut];
    let cs = Codestream::parse(data, Mode::Lenient).unwrap();

    let decode = each_refused(|| {
        let request = DecodeRequest::new();
        Decoder::new().decode_planes(&cs, data, &request).map(drop)
    });
    let before = b"before";
    let transcode = each_refused(|| {
        let mut out = before.to_vec();
        let result = Transcoder::new(TranscodeParams::new()).transcode_into(&cs, data, &mut out);
        let Ok(report) = result else {
            assert!(out == before, "{} bytes written", out.len() - before.len());
            return result.map(drop);
        };
        assert_eq!(report.repairs, Repairs::PASSED_THROUGH);
        assert_eq!(report.layers_held, 1);
        assert!(out[..before.len()] == *before && out[before.len()..] == *data);
        Ok(())
    });
    // The count's own, beside the decode's and the output's one.
    assert!(transcode > decode + 1, "{transcode} of {decode}");
}
