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
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // 1024 entries of 255 columns of 38 bits: 1.3 MB of values claimed,
    // three bytes held.
    let mut pclr = vec![0x04, 0x00, 255];
    pclr.extend(std::iter::repeat_n(37, 255));
    pclr.extend_from_slice(&[1, 2, 3]);
    let ihdr = boxed(b"ihdr", &[0, 0, 0, 8, 0, 0, 0, 8, 0, 1, 7, 7, 0, 0]);
    let mut f = b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec();
    f.extend(boxed(b"jp2h", &[ihdr, boxed(b"pclr", &pclr)].concat()));
    let pixels = [128u8; 64];
    let image = pnj2k::ImageRef::new(&pixels, 8, 8, 8, 1);
    let codestream = pnj2k::Encoder::new(pnj2k::EncodeParams::second_life())
        .encode(&image)
        .unwrap();
    f.extend(boxed(b"jp2c", &codestream));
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

fn seg(out: &mut Vec<u8>, code: u16, body: &[u8]) {
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(body);
}

/// A `tiles` x 1 image of 1x1 tiles and 16384 components, whose main
/// header holds `main` after its COD and QCD, and whose tile-part
/// headers hold what `header` gives for each tile.
fn many_components(tiles: u32, main: &[u8], header: impl Fn(u16) -> Vec<u8>) -> Vec<u8> {
    let components = 16384u16;
    let mut b = vec![0xFF, 0x4F];
    let mut siz = vec![0, 0];
    for v in [tiles, 1, 0, 0, 1, 1, 0, 0] {
        siz.extend_from_slice(&v.to_be_bytes());
    }
    siz.extend_from_slice(&components.to_be_bytes());
    for _ in 0..components {
        siz.extend_from_slice(&[7, 1, 1]);
    }
    seg(&mut b, 0xFF51, &siz);
    seg(&mut b, 0xFF52, &[0, 0, 0, 1, 0, 0, 4, 4, 0, 1]);
    seg(&mut b, 0xFF5C, &[0x20, 8 << 3]);
    b.extend_from_slice(main);
    for t in 0..tiles as u16 {
        let header = header(t);
        let len = 12 + header.len() + 2;
        b.extend_from_slice(&[0xFF, 0x90, 0, 10]);
        b.extend_from_slice(&t.to_be_bytes());
        b.extend_from_slice(&(len as u32).to_be_bytes());
        b.extend_from_slice(&[0, 1]);
        b.extend(header);
        b.extend_from_slice(&[0xFF, 0x93]);
    }
    b.extend_from_slice(&[0xFF, 0xD9]);
    b
}

/// A COC giving component `c` of 16384 one level.
fn coc(c: u16) -> Vec<u8> {
    let mut b = Vec::new();
    let [hi, lo] = c.to_be_bytes();
    seg(&mut b, 0xFF53, &[hi, lo, 0, 1, 4, 4, 0, 1]);
    b
}

#[test]
fn tile_part_headers_cost_memory_by_their_bytes_not_by_components() {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (small, large) = (many_components(8, &[], coc), many_components(40, &[], coc));
    let (p8, parsed8) = peak_of_parse(&small);
    let (p40, parsed40) = peak_of_parse(&large);
    assert_eq!((parsed8, parsed40), (Ok(()), Ok(())));
    // Each tile-part is 28 bytes: its SOT, its COC and its SOD. A list of
    // parameters per component would take over a megabyte.
    let per_tile = p40.saturating_sub(p8) / 32;
    assert!(per_tile < 1024, "{per_tile} bytes per tile");
}

#[test]
fn main_header_components_are_not_held_again_for_each_tile() {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The main header gives every component a QCC of its own, which a
    // parse holds twice, as the header gives it and as the component takes
    // it: some 140 bytes for each of 8.
    let mut main = Vec::new();
    for c in 0..16384u16 {
        let [hi, lo] = c.to_be_bytes();
        seg(&mut main, 0xFF5D, &[hi, lo, 0x20, 9 << 3]);
    }
    let cod = |b: &mut Vec<u8>| seg(b, 0xFF52, &[0, 0, 0, 1, 0, 0, 4, 4, 0, 1]);
    let qcd = |b: &mut Vec<u8>| seg(b, 0xFF5C, &[0x20, 8 << 3]);
    // A tile-part header's COC leaves every other component the main
    // header's parameters; a COD and a QCD with it give every component
    // the tile's own quantisation, and so one set of parameters but for
    // the COC's component.
    let headers: [&dyn Fn(u16) -> Vec<u8>; 2] = [&coc, &|t| {
        let mut b = coc(t);
        cod(&mut b);
        qcd(&mut b);
        b
    }];
    for header in headers {
        let data = many_components(64, &main, header);
        let (peak, parsed) = peak_of_parse(&data);
        assert_eq!(parsed, Ok(()));
        assert!(
            peak < 16 * data.len(),
            "{peak} bytes for {} of data",
            data.len()
        );
    }
    // A COD alone keeps each component's own QCC under the tile's coding
    // style: 64 tiles of 16384 parameters each, far more than the data's
    // bytes, which a parse refuses before holding them.
    let data = many_components(64, &main, |t| {
        let mut b = coc(t);
        cod(&mut b);
        b
    });
    let (peak, parsed) = peak_of_parse(&data);
    assert!(
        matches!(
            parsed,
            Err(Error::LimitExceeded {
                what: "tile-component coding parameters",
                ..
            })
        ),
        "{parsed:?}"
    );
    assert!(
        peak < 16 * data.len(),
        "{peak} bytes for {} of data",
        data.len()
    );
}

/// A restricted ICC profile of three components (T.800 I.3.2) whose three
/// curves share one tag of `entries` 16-bit entries, and whose colorants
/// share one too.
fn shared_curve_profile(entries: u32) -> Vec<u8> {
    let mut curve = b"curv\0\0\0\0".to_vec();
    curve.extend_from_slice(&entries.to_be_bytes());
    for i in 0..entries {
        curve.extend_from_slice(&((i * 65535 / (entries - 1)) as u16).to_be_bytes());
    }
    let mut colorant = b"XYZ \0\0\0\0".to_vec();
    for v in [0x6000i32, 0x3000, 0x0400] {
        colorant.extend_from_slice(&v.to_be_bytes());
    }
    let tags: [&[u8; 4]; 6] = [b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC"];
    let table_end = 132 + 12 * tags.len();
    let (colorant_at, curve_at) = (table_end, table_end + colorant.len());
    let mut p = vec![0u8; 128];
    p[12..16].copy_from_slice(b"scnr");
    p[16..20].copy_from_slice(b"RGB ");
    p[20..24].copy_from_slice(b"XYZ ");
    p[36..40].copy_from_slice(b"acsp");
    p.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    for (i, sig) in tags.iter().enumerate() {
        let (at, len) = if i < 3 {
            (colorant_at, colorant.len())
        } else {
            (curve_at, curve.len())
        };
        p.extend_from_slice(*sig);
        p.extend_from_slice(&(at as u32).to_be_bytes());
        p.extend_from_slice(&(len as u32).to_be_bytes());
    }
    p.extend(colorant);
    p.extend(curve);
    let size = p.len() as u32;
    p[..4].copy_from_slice(&size.to_be_bytes());
    p
}

/// A lenient parse, whose decode does not depend on the colour space,
/// counts a restricted ICC profile's colours from its header and builds
/// none of its curves: a profile of three curves that share one tag of
/// 65,536 entries, 128 KiB, would make 1.5 MB of tables. A strict parse,
/// which holds the profile to T.800 I.3.2, reads it.
#[test]
fn a_lenient_parse_builds_no_icc_curve() {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let profile = shared_curve_profile(65536);
    let pixels = [128u8; 8 * 8 * 3];
    let image = pnj2k::ImageRef::new(&pixels, 8, 8, 24, 3);
    let params = pnj2k::EncodeParams::builder()
        .jp2(pnj2k::jp2::Jp2::new().colour(pnj2k::jp2::Colour::Icc(profile.clone())))
        .build()
        .unwrap();
    let f = pnj2k::Encoder::new(params).encode(&image).unwrap();
    Codestream::parse(&f, Mode::Strict).unwrap();
    let (peak, parsed) = peak_of_parse(&f);
    assert_eq!(parsed, Ok(()));
    // The header the parse keeps holds the profile's bytes, once.
    assert!(
        peak < 2 * profile.len() + (64 << 10),
        "{peak} bytes at the peak for a profile of {}",
        profile.len()
    );
}
