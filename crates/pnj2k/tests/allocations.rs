//! A decoder that has decoded an image allocates nothing to decode it, or
//! another no larger, into a caller's buffer again.
//!
//! The global allocator here counts the allocations each thread makes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::PathBuf;

use pnj2k::{Codestream, DecodeRequest, Decoder, ImageMut, Mode, PixelFormat};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call is passed to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: the caller's contract is the system allocator's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: as for alloc.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|c| c.set(c.get() + 1));
        // SAFETY: as for alloc.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as for alloc.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

/// Decodes `data` into `out` at every discard up to `levels`, warming the
/// decoder, then again, giving the allocations of the second round and
/// whether the decodes warned.
fn second_round(decoder: &mut Decoder, data: &[u8], out: &mut Vec<u8>) -> Option<(u64, bool)> {
    let cs = Codestream::parse(data, Mode::Lenient).ok()?;
    let info = cs.info();
    let n = usize::from(info.components);
    let format = PixelFormat::from_channels(n, 8)?;
    if info.precision != 8 || info.signed || info.subsampled {
        return None;
    }
    let levels = cs.min_levels().min(5);
    let mut warned = !cs.warnings().is_empty();
    let mut count = 0;
    for round in 0..2 {
        let before = allocations();
        for reduce in 0..=levels {
            let e = 1u32 << reduce;
            let (x0, y0) = (info.x_offset, info.y_offset);
            let w = (x0 + info.width).div_ceil(e) - x0.div_ceil(e);
            let h = (y0 + info.height).div_ceil(e) - y0.div_ceil(e);
            let len = w as usize * h as usize * n;
            if out.len() < len {
                out.resize(len, 0);
            }
            let image = ImageMut::new(&mut out[..len], w, h, w as usize * n);
            let req = DecodeRequest::new().reduce(reduce).format(format);
            let decoded = decoder.decode_into(&cs, data, &req, image).ok()?;
            warned |= !decoded.warnings().is_empty();
        }
        if round == 1 {
            count = allocations() - before;
        }
    }
    Some((count, warned))
}

#[test]
fn a_warm_decoder_allocates_nothing() {
    let data = pnj2k::doc_sample();
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    let (count, warned) = second_round(&mut decoder, &data, &mut out).expect("the sample decodes");
    assert!(!warned);
    assert_eq!(count, 0);
}

/// Every texture of a corpus sample that decodes without warnings, decoded
/// at every discard by one decoder after it has decoded them all once.
#[test]
#[ignore = "needs a corpus sample: set PNJ2K_CORPUS (cargo xtask corpus)"]
fn corpus_decodes_allocate_nothing_in_steady_state() {
    let dir = std::env::var_os("PNJ2K_CORPUS")
        .map(PathBuf::from)
        .expect("set PNJ2K_CORPUS to a sample made by `cargo xtask corpus`");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "j2c"))
        .collect();
    files.sort();
    let datas: Vec<Vec<u8>> = files.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let mut decoder = Decoder::new();
    let mut out = Vec::new();
    // Warm the decoder on every texture, so that its memory reaches the
    // largest any needs.
    for data in &datas {
        let _ = second_round(&mut decoder, data, &mut out);
    }
    let mut failures = Vec::new();
    let mut counted = 0;
    for (path, data) in files.iter().zip(&datas) {
        let Some((count, warned)) = second_round(&mut decoder, data, &mut out) else {
            continue;
        };
        if warned {
            continue;
        }
        counted += 1;
        if count != 0 {
            failures.push(format!("{}: {count} allocations", path.display()));
        }
    }
    eprintln!("{counted} textures decoded with no warnings");
    assert!(counted > 0);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
