//! Memory a transcode takes for what it writes, that the system refuses,
//! fails it with an error and leaves the transcoder to transcode again.
//! Each case runs in a child process, so that an infallible allocation
//! that aborts becomes a test failure rather than ending the test suite.

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pnj2k::encode::{Layer, ScopedThreads, Tiles};
use pnj2k::transcode::{Layers, TranscodeParams, Transcoder};
use pnj2k::{Codestream, EncodeParams, Encoder, Error, ImageRef, Mode};

struct Failing;

/// While set, every allocation of at least this many bytes is refused.
static FAIL_FROM: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);

fn refuse(size: usize) -> bool {
    let from = FAIL_FROM.load(Ordering::Relaxed);
    let refused = from != 0 && size >= from;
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

#[test]
fn transcode_allocation_failures_are_recoverable() {
    let executable = std::env::current_exe().unwrap();
    for (case, ..) in CASES {
        let output = Command::new(&executable)
            .args([
                "--exact",
                "transcode_allocation_failure_child",
                "--ignored",
                "--nocapture",
            ])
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
