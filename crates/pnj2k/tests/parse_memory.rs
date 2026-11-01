//! The memory a parse takes is proportionate to the data it parses,
//! whatever the headers claim.
//!
//! The global allocator here tracks the peak of live bytes. The tests run
//! one at a time, holding a lock, so that each measures its own parse.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pnj2k::{Codestream, Error, Mode};

struct Peak;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn grew(n: usize) {
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: as for alloc.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: as for alloc.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        grew(new_size);
        // SAFETY: as for alloc.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Peak = Peak;

/// The most memory live at once while `data` is parsed, above what was
/// live before, and what the parse gave.
fn peak_of_parse(data: &[u8]) -> (usize, Result<(), Error>) {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let parsed = Codestream::parse(data, Mode::Lenient).map(drop);
    (PEAK.load(Ordering::Relaxed) - base, parsed)
}

fn boxed(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    let mut b = ((contents.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(contents);
    b
}

#[test]
fn a_palette_is_not_given_room_its_box_cannot_fill() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // 1024 entries of 255 columns of 38 bits: 1.3 MB of values claimed,
    // three bytes held.
    let mut pclr = vec![0x04, 0x00, 255];
    pclr.extend(std::iter::repeat_n(37, 255));
    pclr.extend_from_slice(&[1, 2, 3]);
    let ihdr = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0]);
    let mut f = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    f.extend(boxed(b"jp2h", &[ihdr, boxed(b"pclr", &pclr)].concat()));
    f.extend(boxed(b"jp2c", &pnj2k::doc_sample()));
    let (peak, parsed) = peak_of_parse(&f);
    assert!(
        matches!(
            parsed,
            Err(Error::Invalid {
                what: "JP2 palette",
                ..
            })
        ),
        "{parsed:?}"
    );
    assert!(peak < 16 << 10, "{peak} bytes at the peak");
}
