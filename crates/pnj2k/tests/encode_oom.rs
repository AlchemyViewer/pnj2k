//! Memory an encode or a resize takes for the image, that the system
//! refuses, fails it with an error and leaves the encoder to encode again.
//! Each injected failure runs in a child process, so an infallible
//! allocation that aborts becomes a test failure rather than terminating
//! the test suite.

use std::alloc::{GlobalAlloc, Layout, System};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pnj2k::{
    EncodeParams, Encoder, Error, ImageRef,
    encode::{Content, Roi, ScopedThreads, resize},
};

struct Failing;

static FAIL_SIZE: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicBool = AtomicBool::new(false);

fn refuse(size: usize) -> bool {
    // Only one failure: reporting it, and the encode after it, allocate.
    size != 0
        && FAIL_SIZE
            .compare_exchange(size, 0, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && !FAILED.swap(true, Ordering::Relaxed)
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

const CASE_ENV: &str = "PNJ2K_TEST_ENCODE_OOM_CASE";
// Odd dimensions, so that the buffers of the image, of a channel, of its
// halves and of the sizes it is resized to are each of a size of their own.
const WIDTH: u32 = 173;
const HEIGHT: u32 = 89;
const PIXELS: usize = WIDTH as usize * HEIGHT as usize;
/// The size a resize makes of the image.
const RESIZED: (u32, u32) = (61, 131);
/// An image whose components have the samples a thread is given one to
/// transform for: 2^17 and a few more.
const LARGER: (u32, u32) = (449, 293);

/// The parameters of a case's encode, and the bytes of the allocation it
/// fails; `None` for a case of [`resize`].
fn case(name: &str) -> (Option<EncodeParams>, usize) {
    let lossless = EncodeParams::builder().reversible(true);
    let region = || Roi::new().rect(20, 10, 40, 30).rect(100, 50, 30, 20);
    let (params, size) = match name {
        // The image packed top to bottom, to fill under its alpha: an
        // encode that changes nothing reads the caller's rows.
        "packed" => (lossless.fill_transparent(true), PIXELS * 4),
        // The image without the alpha it holds, opaque everywhere, to
        // resize: an encode that does not resize reads past the alpha.
        "dropped" => (
            lossless
                .drop_opaque_alpha(true)
                .resize(RESIZED.0, RESIZED.1),
            PIXELS * 3,
        ),
        // The image resized: a float for each sample of the image, then
        // the samples of the size asked for.
        "linear" => (
            lossless.resize(RESIZED.0, RESIZED.1),
            PIXELS * 4 * size_of::<f32>(),
        ),
        "resized" => (
            lossless.resize(RESIZED.0, RESIZED.1),
            RESIZED.0 as usize * RESIZED.1 as usize * 4,
        ),
        // The forward transform's high-pass rows of a column pass that may
        // wait for the rows they go to to be read: a quarter of the first
        // level's rows and two more, in the 5/3's 16-bit integers.
        "columns" => (
            lossless,
            (HEIGHT.div_ceil(2) / 2 + 2) as usize * WIDTH as usize * size_of::<i16>(),
        ),
        // The same in the 9/7's floats.
        "columns_float" => (
            EncodeParams::builder(),
            (HEIGHT.div_ceil(2) / 2 + 2) as usize * WIDTH as usize * size_of::<f32>(),
        ),
        // A region of interest's mask of a component, and the counts of
        // the rectangles that cover each of its samples.
        "mask" => (lossless.roi(region()), PIXELS),
        "counts" => (
            lossless.roi(region()),
            (WIDTH as usize + 1) * (HEIGHT as usize + 1) * size_of::<u32>(),
        ),
        // A tile's code-blocks as it is laid out: 4 by 4 samples over
        // four components of one resolution, 44 bytes each.
        "layout" => (
            lossless.levels(0).code_blocks(4, 4),
            WIDTH.div_ceil(4) as usize * HEIGHT.div_ceil(4) as usize * 4 * 44,
        ),
        // The magnitudes of the largest code-block, 173 by 4 samples:
        // those of the caller's thread, and those of the first of three
        // threads to ask for its own, in an encode spread over them. They
        // are what an encode counts, against what its image allows, for
        // each thread past the first that codes code-blocks.
        "block" | "worker" => (
            lossless.levels(0).code_blocks(1024, 4),
            WIDTH as usize * 4 * size_of::<u32>(),
        ),
        // The transform's working memory of the first of three threads to
        // ask for its own, in an encode of a larger image that gives each
        // a component to transform: the high-pass rows of the first
        // level's column pass that may wait, as `columns` has them. An
        // encode counts a thread's working memory, this allocation and
        // three with it, for each thread past the first that transforms.
        "worker_columns" => (
            lossless,
            (LARGER.1.div_ceil(2) / 2 + 2) as usize * LARGER.0 as usize * size_of::<i16>(),
        ),
        "resize" | "resize_linear" => {
            let size = if name == "resize" {
                PIXELS * 4
            } else {
                PIXELS * 4 * size_of::<f32>()
            };
            return (None, size);
        }
        _ => panic!("unknown encode allocation case {name}"),
    };
    (Some(params.build().unwrap()), size)
}

const CASES: [&str; 14] = [
    "packed",
    "dropped",
    "linear",
    "resized",
    "columns",
    "columns_float",
    "mask",
    "counts",
    "layout",
    "block",
    "worker",
    "worker_columns",
    "resize",
    "resize_linear",
];

#[test]
fn encode_allocation_failures_are_recoverable() {
    let executable = std::env::current_exe().unwrap();
    for case in CASES {
        let output = Command::new(&executable)
            .args([
                "--exact",
                "encode_allocation_failure_child",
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
#[ignore = "run in a subprocess by encode_allocation_failures_are_recoverable"]
fn encode_allocation_failure_child() {
    let Ok(name) = std::env::var(CASE_ENV) else {
        return;
    };
    let (params, size) = case(&name);
    // Four channels, the alpha opaque where the case drops it.
    let opaque = name == "dropped";
    let (width, height) = if name == "worker_columns" {
        LARGER
    } else {
        (WIDTH, HEIGHT)
    };
    let pixels: Vec<u8> = (0..(width * height) as usize)
        .flat_map(|i| {
            let v = (i * 7 % 251) as u8;
            let alpha = if opaque { 255 } else { (i % 256) as u8 };
            [v, v.wrapping_mul(3), v.wrapping_add(90), alpha]
        })
        .collect();
    let image = ImageRef::new(&pixels, width, height, width as usize * 4, 4);
    // Runs `f` with the first allocation of the case's size refused.
    let failing = |f: &mut dyn FnMut() -> Result<Vec<u8>, Error>| {
        FAILED.store(false, Ordering::Relaxed);
        FAIL_SIZE.store(size, Ordering::Relaxed);
        let result = f();
        FAIL_SIZE.store(0, Ordering::Relaxed);
        assert!(
            FAILED.load(Ordering::Relaxed),
            "{name}: no allocation of {size} bytes"
        );
        assert_eq!(result, Err(Error::OutOfMemory), "{name}");
    };
    let Some(params) = params else {
        let mut run = || resize(&image, RESIZED.0, RESIZED.1, Content::Colour);
        let expected = run().unwrap();
        failing(&mut run);
        assert_eq!(run().unwrap(), expected, "{name}: after the failure");
        return;
    };
    let expected = Encoder::new(params.clone()).encode(&image).unwrap();
    // An encoder that has encoded nothing: one that has keeps the buffers
    // the failure is of.
    let mut encoder = Encoder::new(params);
    // Spread over three threads, where the case is a thread's own memory:
    // whichever of them is refused it, the encode fails with that.
    let threads = name.starts_with("worker").then(|| ScopedThreads::new(3));
    let mut encode = || match &threads {
        Some(threads) => encoder.parallel_in(threads).encode(&image),
        None => encoder.encode(&image),
    };
    failing(&mut encode);
    assert_eq!(encode().unwrap(), expected, "{name}: after the failure");
    assert_eq!(
        encoder.encode(&image).unwrap(),
        expected,
        "{name}: on the caller's thread after it"
    );
}
